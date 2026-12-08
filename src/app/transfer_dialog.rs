// SPDX-License-Identifier: GPL-3.0-or-later

//! The F5 and F6 dialogs: where to, what, and how.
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

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib, ApplicationWindow, Switch};
use tr::tr;

use crate::copy_manager::WriteMode;
use crate::copy_plan::SymlinkMode;
use crate::destination::{self, Arrival, Destination, Refusal};
use crate::file_panel::FilePanel;
use crate::location::Target;
use crate::ui;

use super::copy_ops::CopyOptions;
use super::AppWindow;

/// What the dialog is for: F5's copy or F6's move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transfer {
    Copy,
    Move,
}

/// How long the typing has to rest before the path is asked about.
const SETTLE: Duration = Duration::from_millis(150);

/// What the dialog makes of the path typed.
enum Verdict {
    /// A path on this machine, judged; and why writing past the cache would do nothing
    /// there, if it would not.
    Here { judged: Result<Destination, Refusal>, nothing_written: Option<String> },
    /// An address not mounted yet, judged once it is.
    Server,
}

/// The dialog's state, shared by its handlers.
struct Dialog {
    transfer: Transfer,
    window: glib::WeakRef<gtk::Window>,
    sources: Vec<PathBuf>,
    /// The panel the files go to by default: it reads what is typed.
    panel: FilePanel,
    entry: gtk::Entry,
    /// What the path will do, or why it will not.
    verdict: gtk::Label,
    go: gtk::Button,
    checksum: Switch,
    direct: Switch,
    direct_label: gtk::Label,
    /// No progress window: for this transfer only, from the setting's choice.
    background: Switch,
    links_skip: gtk::CheckButton,
    links_follow: gtk::CheckButton,
    /// Bumped with every edit: a verdict on older text is dropped when it arrives.
    generation: Cell<u64>,
    /// Pressed, and busy mounting, judging or making folders.
    going: Cell<bool>,
    start: RefCell<Option<Box<dyn FnOnce(CopyOptions, Arrival)>>>,
}

impl AppWindow {
    /// The F5 or the F6 dialog, opened on `target_dir` in `target_panel`; `start` is handed
    /// what was chosen once the dialog has closed. `source_names` are what the source
    /// panel shows for `source_paths`, in the same order — on Google Drive titles, where
    /// the paths end in ids.
    pub(crate) fn show_transfer_dialog(
        parent_window: &ApplicationWindow,
        transfer: Transfer,
        source_paths: &[PathBuf],
        source_names: &[String],
        target_dir: &Path,
        target_panel: &FilePanel,
        start: impl FnOnce(CopyOptions, Arrival) + 'static,
    ) {
        let moving = transfer == Transfer::Move;
        // The whole prompt per case. Assembling it from "copy" + a noun + "to" left
        // the noun in a shape the translator could not choose.
        let count = source_paths.len();
        let one_folder = count == 1 && crate::gfile::is_dir(&source_paths[0]);
        let prompt = match (transfer, count) {
            (Transfer::Copy, 1) if one_folder => tr!("Copy the folder \"{}\" to:", source_names[0]),
            (Transfer::Copy, 1) => tr!("Copy the file \"{}\" to:", source_names[0]),
            (Transfer::Copy, _) => tr!("Copy {n} item to:" | "Copy {n} items to:" % count),
            (Transfer::Move, 1) if one_folder => tr!("Move the folder \"{}\" to:", source_names[0]),
            (Transfer::Move, 1) => tr!("Move the file \"{}\" to:", source_names[0]),
            (Transfer::Move, _) => tr!("Move {n} item to:" | "Move {n} items to:" % count),
        };
        let title = if moving { tr!("Move files") } else { tr!("Copy files") };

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
            let scrolled = gtk::ScrolledWindow::new();
            scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
            scrolled.set_max_content_height(100);
            scrolled.set_propagate_natural_height(true);

            let files_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
            for file_name in source_names {
                let file_label = gtk::Label::new(Some(file_name));
                file_label.set_halign(gtk::Align::Start);
                file_label.add_css_class("monospace");
                files_box.append(&file_label);
            }

            scrolled.set_child(Some(&files_box));
            let heading = if moving { tr!("Files to move") } else { tr!("Files to copy") };
            main_box.append(&ui::framed(&heading, &scrolled));
        }

