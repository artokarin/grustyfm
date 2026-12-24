// SPDX-License-Identifier: GPL-3.0-or-later

//! The F5 and F6 dialogs: where to, what, and how — and the same dialog for the links made
//! from the menu of files.
//!
//! Where to is a path to edit, read as the path entry reads one — through the panel the
//! files go to, so `~`, a path relative to its folder and a server's address all mean
//! what they mean there — and taken as Total Commander takes it ([`crate::destination`]):
//! a folder, made if it is not there, or for one item the name it is to have. A line under
//! it says what that will be, a moment after the typing stops; the answer is greyed while
//! the path is refused. An address that is not mounted is judged only once it is, when the
//! button is pressed: mounting is what the button does, not what a letter does.
//!
//! How is folded away. A move is offered only what applies to it: no MD5 pass — the
//! source would be gone before it could be compared — and no choice about links — one
//! skipped by a move would be deleted with its source. Writing directly to the disk, where
//! the move copies.
//!
//! A link is put where a copy would go, and held to rules of its own ([`crate::links`]).
//! A symbolic one has a single option, not folded: whether the path in it is relative —
//! remembered as soon as it is flipped. The line under the path says what that path will be.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{ApplicationWindow, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use tr::tr;

use crate::aside::Latest;
use crate::copy_manager::WriteMode;
use crate::copy_plan::SymlinkMode;
use crate::destination::{self, Arrival, Destination, Refusal};
use crate::file_entry::Named;
use crate::file_panel::FilePanel;
use crate::links::{self, LinkKind};
use crate::location::Target;
use crate::ui;

use super::AppWindow;
use super::copy_ops::CopyOptions;

/// What the dialog is for: F5's copy or F6's move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transfer {
    Copy,
    Move,
}

/// Whether a symbolic link holds the way to its file rather than the file's path: the
/// dialog's switch, as it was left.
pub(crate) const LINK_RELATIVE_KEY: &str = "link-relative";

/// What the dialog is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Transfer(Transfer),
    Link(LinkKind),
}

/// What the dialog hands on once it has closed: a copy's or a move's options, or whether a
/// symbolic link's path is relative.
enum Start {
    Transfer(Box<dyn FnOnce(CopyOptions, Arrival)>),
    Link(Box<dyn FnOnce(bool, Arrival)>),
}

/// The dialog's answers.
const CANCEL: &str = "cancel";
const GO: &str = "go";

/// How long the typing has to rest before the path is asked about.
const SETTLE: Duration = Duration::from_millis(150);

/// What the dialog makes of the path typed.
enum Verdict {
    /// A path on this machine, judged; and why writing past the cache would do nothing
    /// there, if it would not.
    Here {
        judged: Result<Destination, Refusal>,
        nothing_written: Option<String>,
        /// What the one symbolic link will hold.
        link_text: Option<PathBuf>,
        /// The links go onto a mount, where the path in one is always relative.
        always_relative: bool,
    },
    /// An address not mounted yet, judged once it is.
    Server,
}

/// A copy's or a move's options.
struct TransferSwitches {
    checksum: adw::SwitchRow,
    direct: adw::SwitchRow,
    /// No progress window: for this transfer only, from the setting's choice.
    background: adw::SwitchRow,
    /// Which of [`LINKS`].
    links: adw::ComboRow,
}

/// What a copy may do with symbolic links, in the order its row lists it.
const LINKS: [SymlinkMode; 3] =
    [SymlinkMode::Preserve, SymlinkMode::Skip, SymlinkMode::FollowFiles];

