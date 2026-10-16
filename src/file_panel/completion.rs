//! Completing what is typed into the path entry.
//!
//! The text is split at its last slash into a folder and the start of a name in it. The
//! folder is read through [`super::FilePanel::interpret_typed`], so anything the entry
//! takes — a relative path, `~`, an address on a share that is already mounted, a Drive
//! folder by its title — is completed as it would be gone to. The folder's contents are
//! listed once, asynchronously through GIO (Gio's own pool for a local folder, D-Bus for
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

/// One thing the popup offers.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Candidate {
    /// What goes into the entry: a name in the folder, or the whole text for a server or
    /// a bookmark.
    pub shown: String,
    /// What the row says.
    pub label: String,
    /// Where it really is, when that is known — on Google Drive the shown name is a title
    /// and the path is made of ids.
    pub path: Option<PathBuf>,
    pub is_dir: bool,
    /// Replaces the whole text rather than the name being typed.
    pub whole: bool,
    pub icon: &'static str,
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
            path: None,
            is_dir: true,
            whole: true,
            icon: "folder-remote-symbolic",
        })
        .collect()
}

/// The bookmarks whose name begins with the text: `(name, path)` each, and `show` to say
/// how a path reads in the entry.
///
/// Only while the text is a bare word. Once it has a slash in it, it is a path, and the
/// folder it names is what to complete from.
pub(super) fn bookmark_matches(
    text: &str,
    bookmarks: &[(String, PathBuf)],
    show: impl Fn(&Path) -> String,
) -> Vec<Candidate> {
    if text.is_empty() || text.contains('/') {
        return Vec::new();
    }
    let text_lower = text.to_lowercase();
    bookmarks
        .iter()
        .filter(|(name, _)| name.to_lowercase().starts_with(&text_lower))
        .map(|(name, path)| {
            let shown = show(path);
            Candidate {
                label: format!("{name} — {shown}"),
                shown,
                path: Some(path.clone()),
                is_dir: true,
                whole: true,
                icon: "user-bookmarks-symbolic",
            }
        })
        .collect()
}

/// Folders first, then files, both by name — as the panel lists them.
fn sort(candidates: &mut [Candidate]) {
    candidates.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.shown.to_lowercase().cmp(&b.shown.to_lowercase()))
    });
}

