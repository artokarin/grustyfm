// SPDX-License-Identifier: GPL-3.0-or-later

//! Completing what is typed into the path entry.
//!
//! The text is split at its last slash into a folder and the start of a name in it. The
//! folder is read through [`super::FilePanel::interpret_typed`], so anything the entry
//! takes — a relative path, `~`, an address on a share that is already mounted, a Drive
//! folder by its title — is completed as it would be gone to. The folder's contents are
//! listed once, asynchronously (on Gio's own pool for a local folder, by D-Bus for
//! gvfs: nothing of ours is held), and every keystroke within the same folder only filters
//! that list. An address that is not mounted is not listed at all: mounting a server is
//! what Enter does, never what typing a letter does.
//!
//! The list comes up under the entry in a popover that takes no focus — the keyboard stays
//! with the entry, as it did with `GtkEntryCompletion`, which GTK 4.10 deprecated. Tab
//! extends the name as far as every candidate agrees, or takes the only one; when it can go
//! no further it walks the list. The arrows walk it too, Enter takes the row picked, and
//! Escape closes it before it leaves the entry.
//!
//! The same listing says when the text cannot be right: a folder that is not there, or a
//! name that nothing in it starts with, marks the entry with the `error` style while it is
//! typed. Anything else that goes wrong — a share that is not mounted, a folder that may not
//! be read — says nothing about the text, and marks nothing.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::path::{Path, PathBuf};

use crate::location::Target;
use crate::places::{self, Place, Places};
use crate::utils;

use super::FilePanel;

/// What a folder is listed with: the name its paths are made of, the one shown, and
/// whether it is a folder (following links, so a link to a folder is one).
const ATTRIBUTES: &str = "standard::name,standard::display-name,standard::type";

/// Past this many entries a folder is not listed further. Nobody picks the ten-thousandth
/// name from a popup; they type more of it, and a listing that long over a server is
/// seconds of round trips for nothing.
const MAX_CANDIDATES: usize = 5000;

/// How many entries are asked for at a time.
const BATCH: i32 = 256;

/// How many picks are remembered for reading the text back — see [`Completion::picks`].
const MAX_PICKS: usize = 32;

/// The popup's height at most, in pixels: about ten rows.
const POPUP_HEIGHT: i32 = 320;

/// How many places from the history the popup offers at most, above the folder's names.
const MAX_PLACE_ROWS: usize = 5;

/// One thing the popup offers.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Candidate {
    /// What goes into the entry: a name in the folder, or the whole text for a server or
    /// a bookmark.
    pub shown: String,
    /// What the row says.
    pub label: String,
    /// What it says after that, dimmed: where a bookmark or a place from the history is.
    pub detail: Option<String>,
    /// What of it was typed, drawn in bold. Set for the text at hand, as the rows are made.
    pub emphasis: Emphasis,
    /// Where it really is, when that is known — on Google Drive the shown name is a title
    /// and the path is made of ids.
    pub path: Option<PathBuf>,
    pub is_dir: bool,
    /// Replaces the whole text rather than the name being typed.
    pub whole: bool,
    pub icon: &'static str,
    /// For a place from the history: what leads there, which on a share is its address
    /// and on Drive is made of ids. See [`crate::places`].
    pub location: Option<String>,
}

/// What of a row is what was typed — drawn in bold, as Firefox does. In characters,
/// `(from, to)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Emphasis {
    pub label: Vec<(usize, usize)>,
    pub detail: Vec<(usize, usize)>,
}

impl Emphasis {
    /// The first `count` characters of the label: a name typed from its start.
    pub fn label_start(count: usize) -> Self {
        Self { label: vec![(0, count)], detail: Vec::new() }
    }

    /// The first `count` characters of the detail: a path typed from its start.
    pub fn detail_start(count: usize) -> Self {
        Self { label: Vec::new(), detail: vec![(0, count)] }
    }

    /// Where the words a place was found by matched its path, and those that fall in the
    /// folder's own name in the label too. See [`places::word_match_ranges`].
    pub fn words(place: &Place, words: &[String]) -> Self {
        let detail = places::word_match_ranges(&place.title, words).unwrap_or_default();
        let trimmed = place.title.trim_end_matches('/');
        let name_starts =
            trimmed.rfind('/').map_or(0, |slash| trimmed[..slash].chars().count() + 1);
        let label = if trimmed.chars().skip(name_starts).eq(place.name().chars()) {
            detail
                .iter()
                .filter(|(from, _)| *from >= name_starts)
                .map(|(from, to)| (from - name_starts, to - name_starts))
                .collect()
        } else {
            Vec::new()
        };
        Self { label, detail }
    }
}

/// What reading the folder of the text so far came to.
#[derive(Debug, Clone, Default)]
pub(super) enum Listing {
    /// Nothing asked for yet.
    #[default]
    None,
    Loading,
    Ready(Vec<Candidate>),
    /// The folder is not there: what is typed is wrong.
    Missing,
    /// Not mounted, not allowed, gone wrong: nothing to say about the text.
    Unknown,
}

/// The completion's state, on the panel.
#[derive(Default)]
pub(in crate::file_panel) struct Completion {
    /// The folder part of the text that `listing` is for.
    folder: Option<String>,
    /// That folder as the entry shows it, which is what the history is searched by.
    folder_title: Option<String>,
    listing: Listing,
    /// The rows in the popup, in order.
    rows: Vec<Candidate>,
    /// The read in flight; aborted when the folder changes, which drops its GIO futures
    /// and cancels what they were waiting on.
    reading: Option<glib::JoinHandle<()>>,
    /// Tab was pressed before the listing it needs had arrived.
    tab_waiting: bool,
    /// What completion has put into the entry, with the real path behind it: `(text,
    /// path)`. On Google Drive the text is made of titles, which Drive does not always
    /// resolve as a path, so the entry reads them back through these — see
    /// [`crate::location::Context::known`]. Cleared by every navigation.
    picks: Vec<(String, PathBuf)>,
    /// The last edit was text put in at the end, as typing does — and not a deletion,
    /// after which nothing is written out: Backspace over what was written out takes it
    /// back, as in Firefox.
    typed_at_end: bool,
    /// What was typed, while the entry shows something else: a folder written out after it
    /// (see [`FilePanel::write_out`]) or the row the arrows are on. Escape puts it back.
    typed: Option<String>,
    /// What the entry shows is a folder written out, selected after what was typed.
    written_out: bool,
}