/// The dialog's state, shared by its handlers.
struct Dialog {
    purpose: Purpose,
    dialog: glib::WeakRef<adw::AlertDialog>,
    sources: Vec<Named>,
    /// The panel the files go to by default: it reads what is typed.
    panel: FilePanel,
    entry: gtk::Entry,
    /// The folder the field was filled in with.
    opened_on: PathBuf,
    /// What the path will do, or why it will not.
    verdict: gtk::Label,
    /// A copy's or a move's; `None` for a link.
    switches: Option<TransferSwitches>,
    /// A symbolic link's, the path in it relative; `None` for anything else.
    relative: Option<adw::SwitchRow>,
    /// Bumped with every edit: a verdict on older text is dropped when it arrives.
    generation: Cell<u64>,
    /// The question about the text as it is: the next edit makes it of no use.
    asks: Latest,
    /// What the button set off; closing the dialog calls it off.
    closed: gio::Cancellable,
    /// Pressed, and busy mounting, judging or making folders.
    going: Cell<bool>,
    start: RefCell<Option<Start>>,
}

impl AppWindow {
    /// The F5 or the F6 dialog, opened on `target_dir` in `target_panel`; `start` is handed
    /// what was chosen once the dialog has closed. The sources are named as their rows were —
    /// on Google Drive by titles, where the paths end in ids.
    pub(crate) fn show_transfer_dialog(
        parent_window: &ApplicationWindow,
        transfer: Transfer,
        sources: &[Named],
        target_dir: &Path,
        target_panel: &FilePanel,
        start: impl FnOnce(CopyOptions, Arrival) + 'static,
    ) {
        Self::show_path_dialog(
            parent_window,
            Purpose::Transfer(transfer),
            sources,
            target_dir,
            target_panel,
            Start::Transfer(Box::new(start)),
        );
    }

    /// The dialog of a link of `kind` to each of `sources`, opened on `target_dir` in
    /// `target_panel`; `start` is handed whether a symbolic link's path is relative, and
    /// where the links go, once the dialog has closed.
    pub(crate) fn show_link_dialog(
        parent_window: &ApplicationWindow,
        kind: LinkKind,
        sources: &[Named],
        target_dir: &Path,
        target_panel: &FilePanel,
        start: impl FnOnce(bool, Arrival) + 'static,
    ) {
        Self::show_path_dialog(
            parent_window,
            Purpose::Link(kind),
            sources,
            target_dir,
            target_panel,
            Start::Link(Box::new(start)),
        );
    }