        // The dialog opens with what a transfer that asks nothing takes.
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
        background.update_relation(&[gtk::accessible::Relation::LabelledBy(&[background_label.upcast_ref()])]);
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
        let direct_label = gtk::Label::new(Some(&tr!("Write directly to the disk, bypassing the cache")));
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

        // Buttons
        let button_box = ui::button_row();
        let cancel_button = gtk::Button::with_label(&tr!("Cancel"));
        // In a context of its own: the shortcuts window's "Move" is a noun in Russian.
        let go_label = if moving { tr!("button" => "Move") } else { tr!("Copy") };
        let go = gtk::Button::with_label(&go_label);
        go.add_css_class("suggested-action");
        button_box.append(&cancel_button);
        button_box.append(&go);
        main_box.append(&button_box);

        window.set_child(Some(&main_box));
        window.set_default_widget(Some(&go));

        let dialog = Rc::new(Dialog {
            transfer,
            window: window.downgrade(),
            sources: source_paths.to_vec(),
            panel: target_panel.clone(),
            entry: entry.clone(),
            verdict,
            go: go.clone(),
            checksum,
            direct,
            direct_label,
            background,
            links_skip,
            links_follow,
            generation: Cell::new(0),
            going: Cell::new(false),
            start: RefCell::new(Some(Box::new(start))),
        });

        entry.connect_changed(glib::clone!(
            #[strong]
            dialog,
            move |_| dialog.edited()
        ));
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

        // Judged at once, without the pause: the path the dialog opens with may already be
        // refused — the folder the files are in, when both panels show it.
        dialog.judge_now(dialog.generation.get());

        window.present();
        entry.grab_focus();
        entry.set_position(-1);
    }
}

