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
use gtk::{ApplicationWindow, Switch, gio, glib};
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

/// A copy's or a move's switches.
struct TransferSwitches {
    checksum: Switch,
    direct: Switch,
    direct_label: gtk::Label,
    /// No progress window: for this transfer only, from the setting's choice.
    background: Switch,
    links_skip: gtk::CheckButton,
    links_follow: gtk::CheckButton,
}

/// A symbolic link's switch: the path in it relative.
struct RelativeSwitch {
    switch: Switch,
    label: gtk::Label,
}

/// The dialog's state, shared by its handlers.
struct Dialog {
    purpose: Purpose,
    window: glib::WeakRef<gtk::Window>,
    sources: Vec<Named>,
    /// The panel the files go to by default: it reads what is typed.
    panel: FilePanel,
    entry: gtk::Entry,
    /// What the path will do, or why it will not.
    verdict: gtk::Label,
    go: gtk::Button,
    /// A copy's or a move's; `None` for a link.
    switches: Option<TransferSwitches>,
    /// A symbolic link's; `None` for anything else.
    relative: Option<RelativeSwitch>,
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

        let window = ui::dialog_window(parent_window, &title, 500, -1);
        let main_box = ui::content_box();

        // The path, labelled by the prompt: a screen reader reads the field so.
        let info_label = gtk::Label::new(Some(&prompt));
        info_label.set_halign(gtk::Align::Start);
        main_box.append(&info_label);

        let entry = gtk::Entry::new();
        entry.set_text(&crate::utils::format_path_for_display(target_dir));
        entry.set_activates_default(true);
        entry.update_relation(&[gtk::accessible::Relation::LabelledBy(&[info_label.upcast_ref()])]);
        main_box.append(&entry);

        let verdict = gtk::Label::new(None);
        verdict.set_halign(gtk::Align::Start);
        verdict.set_xalign(0.0);
        verdict.set_wrap(true);
        verdict.add_css_class("caption");
        verdict.set_visible(false);
        main_box.append(&verdict);

        // The file list (when there is more than one)
        if count > 1 {
            let heading = gtk::Label::new(Some(&match purpose {
                Purpose::Transfer(Transfer::Copy) => tr!("Files to copy"),
                Purpose::Transfer(Transfer::Move) => tr!("Files to move"),
                Purpose::Link(_) => tr!("What the links will lead to"),
            }));
            heading.set_halign(gtk::Align::Start);
            main_box.append(&heading);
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
            main_box.append(&ui::short_list(rows));
        }

        let (switches, relative) = match purpose {
            Purpose::Transfer(transfer) => {
                (Some(transfer_options(parent_window, transfer, &main_box)), None)
            }
            Purpose::Link(LinkKind::Symbolic) => {
                (None, Some(relative_option(parent_window, &main_box)))
            }
            Purpose::Link(LinkKind::Hard) => (None, None),
        };

        // Buttons
        let button_box = ui::button_row();
        let cancel_button = gtk::Button::with_label(&tr!("Cancel"));
        // In a context of its own: the shortcuts window's "Move" is a noun in Russian.
        let go_label = match purpose {
            Purpose::Transfer(Transfer::Copy) => tr!("Copy"),
            Purpose::Transfer(Transfer::Move) => tr!("button" => "Move"),
            Purpose::Link(_) => tr!("Create"),
        };
        let go = gtk::Button::with_label(&go_label);
        go.add_css_class("suggested-action");
        button_box.append(&cancel_button);
        button_box.append(&go);
        main_box.append(&button_box);

        window.set_child(Some(&main_box));
        window.set_default_widget(Some(&go));

        let dialog = Rc::new(Dialog {
            purpose,
            window: window.downgrade(),
            sources: sources.to_vec(),
            panel: target_panel.clone(),
            entry: entry.clone(),
            verdict,
            go: go.clone(),
            switches,
            relative,
            generation: Cell::new(0),
            asks: Latest::default(),
            closed: gio::Cancellable::new(),
            going: Cell::new(false),
            start: RefCell::new(Some(start)),
        });