    fn show_path_dialog(
        parent_window: &ApplicationWindow,
        purpose: Purpose,
        sources: &[Named],
        target_dir: &Path,
        target_panel: &FilePanel,
        start: Start,
    ) {
        // The whole prompt per case. Assembling it from "copy" + a noun + "to" left
        // the noun in a shape the translator could not choose.
        let count = sources.len();
        let name = sources.first().map(|source| source.name.as_str()).unwrap_or_default();
        // As the row had it, and not asked of the disk, here on the main thread: a server that
        // had stopped answering kept the dialog from coming up, and the window from anything.
        let folder = sources.first().and_then(|source| source.folder);
        let one_folder = folder == Some(true);
        let prompt = match (purpose, count) {
            (Purpose::Transfer(Transfer::Copy), 1) if one_folder => {
                tr!("Copy the folder \"{}\" to:", name)
            }
            (Purpose::Transfer(Transfer::Copy), 1) if folder.is_none() => {
                // A file or a folder: another program's drop does not say which.
                tr!("Copy \"{}\" to:", name)
            }
            (Purpose::Transfer(Transfer::Copy), 1) => tr!("Copy the file \"{}\" to:", name),
            (Purpose::Transfer(Transfer::Copy), _) => {
                tr!("Copy {n} item to:" | "Copy {n} items to:" % count)
            }
            (Purpose::Transfer(Transfer::Move), 1) if one_folder => {
                tr!("Move the folder \"{}\" to:", name)
            }
            (Purpose::Transfer(Transfer::Move), 1) if folder.is_none() => {
                // A file or a folder: another program's drop does not say which.
                tr!("Move \"{}\" to:", name)
            }
            (Purpose::Transfer(Transfer::Move), 1) => tr!("Move the file \"{}\" to:", name),
            (Purpose::Transfer(Transfer::Move), _) => {
                tr!("Move {n} item to:" | "Move {n} items to:" % count)
            }
            (Purpose::Link(LinkKind::Symbolic), 1) if one_folder => {
                tr!("Where to make a symbolic link to the folder \"{}\":", name)
            }
            (Purpose::Link(LinkKind::Symbolic), 1) => {
                tr!("Where to make a symbolic link to the file \"{}\":", name)
            }
            (Purpose::Link(LinkKind::Symbolic), _) => {
                tr!("Where to make symbolic links to {n} item:"
                    | "Where to make symbolic links to {n} items:" % count)
            }
            (Purpose::Link(LinkKind::Hard), 1) => {
                // Never of a folder: the menu does not offer it.
                tr!("Where to make a hard link to the file \"{}\":", name)
            }
            (Purpose::Link(LinkKind::Hard), _) => {
                tr!("Where to make hard links to {n} file:"
                    | "Where to make hard links to {n} files:" % count)
            }
        };
        let title = match purpose {
            Purpose::Transfer(Transfer::Copy) => tr!("Copy files"),
            Purpose::Transfer(Transfer::Move) => tr!("Move files"),
            Purpose::Link(LinkKind::Symbolic) => tr!("Make a symbolic link"),
            Purpose::Link(LinkKind::Hard) => tr!("Make a hard link"),
        };

        // In a context of its own: the shortcuts window's "Move" is a noun in Russian.
        let go_label = match purpose {
            Purpose::Transfer(Transfer::Copy) => tr!("Copy"),
            Purpose::Transfer(Transfer::Move) => tr!("button" => "Move"),
            Purpose::Link(_) => tr!("Create"),
        };

        let entry = gtk::Entry::new();
        entry.set_text(&crate::utils::format_path_for_display(target_dir));
        entry.set_activates_default(true);
        // What a screen reader calls the field: the question above is no label of it.
        entry.update_property(&[gtk::accessible::Property::Label(&prompt)]);

        let verdict = gtk::Label::new(None);
        verdict.set_halign(gtk::Align::Start);
        verdict.set_xalign(0.0);
        verdict.set_wrap(true);
        verdict.add_css_class("caption");
        verdict.set_visible(false);

        let path_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        path_box.append(&entry);
        path_box.append(&verdict);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.append(&path_box);

        // The file list (when there is more than one)
        if count > 1 {
            let rows = sources
                .iter()
                .map(|source| ui::ListRow {
                    icon: match source.folder {
                        Some(true) => "folder-symbolic",
                        Some(false) | None => "text-x-generic-symbolic",
                    },
                    text: source.name.clone(),
                    detail: None,
                })
                .collect();
            content.append(&ui::short_list(rows));
        }

        let (switches, relative) = match purpose {
            Purpose::Transfer(transfer) => {
                (Some(transfer_options(parent_window, transfer, &content)), None)
            }
            Purpose::Link(LinkKind::Symbolic) => {
                (None, Some(relative_option(parent_window, &content)))
            }
            Purpose::Link(LinkKind::Hard) => (None, None),
        };

        let form = ui::form(&title, &prompt, &content);
        form.add_responses(&[(CANCEL, &tr!("Cancel")), (GO, &go_label)]);
        form.set_response_appearance(GO, adw::ResponseAppearance::Suggested);
        form.set_default_response(Some(GO));
        form.set_close_response(CANCEL);

        let dialog = Rc::new(Dialog {
            purpose,
            dialog: form.downgrade(),
            sources: sources.to_vec(),
            panel: target_panel.clone(),
            entry: entry.clone(),
            opened_on: target_dir.to_path_buf(),
            verdict,
            switches,
            relative,
            generation: Cell::new(0),
            asks: Latest::default(),
            closed: gio::Cancellable::new(),
            going: Cell::new(false),
            start: RefCell::new(Some(start)),
        });

        // Weak: the dialog holds the field, and is held by the form's answer alone.
        entry.connect_changed(glib::clone!(
            #[weak]
            dialog,
            move |_| dialog.edited()
        ));
        if let Some(relative) = &dialog.relative {
            // The line under the path says what the link will hold: said again at once.
            relative.connect_active_notify(glib::clone!(
                #[weak]
                dialog,
                move |_| dialog.judge_again()
            ));
        }

        // Judged at once, without the pause: the path the dialog opens with may already be
        // refused — the folder the files are in, when both panels show it.
        dialog.judge_now(dialog.generation.get());

        form.connect_response(None, move |_, response| match response {
            GO => dialog.go(),
            _ => {
                dialog.asks.no_more();
                dialog.closed.cancel();
            }
        });
        form.set_focus(Some(&entry));
        form.present(Some(parent_window));
        entry.set_position(-1);
    }
}