/// The popup, built once.
pub(in crate::file_panel) struct Widgets {
    popover: gtk::Popover,
    rows: gtk::StringList,
    selection: gtk::SingleSelection,
    view: gtk::ListView,
}

// === the decisions, as plain functions ===

/// The text split into the folder it names, with its slash, and the start of a name.
pub(super) fn split(text: &str) -> (&str, &str) {
    match text.rfind('/') {
        Some(slash) => text.split_at(slash + 1),
        None => ("", text),
    }
}

/// The candidates `start` could be the beginning of, without regard to case.
///
/// Hidden ones only when the panel shows them, or when the name being typed begins with a
/// dot — then that is what is being asked for.
pub(super) fn matching<'a>(
    candidates: &'a [Candidate],
    start: &str,
    show_hidden: bool,
) -> Vec<&'a Candidate> {
    let start_lower = start.to_lowercase();
    let hidden_too = show_hidden || start.starts_with('.');
    candidates
        .iter()
        .filter(|candidate| hidden_too || !utils::is_hidden_name(&candidate.shown))
        .filter(|candidate| candidate.shown.to_lowercase().starts_with(&start_lower))
        .collect()
}

/// How far a name can be written out with every candidate still beginning with it — in
/// the first candidate's own letters, since the comparison ignores case.
pub(super) fn common_start(candidates: &[&Candidate]) -> Option<String> {
    let (first, rest) = candidates.split_first()?;
    let mut end = first.shown.len();
    for other in rest {
        let mut agreed = 0;
        for ((at, a), b) in first.shown.char_indices().zip(other.shown.chars()) {
            if !a.to_lowercase().eq(b.to_lowercase()) {
                break;
            }
            agreed = at + a.len_utf8();
        }
        end = end.min(agreed);
    }
    Some(first.shown[..end].to_owned())
}

/// The remembered servers whose address the text is the beginning of.
pub(super) fn server_matches(text: &str, servers: &[String]) -> Vec<Candidate> {
    if text.is_empty() {
        return Vec::new();
    }
    let text_lower = text.to_lowercase();
    servers
        .iter()
        .filter(|uri| uri.to_lowercase().starts_with(&text_lower) && *uri != text)
        .map(|uri| Candidate {
            shown: uri.clone(),
            label: uri.clone(),
            detail: None,
            emphasis: Emphasis::label_start(text.chars().count()),
            path: None,
            is_dir: true,
            whole: true,
            icon: "folder-remote-symbolic",
            location: None,
        })
        .collect()
}

/// The bookmarks whose name begins with the text, and `show` to say how a path reads in
/// the entry. One on a share not mounted goes by its address, which going there mounts.
///
/// Only while the text is a bare word. Once it has a slash in it, it is a path, and the
/// folder it names is what to complete from.
pub(super) fn bookmark_matches(
    text: &str,
    bookmarks: &[super::bookmarks::Bookmark],
    show: impl Fn(&Path) -> String,
) -> Vec<Candidate> {
    use super::bookmarks::Place;
    if text.is_empty() || text.contains('/') {
        return Vec::new();
    }
    let text_lower = text.to_lowercase();
    bookmarks
        .iter()
        .filter(|bookmark| bookmark.name.to_lowercase().starts_with(&text_lower))
        .map(|bookmark| {
            let (shown, path, location) = match &bookmark.place {
                Place::Path(path) => (show(path), Some(path.clone()), None),
                Place::Address(uri) => (uri.clone(), None, Some(uri.clone())),
            };
            Candidate {
                label: bookmark.name.clone(),
                detail: Some(shown.clone()),
                emphasis: Emphasis::label_start(text.chars().count()),
                shown,
                path,
                is_dir: true,
                whole: true,
                icon: "user-bookmarks-symbolic",
                location,
            }
        })
        .collect()
}

/// The places from the history the text could mean, highest frecency first.
///
/// Words with no slash are searched as zoxide does (see [`crate::places`]); a path, by what
/// it begins with — `/home/u/pr` brings up `/home/u/projects/src/infra` if that is where the
/// user goes. `folder_title` is the folder of the text as the entry shows it.
pub(super) fn place_matches<'a>(
    history: &'a Places,
    text: &str,
    folder_title: Option<&str>,
    start: &str,
    now: i64,
) -> Vec<&'a Place> {
    if !text.contains('/') {
        return history.search_words(text, now);
    }
    match folder_title {
        Some(folder) => history.under(&format!("{}/{start}", folder.trim_end_matches('/')), now),
        None => Vec::new(),
    }
}

/// A place from the history as a row: its name, then where it is.
pub(super) fn place_candidate(place: &Place) -> Candidate {
    Candidate {
        shown: place.title.clone(),
        label: place.name(),
        detail: Some(place.title.clone()),
        emphasis: Emphasis::default(),
        // A local one is a path already. A share's is known only once it is mounted, which
        // is asked when the row is taken rather than for every row shown.
        path: place.location.starts_with('/').then(|| PathBuf::from(&place.location)),
        is_dir: true,
        whole: true,
        icon: "document-open-recent-symbolic",
        location: Some(place.location.clone()),
    }
}

/// `text` as Pango markup, with the characters in `bold` in bold.
pub(super) fn marked(text: &str, bold: &[(usize, usize)]) -> String {
    let mut markup = String::new();
    let mut plain = String::new();
    let mut strong = String::new();
    for (at, ch) in text.chars().enumerate() {
        if bold.iter().any(|&(from, to)| from <= at && at < to) {
            if !plain.is_empty() {
                markup.push_str(&glib::markup_escape_text(&std::mem::take(&mut plain)));
            }
            strong.push(ch);
        } else {
            if !strong.is_empty() {
                markup.push_str(&format!(
                    "<b>{}</b>",
                    glib::markup_escape_text(&std::mem::take(&mut strong))
                ));
            }
            plain.push(ch);
        }
    }
    if !plain.is_empty() {
        markup.push_str(&glib::markup_escape_text(&plain));
    }
    if !strong.is_empty() {
        markup.push_str(&format!("<b>{}</b>", glib::markup_escape_text(&strong)));
    }
    markup
}