        entry.connect_changed(glib::clone!(
            #[strong]
            dialog,
            move |_| dialog.edited()
        ));
        if let Some(relative) = &dialog.relative {
            // The line under the path says what the link will hold: said again at once.
            relative.switch.connect_active_notify(glib::clone!(
                #[weak]
                dialog,
                move |_| dialog.judge_again()
            ));
        }
        go.connect_clicked(glib::clone!(
            #[strong]
            dialog,
            move |_| dialog.go()
        ));
        cancel_button.connect_clicked(glib::clone!(
            #[weak]
            window,
            move |_| window.close()
        ));

        window.connect_close_request(glib::clone!(
            #[weak]
            dialog,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                dialog.asks.no_more();
                dialog.closed.cancel();
                glib::Propagation::Proceed
            }
        ));

        // Judged at once, without the pause: the path the dialog opens with may already be
        // refused — the folder the files are in, when both panels show it.
        dialog.judge_now(dialog.generation.get());

        window.present();
        entry.grab_focus();
        entry.set_position(-1);
    }
}

/// A copy's or a move's options, folded under the path: opened with what a transfer that
/// asks nothing takes.
fn transfer_options(
    parent_window: &ApplicationWindow,
    transfer: Transfer,
    main_box: &gtk::Box,
) -> TransferSwitches {
    let moving = transfer == Transfer::Move;
    let defaults = parent_window
        .downcast_ref::<AppWindow>()
        .map(|window| window.transfer_options(transfer))
        .unwrap_or_default();

    // In the background, or with the progress window: the setting's choice, changed
    // here for this transfer alone.
    let background_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let background_label = gtk::Label::new(Some(&if moving {
        tr!("Move in the background")
    } else {
        tr!("Copy in the background")
    }));
    background_label.set_halign(gtk::Align::Start);
    background_label.set_hexpand(true);
    let background = Switch::new();
    background.set_active(defaults.background);
    background.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
        background_label.upcast_ref()
    ])]);
    background_box.append(&background_label);
    background_box.append(&background);

    let checksum_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let checksum_label = gtk::Label::new(Some(&tr!("Verify checksums after copying (MD5):")));
    checksum_label.set_halign(gtk::Align::Start);
    checksum_label.set_hexpand(true);
    let checksum = Switch::new();
    checksum.set_active(defaults.verify_checksums);
    checksum.set_tooltip_text(Some(&tr!("Turn on file integrity checking with MD5")));
    checksum_box.append(&checksum_label);
    checksum_box.append(&checksum);

    // Writing past the page cache
    let direct_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let direct_label =
        gtk::Label::new(Some(&tr!("Write directly to the disk, bypassing the cache")));
    direct_label.set_halign(gtk::Align::Start);
    direct_label.set_hexpand(true);
    let direct = Switch::new();
    direct.set_active(defaults.write_mode == WriteMode::Direct);
    direct_box.append(&direct_label);
    direct_box.append(&direct);

    let options_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    options_box.append(&background_box);
    if !moving {
        options_box.append(&checksum_box);
    }
    options_box.append(&direct_box);

    // How symbolic links are treated
    let links_preserve = gtk::CheckButton::with_label(&tr!("Copy as links"));
    let links_skip = gtk::CheckButton::with_label(&tr!("Skip"));
    let links_follow = gtk::CheckButton::with_label(&tr!("Follow (files), skip (directories)"));
    links_skip.set_group(Some(&links_preserve));
    links_follow.set_group(Some(&links_preserve));
    match defaults.symlink_mode {
        SymlinkMode::Preserve => links_preserve.set_active(true),
        SymlinkMode::Skip => links_skip.set_active(true),
        SymlinkMode::FollowFiles => links_follow.set_active(true),
    }
    if !moving {
        let links_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        links_box.append(&links_preserve);
        links_box.append(&links_skip);
        links_box.append(&links_follow);
        options_box.append(&ui::framed(&tr!("Symbolic links"), &links_box));
    }

    // Folded away, every time: most transfers take the defaults.
    let options_heading = if moving { tr!("Move options") } else { tr!("Copy options") };
    let options = gtk::Expander::new(Some(&options_heading));
    options_box.set_margin_top(8);
    options.set_child(Some(&options_box));
    main_box.append(&options);

    TransferSwitches { checksum, direct, direct_label, background, links_skip, links_follow }
}