/// A copy's or a move's options, folded under the path: opened with what a transfer that
/// asks nothing takes.
fn transfer_options(
    parent_window: &ApplicationWindow,
    transfer: Transfer,
    content: &gtk::Box,
) -> TransferSwitches {
    let moving = transfer == Transfer::Move;
    let defaults = parent_window
        .downcast_ref::<AppWindow>()
        .map(|window| window.transfer_options(transfer))
        .unwrap_or_default();
    let switch =
        |title: String, active: bool| adw::SwitchRow::builder().title(title).active(active).build();

    // In the background, or with the progress window: the setting's choice, changed
    // here for this transfer alone.
    let in_background =
        if moving { tr!("Move in the background") } else { tr!("Copy in the background") };
    let background = switch(in_background, defaults.background);
    let checksum = switch(tr!("Verify checksums after copying (MD5)"), defaults.verify_checksums);
    let direct = switch(
        tr!("Write directly to the disk, bypassing the cache"),
        defaults.write_mode == WriteMode::Direct,
    );
    let links = adw::ComboRow::builder()
        .title(tr!("Symbolic links"))
        // Too long an answer to stand beside the title. Before the list, or it is not written
        // until the choice changes (libadwaita 1.5 and 1.9 alike).
        .use_subtitle(true)
        .model(&gtk::StringList::new(&[
            &tr!("symbolic links, in a copy's options" => "Copy as links"),
            &tr!("symbolic links, in a copy's options" => "Do not copy"),
            &tr!("symbolic links, in a copy's options" =>
                "Copy the files they lead to, skip links to folders"),
        ]))
        .build();
    let chosen = LINKS.iter().position(|mode| *mode == defaults.symlink_mode);
    links.set_selected(chosen.unwrap_or_default() as u32);

    let rows = adw::PreferencesGroup::new();
    rows.set_margin_top(6);
    rows.add(&background);
    if !moving {
        rows.add(&checksum);
    }
    rows.add(&direct);
    if !moving {
        rows.add(&links);
    }

    // Folded away, every time: most transfers take the defaults.
    let heading = if moving { tr!("Move options") } else { tr!("Copy options") };
    let options = gtk::Expander::new(Some(&heading));
    options.set_child(Some(&rows));
    // Folded, they are in no window, and Tab asked them to take the keyboard all the same: GTK
    // 4.14 complained of it each time.
    options.bind_property("expanded", &rows, "can-focus").sync_create().build();
    content.append(&options);

    TransferSwitches { checksum, direct, background, links }
}

/// A symbolic link's one option, in plain sight: the path in it relative. As it was left
/// last time, and kept as soon as it is flipped.
fn relative_option(parent_window: &ApplicationWindow, content: &gtk::Box) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder().title(tr!("Relative path")).build();
    let rows = adw::PreferencesGroup::new();
    rows.add(&row);
    content.append(&rows);

    let settings = parent_window
        .downcast_ref::<AppWindow>()
        .and_then(|window| window.imp().settings.get().cloned());
    if let Some(settings) = settings {
        settings.bind(LINK_RELATIVE_KEY, &row, "active").build();
    }
    row
}

impl Dialog {
    /// Whether a symbolic link's path is to be relative, as the switch stands.
    fn relative(&self) -> bool {
        self.relative.as_ref().is_some_and(adw::SwitchRow::is_active)
    }