/// Folders first, then files, both by name — as the panel lists them.
fn sort(candidates: &mut [Candidate]) {
    candidates.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| a.shown.to_lowercase().cmp(&b.shown.to_lowercase()))
    });
}

/// Lists a folder for completion: one the system has mounted by its names, and any other through
/// GIO, by its backend.
async fn list(folder: gio::File) -> Listing {
    match folder.path().filter(|_| folder.is_native()) {
        Some(path) => list_mounted(path).await,
        None => list_through_gio(folder).await,
    }
}

async fn list_mounted(folder: PathBuf) -> Listing {
    // The reading is dropped once other text is typed, and with it goes what it waits for.
    let reading = Reading(gio::Cancellable::new());
    let given = reading.0.clone();
    let path = folder.clone();
    let listed =
        gio::spawn_blocking(move || super::directory::names_in(&path, MAX_CANDIDATES, &given));
    let names = match listed.await {
        Ok(Ok(names)) => names,
        Ok(Err(error))
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Listing::Missing;
        }
        _ => return Listing::Unknown,
    };
    let mut candidates: Vec<Candidate> = names
        .into_iter()
        .map(|(name, is_dir)| {
            in_folder(name.to_string_lossy().into_owned(), Some(folder.join(&name)), is_dir)
        })
        .collect();
    sort(&mut candidates);
    Listing::Ready(candidates)
}

/// Calls the reading off when it is dropped.
struct Reading(gio::Cancellable);

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// A name in the folder of the text.
fn in_folder(shown: String, path: Option<PathBuf>, is_dir: bool) -> Candidate {
    Candidate {
        icon: utils::get_file_icon(Path::new(&shown), is_dir, false),
        label: shown.clone(),
        detail: None,
        emphasis: Emphasis::default(),
        path,
        shown,
        is_dir,
        whole: false,
        location: None,
    }
}

async fn list_through_gio(folder: gio::File) -> Listing {
    // A name no file can have — an archive's `..` — is not offered: the listing passes it
    // over.
    let mut listing = match crate::gfile::listing_future(
        &folder,
        ATTRIBUTES,
        gio::FileQueryInfoFlags::NONE,
        glib::Priority::DEFAULT,
    )
    .await
    {
        Ok(listing) => listing,
        Err(error)
            if error.matches(gio::IOErrorEnum::NotFound)
                || error.matches(gio::IOErrorEnum::NotDirectory) =>
        {
            return Listing::Missing;
        }
        Err(_) => return Listing::Unknown,
    };

    let mut candidates = Vec::new();
    while candidates.len() < MAX_CANDIDATES {
        let Ok(batch) = listing.next_files(BATCH, glib::Priority::DEFAULT).await else {
            break;
        };
        if batch.is_empty() {
            break;
        }
        for info in batch {
            let is_dir = info.file_type() == gio::FileType::Directory;
            // In an administrator's place a child has no path of its own, and a row with none
            // was taken for a server's address, its name for the address.
            let path = crate::gfile::path_of(&folder.child(info.name()));
            candidates.push(in_folder(info.display_name().to_string(), path, is_dir));
        }
    }

    sort(&mut candidates);
    Listing::Ready(candidates)
}

// === the panel's side ===