/// A symbolic link's one option, in plain sight: the path in it relative. As it was left
/// last time, and kept as soon as it is flipped.
fn relative_option(parent_window: &ApplicationWindow, main_box: &gtk::Box) -> RelativeSwitch {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.set_margin_top(4);
    let label = gtk::Label::new(Some(&tr!("Relative path")));
    label.set_halign(gtk::Align::Start);
    label.set_hexpand(true);
    let switch = Switch::new();
    switch.set_valign(gtk::Align::Center);
    switch.update_relation(&[gtk::accessible::Relation::LabelledBy(&[label.upcast_ref()])]);
    row.append(&label);
    row.append(&switch);
    main_box.append(&row);

    let settings = parent_window
        .downcast_ref::<AppWindow>()
        .and_then(|window| window.imp().settings.get().cloned());
    if let Some(settings) = settings {
        settings.bind(LINK_RELATIVE_KEY, &switch, "active").build();
    }
    RelativeSwitch { switch, label }
}

impl Dialog {
    /// Whether a symbolic link's path is to be relative, as the switch stands.
    fn relative(&self) -> bool {
        self.relative.as_ref().is_some_and(|relative| relative.switch.is_active())
    }

    /// The text, as the panel reads it; and whether it ends in a slash, which makes it a
    /// folder whatever is there — the reading drops the slash.
    fn target(&self) -> (Option<Target>, bool) {
        let text = self.entry.text();
        let folder_meant = text.trim_end().ends_with('/');
        (self.panel.interpret_typed(&text), folder_meant)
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
        self.go.set_sensitive(!refused);

        if let Some(relative) = &self.relative {
            let always = matches!(verdict, Verdict::Here { always_relative: true, .. });
            let tooltip = if always {
                tr!("On a server the path in a link is always relative")
            } else {
                tr!(
                    "A relative link keeps working when the folder holding both the link and the file is moved or copied as a whole"
                )
            };
            for widget in [relative.switch.upcast_ref::<gtk::Widget>(), relative.label.upcast_ref()]
            {
                widget.set_sensitive(!always);
                widget.set_tooltip_text(Some(&tooltip));
            }
        }
        let Some(switches) = &self.switches else { return };

        // Greyed out, not hidden: the option is still there next time, and the tooltip
        // says why it does nothing here. The tooltip is also the switch's accessible name.
        // On the switch and the label themselves, not on the box that holds them: GTK
        // greys the children out on screen either way, but AT-SPI reports a widget's own
        // `sensitive` property, so a screen reader would call the switch usable.
        let nothing_written = match verdict {
            Verdict::Here { nothing_written, .. } => nothing_written.clone(),
            Verdict::Server => None,
        };
        let tooltip = nothing_written.clone().unwrap_or_else(|| {
            tr!("Slower on a fast disk, but the speed shown is the real one, and by the end everything is written to the disk")
        });
        for widget in
            [switches.direct.upcast_ref::<gtk::Widget>(), switches.direct_label.upcast_ref()]
        {
            widget.set_sensitive(nothing_written.is_none());
            widget.set_tooltip_text(Some(&tooltip));
        }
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
        self.go.set_sensitive(false);
        let (target, folder_meant) = self.target();
        match target {
            None => self.stopped(Stopped::Refused(Refusal::Empty)),
            Some(Target::Local(path)) => self.go_to(path, folder_meant),
            Some(Target::Remote { uri, .. }) => {
                let window = self.window.upgrade();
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
        self.go.set_sensitive(why.may_be_tried_again());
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
        let symlink_mode = if switches.links_skip.is_active() {
            SymlinkMode::Skip
        } else if switches.links_follow.is_active() {
            SymlinkMode::FollowFiles
        } else {
            SymlinkMode::Preserve
        };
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
        if let Some(window) = self.window.upgrade() {
            window.close();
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