    /// Whether the dialog's button can be pressed.
    fn may_go(&self, may: bool) {
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_response_enabled(GO, may);
        }
    }

    /// The text, as the panel reads it; and whether it ends in a slash, which makes it a
    /// folder whatever is there — the reading drops the slash.
    fn target(&self) -> (Option<Target>, bool) {
        let text = self.entry.text();
        let folder_meant = text.trim_end().ends_with('/');
        (self.panel.interpret_in_field_of(&self.opened_on, &text), folder_meant)
    }

    /// The text changed: judged again once the typing rests.
    fn edited(self: &Rc<Self>) {
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        let dialog = Rc::downgrade(self);
        glib::timeout_add_local_once(SETTLE, move || {
            if let Some(dialog) = dialog.upgrade()
                && dialog.generation.get() == generation
            {
                dialog.judge_now(generation);
            }
        });
    }

    /// Something other than the text changed what the line says: judged again at once.
    fn judge_again(self: &Rc<Self>) {
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.judge_now(generation);
    }

    /// Asks the disk about the path, off the main thread, and shows the answer if the text
    /// is still what was asked about.
    fn judge_now(self: &Rc<Self>, generation: u64) {
        let (target, folder_meant) = self.target();
        let path = match target {
            None => {
                self.show(&Verdict::Here {
                    judged: Err(Refusal::Empty),
                    nothing_written: None,
                    link_text: None,
                    always_relative: false,
                });
                return;
            }
            Some(Target::Remote { .. }) => {
                self.show(&Verdict::Server);
                return;
            }
            Some(Target::Local(path)) => path,
        };
        let sources = self.sources.clone();
        let purpose = self.purpose;
        let relative = self.relative();
        let cancellable = self.asks.ask();
        let dialog = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let verdict = gio::spawn_blocking(move || {
                judge(&path, folder_meant, &sources, purpose, relative, &cancellable)
            })
            .await;
            if let (Some(dialog), Ok(verdict)) = (dialog.upgrade(), verdict)
                && dialog.generation.get() == generation
                && !dialog.going.get()
            {
                dialog.show(&verdict);
            }
        });
    }

    /// Puts a verdict on screen: the line under the path, the answer's button, and the
    /// switch for writing past the cache — or a symbolic link's for its path.
    fn show(&self, verdict: &Verdict) {
        let (mut line, refused) = match verdict {
            Verdict::Server => {
                (Some(tr!("The server is connected first, when the button is pressed")), false)
            }
            Verdict::Here { judged: Ok(destination), .. } => (destination.summary(), false),
            Verdict::Here { judged: Err(refusal), .. } => (Some(refusal.message()), true),
        };
        if let Verdict::Here { judged: Ok(_), link_text: Some(text), .. } = verdict {
            let held = tr!("Path in the link: {}", text.to_string_lossy());
            line = Some(match line {
                Some(first) => format!("{first}\n{held}"),
                None => held,
            });
        }
        self.say(line.as_deref(), refused);
        self.may_go(!refused);

        if let Some(relative) = &self.relative {
            let always = matches!(verdict, Verdict::Here { always_relative: true, .. });
            relative.set_sensitive(!always);
            relative.set_subtitle(&if always {
                tr!("On a server the path in a link is always relative")
            } else {
                tr!(
                    "A relative link keeps working when the folder holding both the link and the file is moved or copied as a whole"
                )
            });
        }
        let Some(switches) = &self.switches else { return };

        // Greyed out, not hidden: the option is still there next time, and the line under it
        // says why it does nothing here.
        let nothing_written = match verdict {
            Verdict::Here { nothing_written, .. } => nothing_written.clone(),
            Verdict::Server => None,
        };
        switches.direct.set_sensitive(nothing_written.is_none());
        switches.direct.set_subtitle(&nothing_written.unwrap_or_else(|| {
            tr!("Slower on a fast disk, but the speed shown is the real one, and by the end everything is written to the disk")
        }));
    }

    /// The line under the path: what will happen, or in red why it will not.
    fn say(&self, line: Option<&str>, refused: bool) {
        self.verdict.set_text(line.unwrap_or_default());
        self.verdict.set_visible(line.is_some());
        if refused {
            self.verdict.add_css_class("error");
            self.verdict.remove_css_class("dim-label");
        } else {
            self.verdict.remove_css_class("error");
            self.verdict.add_css_class("dim-label");
        }
    }

    /// The button: mounts an address, judges the path afresh — the disk may have changed
    /// since the line was written — makes what has to be made, and starts.
    fn go(self: &Rc<Self>) {
        if self.going.replace(true) {
            return;
        }
        self.may_go(false);
        let (target, folder_meant) = self.target();
        match target {
            None => self.stopped(Stopped::Refused(Refusal::Empty)),
            Some(Target::Local(path)) => self.go_to(path, folder_meant),
            Some(Target::Remote { uri, .. }) => {
                let window = self.dialog.upgrade().and_then(|dialog| dialog.root());
                let window = window.and_downcast::<gtk::Window>();
                let dialog = Rc::downgrade(self);
                crate::remote::open(
                    &uri,
                    window.as_ref(),
                    crate::remote::Landing::Exactly,
                    move |result| {
                        let Some(dialog) = dialog.upgrade() else { return };
                        match result {
                            Ok(path) => dialog.go_to(path, folder_meant),
                            Err(error) => {
                                dialog.stopped(Stopped::Failed(error.message().unwrap_or_default()))
                            }
                        }
                    },
                );
            }
        }
    }

    fn go_to(self: &Rc<Self>, path: PathBuf, folder_meant: bool) {
        let sources = self.sources.clone();
        let purpose = self.purpose;
        let cancellable = self.closed.clone();
        let dialog = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let asked = cancellable.clone();
            let prepared = gio::spawn_blocking(move || -> Result<Arrival, Stopped> {
                let destination = decide(purpose, &path, folder_meant, &sources, &asked)
                    .map_err(Stopped::Refused)?;
                if let Some(folder) = destination.to_make() {
                    crate::gfile::make_dir_all(folder, &asked).map_err(|error| {
                        Stopped::Failed(tr!("Could not make the folder: {}", error))
                    })?;
                }
                Ok(destination.arrival())
            })
            .await;
            let Some(dialog) = dialog.upgrade() else { return };
            // Closed meanwhile: what the disk did not say in time is no answer to go by.
            if cancellable.is_cancelled() {
                return;
            }
            match prepared {
                Ok(Ok(arrival)) => dialog.start(arrival),
                Ok(Err(why)) => dialog.stopped(why),
                Err(_) => {
                    tracing::error!("Checking the destination panicked");
                    dialog.stopped(Stopped::Failed(tr!("The destination could not be checked")));
                }
            }
        });
    }

    /// The button could not go ahead: says why, and lets the path be edited again — and the
    /// button be pressed again, unless it is the path that is refused.
    fn stopped(&self, why: Stopped) {
        self.going.set(false);
        self.may_go(why.may_be_tried_again());
        let message = match why {
            Stopped::Refused(refusal) => refusal.message(),
            Stopped::Failed(message) => message,
        };
        // Nothing to say when the user closed the password prompt.
        if !message.is_empty() {
            self.say(Some(&message), true);
        }
    }

    /// A copy's or a move's options, as the switches stand.
    fn options(&self) -> CopyOptions {
        let (Some(switches), Purpose::Transfer(transfer)) = (&self.switches, self.purpose) else {
            return CopyOptions::default();
        };
        let moving = transfer == Transfer::Move;
        let symlink_mode =
            LINKS.get(switches.links.selected() as usize).copied().unwrap_or(SymlinkMode::Preserve);
        CopyOptions {
            verify_checksums: switches.checksum.is_active() && !moving,
            symlink_mode: if moving { SymlinkMode::Preserve } else { symlink_mode },
            write_mode: if switches.direct.is_active() && switches.direct.is_sensitive() {
                WriteMode::Direct
            } else {
                WriteMode::Cached
            },
            background: switches.background.is_active(),
            // Asked once the conflicts are settled, when anything is merged into.
        }
    }

    /// Closes the dialog and hands on what was chosen.
    fn start(&self, arrival: Arrival) {
        let options = self.options();
        let relative = self.relative();
        // Closed before the transfer starts, not after: it may open the progress window
        // and, for a small file, close it again at once. A modal window shown under
        // another one that is still up, and closed before it was ever mapped, leaves
        // Mutter dimming the main window for good (see `replace_dialog.rs`).
        if let Some(dialog) = self.dialog.upgrade() {
            ui::close_form(&dialog);
        }
        match self.start.take() {
            Some(Start::Transfer(start)) => start(options, arrival),
            Some(Start::Link(start)) => start(relative, arrival),
            None => {}
        }
    }
}