impl Dialog {
    fn moving(&self) -> bool {
        self.transfer == Transfer::Move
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
            if let Some(dialog) = dialog.upgrade() {
                if dialog.generation.get() == generation {
                    dialog.judge_now(generation);
                }
            }
        });
    }

    /// Asks the disk about the path, off the main thread, and shows the answer if the text
    /// is still what was asked about.
    fn judge_now(self: &Rc<Self>, generation: u64) {
        let (target, folder_meant) = self.target();
        let path = match target {
            None => {
                self.show(&Verdict::Here { judged: Err(Refusal::Empty), nothing_written: None });
                return;
            }
            Some(Target::Remote { .. }) => {
                self.show(&Verdict::Server);
                return;
            }
            Some(Target::Local(path)) => path,
        };
        let sources = self.sources.clone();
        let moving = self.moving();
        let dialog = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let verdict = gio::spawn_blocking(move || judge(&path, folder_meant, &sources, moving)).await;
            if let (Some(dialog), Ok(verdict)) = (dialog.upgrade(), verdict) {
                if dialog.generation.get() == generation && !dialog.going.get() {
                    dialog.show(&verdict);
                }
            }
        });
    }

    /// Puts a verdict on screen: the line under the path, the answer's button, and the
    /// switch for writing past the cache.
    fn show(&self, verdict: &Verdict) {
        let (line, refused) = match verdict {
            Verdict::Server => (Some(tr!("The server is connected first, when the button is pressed")), false),
            Verdict::Here { judged: Ok(destination), .. } => (destination.summary(), false),
            Verdict::Here { judged: Err(refusal), .. } => (Some(refusal.message()), true),
        };
        self.say(line.as_deref(), refused);
        self.go.set_sensitive(!refused);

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
            tr!("Slower on a fast disk, but the speed shown is the real one, and there is no long wait at the end of each file")
        });
        for widget in [self.direct.upcast_ref::<gtk::Widget>(), self.direct_label.upcast_ref()] {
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
            None => self.refused(&Refusal::Empty.message()),
            Some(Target::Local(path)) => self.go_to(path, folder_meant),
            Some(Target::Remote { uri, .. }) => {
                let window = self.window.upgrade();
                let dialog = Rc::downgrade(self);
                crate::remote::open(&uri, window.as_ref(), crate::remote::Landing::Exactly, move |result| {
                    let Some(dialog) = dialog.upgrade() else { return };
                    match result {
                        Ok(path) => dialog.go_to(path, folder_meant),
                        // Nothing to say when the user closed the password prompt.
                        Err(error) => dialog.refused(&error.message().unwrap_or_default()),
                    }
                });
            }
        }
    }

    fn go_to(self: &Rc<Self>, path: PathBuf, folder_meant: bool) {
        let sources = self.sources.clone();
        let moving = self.moving();
        let dialog = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let prepared = gio::spawn_blocking(move || -> Result<Arrival, String> {
                let destination = destination::judge(&path, folder_meant, &sources, moving)
                    .map_err(|refusal| refusal.message())?;
                if let Some(folder) = destination.to_make() {
                    crate::gfile::make_dir_all(folder, None)
                        .map_err(|error| tr!("Could not make the folder: {}", error))?;
                }
                Ok(destination.arrival())
            })
            .await;
            let Some(dialog) = dialog.upgrade() else { return };
            match prepared {
                Ok(Ok(arrival)) => dialog.start(arrival),
                Ok(Err(message)) => dialog.refused(&message),
                Err(_) => {
                    tracing::error!("Checking the destination panicked");
                    dialog.refused(&tr!("The destination could not be checked"));
                }
            }
        });
    }

    /// The button could not go ahead: says why, and lets the path be edited again. With
    /// nothing to say — a password prompt closed — the button can be pressed again too.
    fn refused(&self, message: &str) {
        self.going.set(false);
        if message.is_empty() {
            self.go.set_sensitive(true);
        } else {
            self.say(Some(message), true);
        }
    }

    /// Closes the dialog and hands on what was chosen.
    fn start(&self, arrival: Arrival) {
        let symlink_mode = if self.links_skip.is_active() {
            SymlinkMode::Skip
        } else if self.links_follow.is_active() {
            SymlinkMode::FollowFiles
        } else {
            SymlinkMode::Preserve
        };
        let options = CopyOptions {
            verify_checksums: self.checksum.is_active() && !self.moving(),
            symlink_mode: if self.moving() { SymlinkMode::Preserve } else { symlink_mode },
            write_mode: if self.direct.is_active() && self.direct.is_sensitive() {
                WriteMode::Direct
            } else {
                WriteMode::Cached
            },
            background: self.background.is_active(),
        };
        // Closed before the transfer starts, not after: it may open the progress window
        // and, for a small file, close it again at once. A modal window shown under
        // another one that is still up, and closed before it was ever mapped, leaves
        // Mutter dimming the main window for good (see `replace_dialog.rs`).
        if let Some(window) = self.window.upgrade() {
            window.close();
        }
        if let Some(start) = self.start.take() {
            start(options, arrival);
        }
    }
}

/// The verdict on a path on this machine, asked of the disk: off the main thread.
fn judge(path: &Path, folder_meant: bool, sources: &[PathBuf], moving: bool) -> Verdict {
    let judged = destination::judge(path, folder_meant, sources, moving);
    let folder = match &judged {
        Ok(destination) => destination.arrival().folder,
        Err(_) => path.to_path_buf(),
    };
    Verdict::Here { nothing_written: nothing_written(&folder, sources, moving), judged }
}

/// Why writing past the cache would do nothing in `folder`, if it would not.
///
/// A folder still to be made is asked about through the nearest one above it that is
/// there: it will be on that one's disk.
fn nothing_written(folder: &Path, sources: &[PathBuf], moving: bool) -> Option<String> {
    let there = folder.ancestors().find(|place| crate::gfile::exists(place)).unwrap_or(folder);
    if crate::remote::writes_bypass_the_cache_anyway(there) {
        Some(tr!("Not needed here: this location is written to directly, without the cache"))
    } else if moving && sources.iter().all(|source| crate::gfile::same_filesystem(source, there)) {
        // Within one disk a move renames, and writes nothing. Merging a folder into
        // one already there copies even so, and then through the cache.
        Some(tr!("Not needed here: on one disk the files are only renamed"))
    } else {
        None
    }
}