impl FilePanel {
    /// Builds the popup and wires completion into the path entry.
    ///
    /// After [`FilePanel::connect_address`]: its `changed` handler takes the mark off the
    /// text, and this one may put it back.
    pub(super) fn setup_completion(&self) {
        let imp = self.imp();
        let entry = imp.path_entry.get();

        let rows = gtk::StringList::new(&[]);
        let selection = gtk::SingleSelection::builder()
            .model(&rows)
            .autoselect(false)
            .can_unselect(true)
            .build();

        let factory = gtk::SignalListItemFactory::new();
        // An icon, the name, and — dimmed after a dash, as Firefox puts a page's address
        // after its title — where it is.
        factory.connect_setup(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.append(&gtk::Image::new());
            let text = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            text.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .use_markup(true)
                    .build(),
            );
            text.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .use_markup(true)
                    .css_classes(["dim-label"])
                    .build(),
            );
            row.append(&text);
            item.set_child(Some(&row));
        });
        factory.connect_bind(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
                let Some(row) = item.child() else { return };
                let completion = panel.imp().completion.borrow();
                let Some(candidate) = completion.rows.get(item.position() as usize) else {
                    return;
                };
                if let Some(icon) = row.first_child().and_downcast::<gtk::Image>() {
                    icon.set_icon_name(Some(candidate.icon));
                }
                let Some(text) = row.last_child() else { return };
                if let Some(label) = text.first_child().and_downcast::<gtk::Label>() {
                    label.set_markup(&marked(&candidate.label, &candidate.emphasis.label));
                }
                if let Some(detail) = text.last_child().and_downcast::<gtk::Label>() {
                    let text = candidate.detail.as_deref().unwrap_or_default();
                    detail.set_visible(!text.is_empty());
                    detail.set_markup(&format!(" — {}", marked(text, &candidate.emphasis.detail)));
                }
            }
        ));

        let view = gtk::ListView::builder()
            .model(&selection)
            .factory(&factory)
            .single_click_activate(true)
            .can_focus(false)
            .build();
        // Without it a row the arrows or Tab have picked looks no different from the rest.
        view.add_css_class("navigation-sidebar");
        view.connect_activate(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, position| panel.go_row(position)
        ));

        let scroller = gtk::ScrolledWindow::builder()
            .child(&view)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(POPUP_HEIGHT)
            .build();

        // No autohide and no focus: an autohiding popover grabs the keyboard, and the
        // keyboard belongs to the entry the whole time the list is up.
        let popover = gtk::Popover::builder()
            .child(&scroller)
            .autohide(false)
            .has_arrow(false)
            .position(gtk::PositionType::Bottom)
            .can_focus(false)
            .build();
        // Taken off again in the panel's `dispose`.
        popover.set_parent(&entry);

        let _ = imp.completion_widgets.set(Widgets { popover, rows, selection, view });

        entry.connect_changed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.complete_on_change()
        ));

        // On the text widget inside the entry, which is what emits them as it is typed into.
        // Both run before the edit is made: an insertion at the end is one at the length the
        // text has now.
        if let Some(text) = entry.delegate() {
            text.connect_insert_text(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |text, _, position| {
                    let at_end = *position == text.text().chars().count() as i32;
                    panel.imp().completion.borrow_mut().typed_at_end = at_end;
                }
            ));
            text.connect_delete_text(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_, _, _| {
                    panel.imp().completion.borrow_mut().typed_at_end = false;
                }
            ));
        }

        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.stop_completing()
        ));
        entry.add_controller(focus);
    }

    /// Whether the path entry has the keyboard.
    pub fn address_has_focus(&self) -> bool {
        let entry = self.imp().path_entry.get();
        entry
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| focus == entry || focus.is_ancestor(&entry))
    }

    /// Puts text into the entry that the user did not type: where the panel stands. Nothing
    /// is completed for it, and the picks made on the way there are of no use any more.
    pub(super) fn set_address_text(&self, text: &str) {
        self.put_text_quietly(text);
        let mut completion = self.imp().completion.borrow_mut();
        completion.picks.clear();
        completion.typed = None;
        completion.written_out = false;
        drop(completion);
        self.hide_completion();
    }

    /// Puts a place the panel is on its way to into the entry: should it not get there, the text
    /// stays, and Enter tries the same place again, whatever there is in its name.
    pub(super) fn set_address_path(&self, path: &Path) {
        let shown = crate::utils::format_path_for_display(path);
        self.set_address_text(&shown);
        self.remember_shown(&shown, path.to_path_buf());
    }

    /// Puts text into the entry without completing anything for it.
    fn put_text_quietly(&self, text: &str) {
        let imp = self.imp();
        imp.address_quiet.set(true);
        imp.path_entry.set_text(text);
        imp.address_quiet.set(false);
        // Not typed, so nothing is to be written out after it.
        imp.completion.borrow_mut().typed_at_end = false;
    }

    /// What completion has put into the entry, with the real paths behind it.
    pub(super) fn completion_picks(&self) -> Vec<(String, PathBuf)> {
        self.imp().completion.borrow().picks.clone()
    }

    /// The keys the popup answers to, while the entry has the keyboard. `Proceed` for the
    /// rest, and for these when there is nothing for them to do.
    pub(super) fn completion_key(
        &self,
        key: gtk::gdk::Key,
        modifiers: gtk::gdk::ModifierType,
    ) -> glib::Propagation {
        use gtk::gdk::Key;
        let Some(widgets) = self.imp().completion_widgets.get() else {
            return glib::Propagation::Proceed;
        };
        let shown = widgets.popover.is_visible();
        let plain = !modifiers.intersects(
            gtk::gdk::ModifierType::CONTROL_MASK
                | gtk::gdk::ModifierType::ALT_MASK
                | gtk::gdk::ModifierType::SHIFT_MASK,
        );

        let (standing_in, written_out) = {
            let completion = self.imp().completion.borrow();
            (completion.typed.is_some(), completion.written_out)
        };

        match key {
            // What was written out is taken as typed, and its own folder comes up.
            Key::Tab if plain && written_out => {
                self.imp().path_entry.set_position(-1);
                self.take_shown_as_typed();
            }
            // So is what is shown — written out, or a row's — by moving about in it. GTK
            // moves the cursor first.
            Key::Right
            | Key::End
            | Key::KP_Right
            | Key::KP_End
            | Key::Left
            | Key::Home
            | Key::KP_Left
            | Key::KP_Home
                if standing_in =>
            {
                glib::idle_add_local_once(glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    move || panel.take_shown_as_typed()
                ));
                return glib::Propagation::Proceed;
            }
            // Back to what was typed, and the list goes. Once more, and so does the entry.
            Key::Escape if standing_in => {
                self.restore_typed();
                self.hide_completion();
            }
            Key::Tab if plain => self.tab_complete(),
            Key::Down | Key::Up => {
                let rows = widgets.rows.n_items();
                if rows == 0 {
                    // Not read yet, perhaps: read it, and the list comes up when it lands.
                    if !shown && self.ensure_listing() {
                        return glib::Propagation::Proceed;
                    }
                    return glib::Propagation::Stop;
                }
                if !shown {
                    self.show_completion();
                }
                // Past either end is back to what was typed, as in Firefox.
                let next = match (widgets.selection.selected(), key == Key::Down) {
                    (gtk::INVALID_LIST_POSITION, true) => Some(0),
                    (gtk::INVALID_LIST_POSITION, false) => Some(rows - 1),
                    (current, true) => (current + 1 < rows).then_some(current + 1),
                    (current, false) => current.checked_sub(1),
                };
                match next {
                    Some(row) => self.preview_row(row),
                    None => self.restore_typed(),
                }
            }
            // A row picked is gone to at once; with none, Enter is the entry's.
            Key::Return | Key::KP_Enter if shown => {
                let selected = widgets.selection.selected();
                if selected == gtk::INVALID_LIST_POSITION {
                    return glib::Propagation::Proceed;
                }
                self.go_row(selected);
            }
            Key::Escape if shown => self.hide_completion(),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    /// The text changed: list its folder if that is a new one, and filter.
    fn complete_on_change(&self) {
        let imp = self.imp();
        if imp.address_quiet.get() {
            return;
        }
        // Whatever was written out or walked to has been typed over, deleted, or taken.
        {
            let mut completion = imp.completion.borrow_mut();
            completion.typed = None;
            completion.written_out = false;
        }
        if !self.address_has_focus() {
            self.hide_completion();
            return;
        }
        self.ensure_listing();
        self.refresh_completion();
    }

    /// Starts reading the folder of the text, unless it is the one already read or being
    /// read. `true` when the listing is there to use.
    fn ensure_listing(&self) -> bool {
        let text = self.imp().path_entry.text();
        let (folder, _) = split(&text);

        {
            let completion = self.imp().completion.borrow();
            if completion.folder.as_deref() == Some(folder) {
                return matches!(completion.listing, Listing::Ready(_));
            }
        }
        self.read_folder(folder.to_owned());
        false
    }

    /// Lists the folder `folder` names, for completion.
    fn read_folder(&self, folder: String) {
        let imp = self.imp();
        let target = if folder.is_empty() {
            Some(Target::Local(self.current_path()))
        } else {
            self.interpret_typed(&folder)
        };
        let (file, title) = match target {
            Some(Target::Local(path)) => {
                let title = utils::format_path_for_display(&path);
                (Some(crate::gfile::file(&path)), Some(title))
            }
            // Only if it is mounted already. Asked of the URI, the file has no path unless
            // gvfs is serving it, and listing would otherwise mount nothing and fail.
            Some(Target::Remote { uri, .. }) => {
                let file = gio::File::for_uri(&uri);
                let title = match file.path() {
                    Some(path) => utils::format_path_for_display(&path),
                    None => glib::Uri::unescape_string(&uri, None)
                        .map_or(uri.clone(), |text| text.to_string()),
                };
                (file.path().is_some().then_some(file), Some(title))
            }
            None => (None, None),
        };

        let mut completion = imp.completion.borrow_mut();
        if let Some(previous) = completion.reading.take() {
            previous.abort();
        }
        completion.folder = Some(folder.clone());
        completion.folder_title = title;
        let Some(file) = file else {
            completion.listing = Listing::Unknown;
            return;
        };
        completion.listing = Listing::Loading;

        let reading = glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            async move {
                let listing = list(file).await;
                let tab_waiting = {
                    let mut completion = panel.imp().completion.borrow_mut();
                    if completion.folder.as_deref() != Some(folder.as_str()) {
                        return;
                    }
                    completion.listing = listing;
                    completion.reading = None;
                    std::mem::take(&mut completion.tab_waiting)
                };
                if !panel.address_has_focus() {
                    return;
                }
                panel.refresh_completion();
                if tab_waiting {
                    panel.tab_complete();
                }
            }
        ));
        completion.reading = Some(reading);
    }

    /// Works out the rows for the text as it stands, shows or hides the popup, and marks
    /// the text if it cannot be right. Then writes out the folder the history says is
    /// meant, if it says so.
    fn refresh_completion(&self) {
        let imp = self.imp();
        let Some(widgets) = imp.completion_widgets.get() else { return };
        // With a folder written out after it, the rows are still for what the user wrote.
        let text = imp
            .completion
            .borrow()
            .typed
            .clone()
            .unwrap_or_else(|| imp.path_entry.text().to_string());
        let (_, start) = split(&text);

        let servers = imp.settings.get().map(crate::remote::recent_servers).unwrap_or_default();
        let mut rows = server_matches(&text, &servers);
        rows.extend(bookmark_matches(
            &text,
            &imp.bookmarks.borrow(),
            utils::format_path_for_display,
        ));

        let (names, folder_title, missing) = {
            let completion = imp.completion.borrow();
            let typed = Emphasis::label_start(start.chars().count());
            let names: Vec<Candidate> = match &completion.listing {
                Listing::Ready(candidates) => matching(candidates, start, imp.show_hidden.get())
                    .into_iter()
                    .map(|name| Candidate { emphasis: typed.clone(), ..name.clone() })
                    .collect(),
                _ => Vec::new(),
            };
            let missing = match &completion.listing {
                Listing::Ready(_) => None,
                Listing::Missing => Some(true),
                Listing::None | Listing::Loading | Listing::Unknown => Some(false),
            };
            (names, completion.folder_title.clone(), missing)
        };

        // The history, less what is on the list already in another form and where the
        // panel stands.
        let folder_prefix =
            folder_title.as_deref().map(|folder| format!("{}/", folder.trim_end_matches('/')));
        let here = utils::format_path_for_display(&self.current_path());
        let taken: Vec<String> = rows
            .iter()
            .map(|row| row.shown.trim_end_matches('/').to_owned())
            .chain(names.iter().filter_map(|name| {
                folder_prefix.as_ref().map(|prefix| format!("{prefix}{}", name.shown))
            }))
            .chain(std::iter::once(here.trim_end_matches('/').to_owned()))
            .collect();
        // Bold as they were found: a path as far as it was typed, words where they matched.
        let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        let emphasis = |place: &Place| match &folder_prefix {
            Some(prefix) if text.contains('/') => {
                Emphasis::detail_start(prefix.chars().count() + start.chars().count())
            }
            _ => Emphasis::words(place, &words),
        };
        let remembered: Vec<Candidate> = places::with(|history, now| {
            place_matches(history, &text, folder_title.as_deref(), start, now)
                .into_iter()
                .filter(|place| !taken.iter().any(|t| t == place.title.trim_end_matches('/')))
                .take(MAX_PLACE_ROWS)
                .map(|place| Candidate { emphasis: emphasis(place), ..place_candidate(place) })
                .collect()
        });
        rows.extend(remembered);

        let wrong = match missing {
            None => names.is_empty() && !start.is_empty() && rows.is_empty(),
            Some(missing) => missing,
        };
        rows.extend(names);
        if wrong {
            imp.path_entry.add_css_class("error");
        } else {
            imp.path_entry.remove_css_class("error");
        }

        // Nothing more to offer: the one candidate left is a file, written out in full.
        let finished =
            rows.len() == 1 && !rows[0].is_dir && !rows[0].whole && rows[0].shown == start;
        let labels: Vec<String> = rows.iter().map(|row| row.label.clone()).collect();
        let empty = rows.is_empty();
        // While the arrows are on a row, a listing landing does not take them off it.
        let walked_to = {
            let completion = imp.completion.borrow();
            let walking = completion.typed.is_some() && !completion.written_out;
            let selected = widgets.selection.selected() as usize;
            walking
                .then(|| completion.rows.get(selected).cloned())
                .flatten()
                .and_then(|row| rows.iter().position(|new| new.shown == row.shown))
        };
        imp.completion.borrow_mut().rows = rows;
        // After the rows are in place: splicing binds the visible ones, which reads them.
        widgets.rows.splice(
            0,
            widgets.rows.n_items(),
            &labels.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        widgets
            .selection
            .set_selected(walked_to.map_or(gtk::INVALID_LIST_POSITION, |row| row as u32));

        if empty || finished {
            self.hide_completion();
        } else {
            self.show_completion();
        }

        self.write_out(&text);
    }

    /// Writes out, after what was typed, the folder the history says is meant — selected,
    /// so that typing on replaces it, Backspace takes it back and Enter goes there, as
    /// Firefox's address bar does with an address. Up to its slash, and no further: the
    /// next folder down is written out when the next letter is typed.
    ///
    /// Only for a name being typed at the end of the text, and only for a folder the
    /// listing has — the history may remember one that has gone, and a share that is not
    /// mounted has no listing. Never when what is typed is a whole name already:
    /// `/data/proj` is not to become `/data/proj-old/`.
    fn write_out(&self, text: &str) {
        let imp = self.imp();
        let entry = imp.path_entry.get();
        let (folder, start) = split(text);
        let child = {
            let completion = imp.completion.borrow();
            if completion.typed.is_some() || !completion.typed_at_end || start.is_empty() {
                return;
            }
            if entry.text() != text
                || entry.position() != text.chars().count() as i32
                || entry.selection_bounds().is_some()
            {
                return;
            }
            let (Listing::Ready(candidates), Some(folder_title)) =
                (&completion.listing, completion.folder_title.as_deref())
            else {
                return;
            };
            let Some(child) =
                places::with(|history, now| history.autofill_child(folder_title, start, now))
            else {
                return;
            };
            let start_lower = start.to_lowercase();
            let there = candidates.iter().any(|name| name.is_dir && name.shown == child);
            let typed_is_a_name =
                candidates.iter().any(|name| name.shown.to_lowercase() == start_lower);
            if !there || typed_is_a_name {
                return;
            }
            child
        };

        self.put_text_quietly(&format!("{folder}{child}/"));
        entry.select_region((folder.chars().count() + start.chars().count()) as i32, -1);
        let mut completion = imp.completion.borrow_mut();
        completion.typed = Some(text.to_owned());
        completion.written_out = true;
    }

    /// What the entry shows — written out, or a row's — is taken as typed: its folder is
    /// read, and its names come up.
    fn take_shown_as_typed(&self) {
        {
            let mut completion = self.imp().completion.borrow_mut();
            if completion.typed.take().is_none() {
                return;
            }
            completion.written_out = false;
        }
        self.ensure_listing();
        self.refresh_completion();
    }

    /// Back to what was typed, with no row picked.
    fn restore_typed(&self) {
        let typed = {
            let mut completion = self.imp().completion.borrow_mut();
            completion.written_out = false;
            completion.typed.take()
        };
        if let Some(typed) = typed {
            self.put_text_quietly(&typed);
            self.imp().path_entry.set_position(-1);
        }
        if let Some(widgets) = self.imp().completion_widgets.get() {
            widgets.selection.set_selected(gtk::INVALID_LIST_POSITION);
        }
    }

    /// Tab: as far as every candidate agrees, or the only one; when there is no further to
    /// go, the next row.
    fn tab_complete(&self) {
        let imp = self.imp();
        if !self.ensure_listing() {
            let mut completion = imp.completion.borrow_mut();
            if matches!(completion.listing, Listing::Loading) {
                completion.tab_waiting = true;
                return;
            }
        }

        let rows = imp.completion.borrow().rows.clone();
        if rows.is_empty() {
            imp.path_entry.error_bell();
            return;
        }
        // Already walking the rows: on to the next.
        let walking = imp.completion.borrow().typed.is_some();
        if !walking {
            if let [only] = rows.as_slice() {
                self.accept(only.clone());
                return;
            }

            let text = imp.path_entry.text().to_string();
            let (folder, start) = split(&text);
            let names: Vec<&Candidate> = rows.iter().filter(|row| !row.whole).collect();
            if let Some(common) = common_start(&names)
                && common.chars().count() > start.chars().count()
            {
                imp.path_entry.set_text(&format!("{folder}{common}"));
                imp.path_entry.set_position(-1);
                return;
            }
        }

        // Nothing to add: walk the list instead, as a shell's menu completion does — and
        // past the last row, back to what was typed.
        let Some(widgets) = imp.completion_widgets.get() else { return };
        if !widgets.popover.is_visible() {
            self.show_completion();
        }
        let count = widgets.rows.n_items();
        match widgets.selection.selected() {
            gtk::INVALID_LIST_POSITION => self.preview_row(0),
            current if current + 1 < count => self.preview_row(current + 1),
            _ => self.restore_typed(),
        }
    }

    /// The row at `position`.
    fn row(&self, position: u32) -> Option<Candidate> {
        self.imp().completion.borrow().rows.get(position as usize).cloned()
    }

    /// Shows a row's text in the entry, as Firefox does while its rows are walked: Enter
    /// goes there, and typing on goes on from it. What was typed is kept for Escape.
    fn preview_row(&self, position: u32) {
        let Some(candidate) = self.row(position) else { return };
        let text = self.text_for(&candidate);
        self.remember_pick(&candidate, &text);
        {
            let imp = self.imp();
            let typed = imp.path_entry.text().to_string();
            let mut completion = imp.completion.borrow_mut();
            completion.typed.get_or_insert(typed);
            completion.written_out = false;
        }
        self.put_text_quietly(&text);
        self.imp().path_entry.set_position(-1);
        self.select_row(position);
    }

    /// Goes where a row leads: Enter on it, or a click.
    ///
    /// A name and a bookmark by their path, so a file is shown in its folder; a place from
    /// the history by its location, which mounts a share as typing it would; a server as the
    /// network menu goes to one, where the server says to start.
    fn go_row(&self, position: u32) {
        let Some(candidate) = self.row(position) else { return };
        let text = self.text_for(&candidate);
        self.remember_pick(&candidate, &text);
        // What a failure leaves in the entry, marked, to be put right.
        self.imp().completion.borrow_mut().typed = None;
        self.put_text_quietly(&text);
        self.hide_completion();

        match (&candidate.location, &candidate.path) {
            (Some(location), _) => self.go_to_location(location, &text),
            (None, Some(path)) => self.go_to(Target::Local(path.clone())),
            (None, None) => self.go_to(Target::Remote {
                uri: candidate.shown.clone(),
                landing: crate::remote::Landing::WhereTheServerStarts,
            }),
        }
    }

    /// Puts a candidate into the entry as if it had been typed. A folder gets its slash,
    /// and its own contents come up next; a file is where the completion ends.
    fn accept(&self, candidate: Candidate) {
        let text = self.text_for(&candidate);
        self.remember_pick(&candidate, &text);
        let entry = &self.imp().path_entry;
        entry.set_text(&text);
        entry.set_position(-1);
    }

    /// The text a row stands for, in the folder of what was typed.
    fn text_for(&self, candidate: &Candidate) -> String {
        let imp = self.imp();
        let typed = imp
            .completion
            .borrow()
            .typed
            .clone()
            .unwrap_or_else(|| imp.path_entry.text().to_string());
        let (folder, _) = split(&typed);

        let mut text = if candidate.whole {
            candidate.shown.clone()
        } else {
            format!("{folder}{}", candidate.shown)
        };
        if candidate.is_dir && !text.ends_with('/') {
            text.push('/');
        }
        text
    }

    /// Remembers what a row put into the entry with the path behind it, so that the entry
    /// can read it back — see [`Completion::picks`].
    fn remember_pick(&self, candidate: &Candidate, text: &str) {
        let path = candidate.path.clone().or_else(|| {
            // A share from the history: its path, if it is mounted.
            candidate.location.as_deref().and_then(|location| gio::File::for_uri(location).path())
        });
        if let Some(path) = path {
            self.remember_shown(text, path);
        }
    }

    /// Remembers that `text`, which the entry was given, is `path`.
    pub(super) fn remember_shown(&self, text: &str, path: PathBuf) {
        let mut completion = self.imp().completion.borrow_mut();
        let text = text.trim_end_matches('/').to_owned();
        completion.picks.retain(|(known, _)| *known != text);
        completion.picks.push((text, path));
        if completion.picks.len() > MAX_PICKS {
            completion.picks.remove(0);
        }
    }

    fn select_row(&self, position: u32) {
        let Some(widgets) = self.imp().completion_widgets.get() else { return };
        widgets.selection.set_selected(position);
        widgets.view.scroll_to(position, gtk::ListScrollFlags::NONE, None);
    }

    fn show_completion(&self) {
        let Some(widgets) = self.imp().completion_widgets.get() else { return };
        let entry = self.imp().path_entry.get();
        // As wide as the field and lined up under it, as Firefox's list is. `width()` would
        // be the text area alone, short of the field by its padding and border; the bounds
        // are the field as drawn.
        let Some(field) = entry.compute_bounds(&entry) else { return };
        let width = field.width().round() as i32;
        widgets.popover.set_size_request(width, -1);
        widgets.popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
            field.x().round() as i32,
            field.y().round() as i32,
            width,
            field.height().round() as i32,
        )));
        if !widgets.popover.is_visible() {
            widgets.popover.popup();
        }
    }

    fn hide_completion(&self) {
        if let Some(widgets) = self.imp().completion_widgets.get()
            && widgets.popover.is_visible()
        {
            widgets.popover.popdown();
        }
    }

    /// The entry has lost the keyboard: the list goes, and so does the read behind it. The
    /// folder is forgotten too, so coming back reads it afresh.
    pub(super) fn stop_completing(&self) {
        self.hide_completion();
        let mut completion = self.imp().completion.borrow_mut();
        if let Some(reading) = completion.reading.take() {
            reading.abort();
        }
        completion.folder = None;
        completion.folder_title = None;
        completion.listing = Listing::None;
        completion.tab_waiting = false;
        completion.typed = None;
        completion.written_out = false;
    }

    /// Takes the popup off the entry. From the panel's `dispose`.
    pub(super) fn drop_completion(&self) {
        if let Some(widgets) = self.imp().completion_widgets.get() {
            widgets.popover.unparent();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool) -> Candidate {
        Candidate {
            shown: name.to_owned(),
            label: name.to_owned(),
            detail: None,
            emphasis: Emphasis::default(),
            path: Some(PathBuf::from("/x").join(name)),
            is_dir,
            whole: false,
            icon: "",
            location: None,
        }
    }

    fn names(found: &[&Candidate]) -> Vec<String> {
        found.iter().map(|candidate| candidate.shown.clone()).collect()
    }

    #[test]
    fn the_text_splits_at_its_last_slash() {
        assert_eq!(split("/home/u/Do"), ("/home/u/", "Do"));
        assert_eq!(split("/home/u/"), ("/home/u/", ""));
        assert_eq!(split("Do"), ("", "Do"));
        assert_eq!(split(""), ("", ""));
        assert_eq!(split("sftp://example-server/mnt/st"), ("sftp://example-server/mnt/", "st"));
    }

    #[test]
    fn a_name_is_matched_by_its_start_whatever_the_case() {
        let all = [
            entry("Documents", true),
            entry("Downloads", true),
            entry("dotfiles.txt", false),
            entry("Music", true),
        ];
        assert_eq!(names(&matching(&all, "do", false)), ["Documents", "Downloads", "dotfiles.txt"]);
        assert_eq!(names(&matching(&all, "DOW", false)), ["Downloads"]);
        assert_eq!(matching(&all, "x", false).len(), 0);
        assert_eq!(matching(&all, "", false).len(), 4);
    }

    #[test]
    fn hidden_names_come_only_when_asked_for() {
        let all = [entry(".config", true), entry("code", true)];
        assert_eq!(names(&matching(&all, "", false)), ["code"]);
        assert_eq!(names(&matching(&all, "", true)), [".config", "code"]);
        assert_eq!(names(&matching(&all, ".c", false)), [".config"]);
    }

    #[test]
    fn the_common_start_is_as_far_as_everyone_agrees() {
        let all = [entry("Documents", true), entry("Downloads", true)];
        let refs: Vec<&Candidate> = all.iter().collect();
        assert_eq!(common_start(&refs).as_deref(), Some("Do"));

        let one = [entry("Music", true)];
        let refs: Vec<&Candidate> = one.iter().collect();
        assert_eq!(common_start(&refs).as_deref(), Some("Music"));

        assert_eq!(common_start(&[]), None);
    }

    /// Case is ignored in the comparison, and the first candidate's letters are kept.
    #[test]
    fn the_common_start_ignores_case_and_keeps_the_first_spelling() {
        let all = [entry("Проекты", true), entry("проекция.txt", false)];
        let refs: Vec<&Candidate> = all.iter().collect();
        assert_eq!(common_start(&refs).as_deref(), Some("Проек"));

        let disjoint = [entry("alpha", true), entry("beta", true)];
        let refs: Vec<&Candidate> = disjoint.iter().collect();
        assert_eq!(common_start(&refs).as_deref(), Some(""));
    }

    #[test]
    fn folders_come_before_files() {
        let mut all = vec![
            entry("b.txt", false),
            entry("a.txt", false),
            entry("Zeta", true),
            entry("alpha", true),
        ];
        sort(&mut all);
        let shown: Vec<&str> = all.iter().map(|c| c.shown.as_str()).collect();
        assert_eq!(shown, ["alpha", "Zeta", "a.txt", "b.txt"]);
    }

    #[test]
    fn a_server_is_offered_by_the_start_of_its_address() {
        let servers = ["sftp://example-server/".to_owned(), "smb://nas/share".to_owned()];
        let found = server_matches("sf", &servers);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].shown, "sftp://example-server/");
        assert!(found[0].whole && found[0].is_dir);

        assert_eq!(server_matches("S", &servers).len(), 2);
        assert!(server_matches("", &servers).is_empty());
        // Already written out: nothing to add.
        assert!(server_matches("sftp://example-server/", &servers).is_empty());
    }

    #[test]
    fn a_word_finds_places_by_their_name_and_a_path_by_its_start() {
        let mut history = Places::default();
        history.visit("/home/u/projects/src/infra", "/home/u/projects/src/infra", 1);
        history.visit("/home/u/music", "/home/u/music", 1);
        let found = |text: &str, folder: Option<&str>, start: &str| -> Vec<String> {
            place_matches(&history, text, folder, start, 1)
                .into_iter()
                .map(|place| place.title.clone())
                .collect()
        };

        assert_eq!(found("infra", Some("/home/u"), "infra"), ["/home/u/projects/src/infra"]);
        assert_eq!(found("/home/u/pr", Some("/home/u"), "pr"), ["/home/u/projects/src/infra"]);
        // Relative, through the folder the text names.
        assert_eq!(found("~/mu", Some("/home/u/"), "mu"), ["/home/u/music"]);
        assert_eq!(found("/", Some("/"), "").len(), 2);
        // A folder the text names but nobody could read: nothing to search under.
        assert!(found("nowhere:/x/", None, "").is_empty());
    }

    #[test]
    fn a_place_is_offered_by_its_name_and_goes_by_its_location() {
        let mut history = Places::default();
        history.visit("sftp://example-server/mnt/storage", "sftp://example-server/mnt/storage", 1);
        history.visit("/home/u/Музыка", "/home/u/Музыка", 1);
        let rows: Vec<Candidate> = history.iter().map(place_candidate).collect();

        assert_eq!(rows[0].label, "storage");
        assert_eq!(rows[0].detail.as_deref(), Some("sftp://example-server/mnt/storage"));
        assert_eq!(rows[0].location.as_deref(), Some("sftp://example-server/mnt/storage"));
        // Not asked of gvfs for every row: only once the row is taken.
        assert_eq!(rows[0].path, None);
        assert_eq!(rows[1].path, Some(PathBuf::from("/home/u/Музыка")));
        assert!(rows.iter().all(|row| row.whole && row.is_dir));
    }

    #[test]
    fn what_was_typed_is_bold_and_the_rest_is_escaped() {
        assert_eq!(marked("Documents", &[(0, 3)]), "<b>Doc</b>uments");
        assert_eq!(marked("a<b>&c", &[(0, 1)]), "<b>a</b>&lt;b&gt;&amp;c");
        assert_eq!(marked("Проекты", &[(3, 6)]), "Про<b>ект</b>ы");
        assert_eq!(marked("x", &[(0, 5)]), "<b>x</b>");
        assert_eq!(marked("plain", &[]), "plain");
    }

    #[test]
    fn a_place_is_bold_where_the_words_matched_it() {
        let mut history = Places::default();
        history.visit("/a/Projects/pro/infra", "/a/Projects/pro/infra", 1);
        let place = history.iter().next().unwrap();

        // Not every "pro" there is: each word where it was found, the last in the name.
        let found = Emphasis::words(place, &["pro".to_owned(), "INF".to_owned()]);
        assert_eq!(found.detail, [(3, 6), (16, 19)]);
        assert_eq!(found.label, [(0, 3)]);
        assert_eq!(marked(&place.name(), &found.label), "<b>inf</b>ra");
    }

    #[test]
    fn a_bookmark_is_offered_by_its_name_while_the_text_is_a_word() {
        use super::super::bookmarks::{Bookmark, Place};
        let bookmarks = [
            Bookmark {
                name: "Downloads".to_owned(),
                place: Place::Path(PathBuf::from("/home/u/Downloads")),
            },
            Bookmark { name: "Work".to_owned(), place: Place::Path(PathBuf::from("/srv/work")) },
            Bookmark {
                name: "Storage".to_owned(),
                place: Place::Address("sftp://example-server/mnt/storage".to_owned()),
            },
        ];
        let show = |path: &Path| path.display().to_string();

        let found = bookmark_matches("dow", &bookmarks, show);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].shown, "/home/u/Downloads");
        assert_eq!(found[0].label, "Downloads");
        assert_eq!(found[0].detail.as_deref(), Some("/home/u/Downloads"));
        assert_eq!(found[0].emphasis, Emphasis::label_start(3));

        // Not mounted, it goes by its address, which the row's location mounts.
        let found = bookmark_matches("sto", &bookmarks, show);
        assert_eq!(found[0].shown, "sftp://example-server/mnt/storage");
        assert_eq!(found[0].location.as_deref(), Some("sftp://example-server/mnt/storage"));
        assert_eq!(found[0].path, None);

        assert!(bookmark_matches("/home/u/Dow", &bookmarks, show).is_empty());
        assert!(bookmark_matches("", &bookmarks, show).is_empty());
    }
}