/// Why the button did not go ahead.
#[derive(Debug)]
enum Stopped {
    /// The path will not do, and pressing again changes nothing: another has to be typed.
    Refused(Refusal),
    /// The path may well do: the server did not answer, the folder could not be made. Only the
    /// text could be edited after it, and the button stayed grey with the network back.
    Failed(String),
}

impl Stopped {
    fn may_be_tried_again(&self) -> bool {
        matches!(self, Stopped::Failed(_))
    }
}

/// What the path means for what the dialog is for, asked of the disk: off the main thread.
fn decide(
    purpose: Purpose,
    path: &Path,
    folder_meant: bool,
    sources: &[Named],
    cancellable: &gio::Cancellable,
) -> Result<Destination, Refusal> {
    match purpose {
        Purpose::Transfer(transfer) => {
            destination::judge(path, folder_meant, sources, transfer == Transfer::Move, cancellable)
        }
        Purpose::Link(kind) => links::judge(kind, path, folder_meant, sources, cancellable),
    }
}

/// The verdict on a path on this machine, asked of the disk: off the main thread.
fn judge(
    path: &Path,
    folder_meant: bool,
    sources: &[Named],
    purpose: Purpose,
    relative: bool,
    cancellable: &gio::Cancellable,
) -> Verdict {
    let judged = decide(purpose, path, folder_meant, sources, cancellable);
    let folder = match &judged {
        Ok(destination) => destination.arrival().folder,
        Err(_) => path.to_path_buf(),
    };
    match purpose {
        Purpose::Transfer(transfer) => Verdict::Here {
            nothing_written: nothing_written(
                &folder,
                sources,
                transfer == Transfer::Move,
                cancellable,
            ),
            judged,
            link_text: None,
            always_relative: false,
        },
        Purpose::Link(kind) => Verdict::Here {
            link_text: match (kind, sources, &judged) {
                (LinkKind::Symbolic, [source], Ok(_)) => {
                    let folders = links::Folders::default();
                    // What could not be found out, making the link says.
                    links::link_text(&folder, &source.path, relative, &folders, cancellable).ok()
                }
                _ => None,
            },
            always_relative: matches!(links::Place::of(&folder), links::Place::Mount(_)),
            nothing_written: None,
            judged,
        },
    }
}