/// Lists a folder for completion.
async fn list(folder: gio::File) -> Listing {
    let enumerator = match folder
        .enumerate_children_future(
            ATTRIBUTES,
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
        .await
    {
        Ok(enumerator) => enumerator,
        Err(error)
            if error.matches(gio::IOErrorEnum::NotFound)
                || error.matches(gio::IOErrorEnum::NotDirectory) =>
        {
            return Listing::Missing
        }
        Err(_) => return Listing::Unknown,
    };

    let mut candidates = Vec::new();
    while candidates.len() < MAX_CANDIDATES {
        let Ok(batch) = enumerator
            .next_files_future(BATCH, glib::Priority::DEFAULT)
            .await
        else {
            break;
        };
        if batch.is_empty() {
            break;
        }
        for info in batch {
            let is_dir = info.file_type() == gio::FileType::Directory;
            let shown = info.display_name().to_string();
            candidates.push(Candidate {
                icon: utils::get_file_icon(Path::new(&shown), is_dir, false),
                label: shown.clone(),
                path: folder.child(info.name()).path(),
                shown,
                is_dir,
                whole: false,
            });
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
        factory.connect_setup(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.append(&gtk::Image::new());
            row.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .build(),
            );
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
                if let Some(label) = row.last_child().and_downcast::<gtk::Label>() {
                    label.set_text(&candidate.label);
                }
            }
        ));

        let view = gtk::ListView::builder()
            .model(&selection)
            .factory(&factory)
            .single_click_activate(true)
            .can_focus(false)
            .build();
        // What the bookmarks list wears, and for the same reason: without it a row the
        // arrows or Tab have picked looks no different from the rest.
        view.add_css_class("navigation-sidebar");
        view.connect_activate(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, position| panel.accept_row(position)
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

        let _ = imp.completion_widgets.set(Widgets {
            popover,
            rows,
            selection,
            view,
        });

        entry.connect_changed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.complete_on_change()
        ));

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
        let imp = self.imp();
        imp.address_quiet.set(true);
        imp.path_entry.set_text(text);
        imp.address_quiet.set(false);
        imp.completion.borrow_mut().picks.clear();
        self.hide_completion();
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

        match key {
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
                let step = if key == Key::Down { 1 } else { rows - 1 };
                let next = match widgets.selection.selected() {
                    gtk::INVALID_LIST_POSITION if key == Key::Down => 0,
                    gtk::INVALID_LIST_POSITION => rows - 1,
                    current => (current + step) % rows,
                };
                self.select_row(next);
            }
            Key::Return | Key::KP_Enter if shown => {
                let selected = widgets.selection.selected();
                if selected == gtk::INVALID_LIST_POSITION {
                    return glib::Propagation::Proceed;
                }
                self.accept_row(selected);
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
        let file = match target {
            Some(Target::Local(path)) => Some(gio::File::for_path(path)),
            // Only if it is mounted already. Asked of the URI, the file has no path unless
            // gvfs is serving it, and listing would otherwise mount nothing and fail.
            Some(Target::Remote { uri, .. }) => {
                Some(gio::File::for_uri(&uri)).filter(|file| file.path().is_some())
            }
            None => None,
        };

        let mut completion = imp.completion.borrow_mut();
        if let Some(previous) = completion.reading.take() {
            previous.abort();
        }
        completion.folder = Some(folder.clone());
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
    /// the text if it cannot be right.
    fn refresh_completion(&self) {
        let imp = self.imp();
        let Some(widgets) = imp.completion_widgets.get() else { return };
        let text = imp.path_entry.text().to_string();
        let (_, start) = split(&text);

        let servers = imp
            .settings
            .get()
            .map(crate::remote::recent_servers)
            .unwrap_or_default();
        let mut rows = server_matches(&text, &servers);
        rows.extend(bookmark_matches(
            &text,
            &imp.bookmarks.borrow(),
            utils::format_path_for_display,
        ));

        let wrong = {
            let completion = imp.completion.borrow();
            match &completion.listing {
                Listing::Ready(candidates) => {
                    let found = matching(candidates, start, imp.show_hidden.get());
                    let none = found.is_empty();
                    rows.extend(found.into_iter().cloned());
                    none && !start.is_empty() && rows.is_empty()
                }
                Listing::Missing => true,
                Listing::None | Listing::Loading | Listing::Unknown => false,
            }
        };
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
        imp.completion.borrow_mut().rows = rows;
        // After the rows are in place: splicing binds the visible ones, which reads them.
        widgets.rows.splice(
            0,
            widgets.rows.n_items(),
            &labels.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        widgets.selection.set_selected(gtk::INVALID_LIST_POSITION);

        if empty || finished {
            self.hide_completion();
        } else {
            self.show_completion();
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
        if let [only] = rows.as_slice() {
            self.accept(only.clone());
            return;
        }

        let text = imp.path_entry.text().to_string();
        let (folder, start) = split(&text);
        let names: Vec<&Candidate> = rows.iter().filter(|row| !row.whole).collect();
        if let Some(common) = common_start(&names) {
            if common.chars().count() > start.chars().count() {
                imp.path_entry.set_text(&format!("{folder}{common}"));
                imp.path_entry.set_position(-1);
                return;
            }
        }

        // Nothing to add: walk the list instead, as a shell's menu completion does.
        let Some(widgets) = imp.completion_widgets.get() else { return };
        if !widgets.popover.is_visible() {
            self.show_completion();
        }
        let count = widgets.rows.n_items();
        let next = match widgets.selection.selected() {
            gtk::INVALID_LIST_POSITION => 0,
            current => (current + 1) % count,
        };
        self.select_row(next);
    }

    fn accept_row(&self, position: u32) {
        let candidate = self
            .imp()
            .completion
            .borrow()
            .rows
            .get(position as usize)
            .cloned();
        if let Some(candidate) = candidate {
            self.accept(candidate);
        }
    }

    /// Puts a candidate into the entry. A folder gets its slash, and its own contents come
    /// up next; a file is where the completion ends.
    fn accept(&self, candidate: Candidate) {
        let imp = self.imp();
        let text = imp.path_entry.text().to_string();
        let (folder, _) = split(&text);

        let mut new_text = if candidate.whole {
            candidate.shown.clone()
        } else {
            format!("{folder}{}", candidate.shown)
        };
        if candidate.is_dir && !new_text.ends_with('/') {
            new_text.push('/');
        }

        if let Some(path) = &candidate.path {
            let mut completion = imp.completion.borrow_mut();
            completion
                .picks
                .push((new_text.trim_end_matches('/').to_owned(), path.clone()));
            if completion.picks.len() > MAX_PICKS {
                completion.picks.remove(0);
            }
        }

        imp.path_entry.set_text(&new_text);
        imp.path_entry.set_position(-1);
    }

    fn select_row(&self, position: u32) {
        let Some(widgets) = self.imp().completion_widgets.get() else { return };
        widgets.selection.set_selected(position);
        widgets
            .view
            .scroll_to(position, gtk::ListScrollFlags::NONE, None);
    }

    fn show_completion(&self) {
        let Some(widgets) = self.imp().completion_widgets.get() else { return };
        let entry = self.imp().path_entry.get();
        // As wide as the entry and lined up under it.
        let width = entry.width();
        widgets.popover.set_size_request(width, -1);
        widgets
            .popover
            .set_pointing_to(Some(&gtk::gdk::Rectangle::new(0, 0, width, entry.height())));
        if !widgets.popover.is_visible() {
            widgets.popover.popup();
        }
    }

    fn hide_completion(&self) {
        if let Some(widgets) = self.imp().completion_widgets.get() {
            if widgets.popover.is_visible() {
                widgets.popover.popdown();
            }
        }
    }

    /// The entry has lost the keyboard: the list goes, and so does the read behind it. The
    /// folder is forgotten too, so coming back reads it afresh.
    fn stop_completing(&self) {
        self.hide_completion();
        let mut completion = self.imp().completion.borrow_mut();
        if let Some(reading) = completion.reading.take() {
            reading.abort();
        }
        completion.folder = None;
        completion.listing = Listing::None;
        completion.tab_waiting = false;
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
            path: Some(PathBuf::from("/x").join(name)),
            is_dir,
            whole: false,
            icon: "",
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
        assert_eq!(
            names(&matching(&all, "do", false)),
            ["Documents", "Downloads", "dotfiles.txt"]
        );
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
    fn a_bookmark_is_offered_by_its_name_while_the_text_is_a_word() {
        let bookmarks = [
            ("Downloads".to_owned(), PathBuf::from("/home/u/Downloads")),
            ("Work".to_owned(), PathBuf::from("/srv/work")),
        ];
        let show = |path: &Path| path.display().to_string();

        let found = bookmark_matches("dow", &bookmarks, show);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].shown, "/home/u/Downloads");
        assert_eq!(found[0].label, "Downloads — /home/u/Downloads");

        assert!(bookmark_matches("/home/u/Dow", &bookmarks, show).is_empty());
        assert!(bookmark_matches("", &bookmarks, show).is_empty());
    }
}