/// Why writing past the cache would do nothing in `folder`, if it would not.
///
/// A folder still to be made is asked about through the nearest one above it that is
/// there: it will be on that one's disk.
fn nothing_written(
    folder: &Path,
    sources: &[Named],
    moving: bool,
    cancellable: &gio::Cancellable,
) -> Option<String> {
    let there =
        folder.ancestors().find(|place| crate::gfile::exists(place, cancellable)).unwrap_or(folder);
    if crate::remote::writes_bypass_the_cache_anyway(there) {
        Some(tr!("Not needed here: this location is written to directly, without the cache"))
    } else if moving && all_on_the_disk_of(there, sources, cancellable) {
        // Within one disk a move renames, and writes nothing. Merging a folder into
        // one already there copies even so, and then through the cache.
        Some(tr!("Not needed here: on one disk the files are only renamed"))
    } else {
        None
    }
}

/// Whether every one of `sources` is on the disk `there` is on. One of each folder answers for
/// the rest in it: what is on another disk there is mounted there, and does not move at all.
fn all_on_the_disk_of(there: &Path, sources: &[Named], cancellable: &gio::Cancellable) -> bool {
    let mut folders = std::collections::HashSet::new();
    sources
        .iter()
        .filter(|source| folders.insert(source.path.parent()))
        .all(|source| crate::gfile::same_filesystem(&source.path, there, cancellable))
}
