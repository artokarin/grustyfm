// SPDX-License-Identifier: GPL-3.0-or-later

use crate::file_entry::FileEntry;
use crate::file_panel::FilePanel;
use crate::journal::{Journalled, Kind};
use adw::prelude::*;
use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{ApplicationWindow, gio, glib};
use libadwaita as adw;
use libadwaita::ToastOverlay;
use std::path::PathBuf;
use tr::tr;
use tracing::{debug, error, info};

use super::AppWindow;

/// A row picked for deletion, as the panel shows it.
#[derive(Debug, Clone)]
pub(crate) struct Doomed {
    pub path: PathBuf,
    /// What the panel calls it. Not its path's last component: on Google Drive that is an
    /// id, and the user would be asked about a file they cannot recognise.
    pub name: String,
    /// A folder, or a link to one: what the row knows, with no `stat` on the main thread.
    pub folder: bool,
}

impl Doomed {
    pub fn of(entry: &FileEntry) -> Self {
        Doomed { path: entry.path(), name: entry.name(), folder: entry.is_dir() }
    }

    /// What is known of a path with no row behind it — the copies an undo takes away. It is
    /// never asked about by name: their deletion asks nothing.
    pub fn at(path: PathBuf) -> Self {
        let name =
            path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        Doomed { path, name, folder: false }
    }
}

/// Whether the wastebasket refused a file because there is none where it is, rather than
/// for something about the file. GIO's own word for it (`g_file_trash`): a system mount
/// such as `/dev/shm`, a mount marked `x-gvfs-notrash`, a disk where no trash folder can be
/// made.
fn no_wastebasket_there(error: &glib::Error) -> bool {
    error.matches(gio::IOErrorEnum::NotSupported)
}

/// Why a deletion goes past the wastebasket — which is what its question says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// Asked for: Shift+F8, Shift+Delete.
    Asked,
    /// On a server or in an administrator's place, which have none.
    NoWastebasket,
    /// Out of the wastebasket itself.
    FromWastebasket,
    /// The wastebasket emptied: everything in it.
    Emptying,
}

/// Whether a permanent deletion waits for a name or a number to be typed.
pub(crate) const CONFIRM_PERMANENT_KEY: &str = "confirm-permanent-deletion";

/// What is typed to let a permanent deletion go ahead, with [`CONFIRM_PERMANENT_KEY`] on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Typed {
    /// One file or folder: its name, as the panel shows it.
    Name(String),
    /// Several: how many. It changes from one deletion to the next, so no habit can type
    /// it without looking — and it is what tells marks scrolled out of sight from the one
    /// row the user had in mind.
    Count(usize),
}

impl Typed {
    pub fn asked_of(doomed: &[Doomed]) -> Typed {
        match doomed {
            [one] => Typed::Name(one.name.clone()),
            _ => Typed::Count(doomed.len()),
        }
    }

    /// Whether `input` lets the deletion go ahead. A name to the letter, case and the
    /// spaces at its ends included — a name may have those; a number with the spaces
    /// round it ignored.
    pub fn accepts(&self, input: &str) -> bool {
        match self {
            Typed::Name(name) => input == name,
            Typed::Count(count) => input.trim().parse::<usize>().is_ok_and(|typed| typed == *count),
        }
    }
}

/// The answers of the question before deleting permanently.
const CANCEL: &str = "cancel";
const DELETE: &str = "delete";

impl AppWindow {
    /// Deletes `doomed` after asking: into the wastebasket, or past it when `permanent`
    /// asks for that or there is none where they are.
    pub(crate) fn delete_files_multiple(
        parent_window: &ApplicationWindow,
        doomed: Vec<Doomed>,
        permanent: bool,
        source_panel: &FilePanel,
        toast_overlay: &ToastOverlay,
    ) {
        let file_paths: Vec<PathBuf> = doomed.iter().map(|each| each.path.clone()).collect();
        let source_panel = source_panel.clone();
        let window_for_report = parent_window.clone();
        let toast_overlay = toast_overlay.clone();

        // There is no wastebasket on a server: gvfs answers `trash` with "operation not
        // supported" while deleting works (measured on WebDAV). The selection comes from
        // one directory, so it is all on a server or none of it is — and deciding by
        // location rather than by trying is what lets the confirmation say what will
        // happen *before* the user agrees to it.
        let no_wastebasket = file_paths.iter().any(|path| crate::remote::deletes_permanently(path));
        // What is deleted there is gone: there is no wastebasket in the wastebasket.
        let from_wastebasket = file_paths.iter().any(|path| crate::trash::is_item(path));
        if permanent || no_wastebasket || from_wastebasket {
            let why = if from_wastebasket {
                Why::FromWastebasket
            } else if no_wastebasket {
                Why::NoWastebasket
            } else {
                Why::Asked
            };
            let to_delete = doomed.clone();
            Self::confirm_permanent(parent_window, &doomed, why, move |yes| {
                if yes {
                    Self::delete_permanently(
                        to_delete,
                        why,
                        &source_panel,
                        &window_for_report,
                        Journalled::New,
                    );
                }
            });
            return;
        }

        // A whole question per case, rather than one built from a verb and a noun
        // the translator cannot inflect.
        let question = match doomed.as_slice() {
            [one] if one.folder => tr!("Delete the folder \"{}\"?", one.name),
            [one] => tr!("Delete the file \"{}\"?", one.name),
            _ => tr!("Delete {n} item?" | "Delete {n} items?" % doomed.len()),
        };

        let dialog = adw::AlertDialog::new(
            Some(&question),
            Some(&tr!("The files will be moved to the wastebasket.")),
        );
        dialog.add_responses(&[("cancel", &tr!("Cancel")), ("delete", &tr!("Delete"))]);
        dialog.set_default_response(Some("delete"));
        dialog.set_close_response("cancel");

        dialog.choose(Some(parent_window), gio::Cancellable::NONE, move |answer| {
            if answer != "delete" {
                debug!("Delete cancelled");
                return;
            }
            Self::move_to_wastebasket(
                doomed,
                source_panel,
                window_for_report,
                toast_overlay,
                Journalled::New,
            );
        });
    }

    /// What says what F8 and the menu's deletion will do: the menu's item, and the F8
    /// button's tooltip — which GTK updates on screen while it is shown, and hands on to
    /// AT-SPI as the button's description.
    pub(super) fn sync_deletion_shows(&self) {
        self.sync_delete_items();
        let shifted = self.imp().shift_held.get();
        let no_wastebasket =
            crate::remote::deletes_permanently(&self.active_panel().current_path());
        let tooltip = match (shifted, no_wastebasket) {
            (true, _) => tr!("Delete permanently, past the wastebasket (Shift+F8)"),
            (false, true) => tr!("Delete permanently: there is no wastebasket here (F8)"),
            (false, false) => tr!("Move to the wastebasket (F8)"),
        };
        let button = &self.imp().delete_button;
        if button.tooltip_text().as_deref() != Some(tooltip.as_str()) {
            button.set_tooltip_text(Some(&tooltip));
        }
    }

    /// Asks before deleting `doomed` past the wastebasket, and gives `answer` the yes or
    /// the no.
    ///
    /// libadwaita's alert rather than GTK's: it takes a widget under its text, which is
    /// where the list of what goes stands, and it marks the answer destructive — red, as
    /// GNOME draws an answer that cannot be taken back. Shown in a window of its own, the
    /// main window being no `AdwWindow`.
    pub(super) fn confirm_permanent(
        parent: &ApplicationWindow,
        doomed: &[Doomed],
        why: Why,
        answer: impl FnOnce(bool) + 'static,
    ) {
        let several = doomed.len() > 1;
        let heading = match doomed {
            _ if why == Why::Emptying => tr!("Empty the wastebasket?"),
            [one] if one.folder => tr!("Delete the folder \"{}\" permanently?", one.name),
            [one] => tr!("Delete the file \"{}\" permanently?", one.name),
            _ => {
                tr!("Delete {n} item permanently?" | "Delete {n} items permanently?" % doomed.len())
            }
        };
        let body = match (why, several) {
            (Why::FromWastebasket, _) => {
                tr!("What is deleted from the wastebasket cannot be brought back.")
            }
            (Why::Emptying, _) => {
                tr!("{n} item will be deleted permanently, and it cannot be brought back."
                    | "All {n} items will be deleted permanently, and they cannot be brought back."
                        % doomed.len())
            }
            (Why::Asked, false) => {
                tr!("It will not go to the wastebasket, and it cannot be brought back.")
            }
            (Why::Asked, true) => {
                tr!("They will not go to the wastebasket, and they cannot be brought back.")
            }
            (Why::NoWastebasket, false) => {
                tr!("There is no wastebasket here, so it cannot be brought back.")
            }
            (Why::NoWastebasket, true) => {
                tr!("There is no wastebasket here, so they cannot be brought back.")
            }
        };

        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body)
            .close_response(CANCEL)
            .default_response(CANCEL)
            .build();
        let answer_label = if why == Why::Emptying {
            tr!("Empty the Wastebasket")
        } else {
            tr!("Delete permanently")
        };
        dialog.add_responses(&[(CANCEL, &tr!("Cancel")), (DELETE, &answer_label)]);
        dialog.set_response_appearance(DELETE, adw::ResponseAppearance::Destructive);

        let extra = gtk::Box::new(gtk::Orientation::Vertical, 12);
        if several {
            extra.append(&doomed_list(doomed));
        }
        let asks_for_typing = parent
            .downcast_ref::<AppWindow>()
            .and_then(|window| window.imp().settings.get())
            .is_some_and(|settings| settings.boolean(CONFIRM_PERMANENT_KEY));
        // Enter cancels, as Nautilus's does: Shift+F8 and an Enter in passing took files
        // for good. Typed for, the name or the number is the confirmation, and Enter in the
        // field deletes once it is right — the answer is grey until then.
        if asks_for_typing {
            let entry = typing_field(&extra, doomed, &dialog);
            dialog.set_default_response(Some(DELETE));
            dialog.set_focus(Some(&entry));
        }
        if extra.first_child().is_some() {
            dialog.set_extra_child(Some(&extra));
        }

        dialog.choose(Some(parent), gio::Cancellable::NONE, move |response| {
            if response != DELETE {
                debug!("Permanent deletion cancelled");
            }
            answer(response == DELETE);
        });
    }

    /// Moves the files to the wastebasket, which is gio's job and an asynchronous one.
    ///
    /// A `gio trash` subprocess used to be run per file, synchronously on the UI thread,
    /// which froze the window for the whole operation.
    ///
    /// `journalled` says whether this is a deletion of the user's or the undoing of a copy.
    ///
    /// What the wastebasket refuses for want of one where it is — `/dev/shm`, a disk with no
    /// room for a trash folder — a deletion of the user's offers to delete past it, as
    /// Nautilus does, rather than ending in an error with the file still there. What went
    /// into the wastebasket is said after the answer, and is undone as ever; what was
    /// deleted past it is an operation of its own. The undoing of a copy asks the same in its
    /// own words: it used to end in that error, and Ctrl+Z stayed on the copy for good.
    pub(super) fn move_to_wastebasket(
        doomed: Vec<Doomed>,
        source_panel: FilePanel,
        parent_window: ApplicationWindow,
        toast_overlay: ToastOverlay,
        journalled: Journalled,
    ) {
        glib::spawn_future_local(async move {
            let began = crate::utils::now();
            let mut failures = Vec::new();
            let mut refused = Vec::new();

            for each in &doomed {
                match crate::gfile::file(&each.path).trash_future(glib::Priority::DEFAULT).await {
                    Ok(()) => info!(path = %each.path.display(), "File moved to trash"),
                    Err(error) => {
                        error!(path = %each.path.display(), %error, "Failed to move file to trash");
                        if no_wastebasket_there(&error) {
                            refused.push(each.clone());
                        } else {
                            failures.push((each.path.clone(), error.to_string()));
                        }
                    }
                }
            }

            source_panel.refresh();
            // A panel at the wastebasket's top shows what came in; on a stick's own trash,
            // nothing else would.
            if let Some(window) = parent_window.downcast_ref::<AppWindow>() {
                window.refresh_wastebasket();
            }
            let ending = TrashEnding {
                asked: doomed.len() - refused.len(),
                gone: doomed
                    .iter()
                    .map(|each| &each.path)
                    .filter(|path| !refused.iter().any(|other| other.path == **path))
                    .filter(|path| !failures.iter().any(|(failed, _)| failed == *path))
                    .cloned()
                    .collect(),
                failures,
                journalled,
                began,
                parent_window,
                toast_overlay,
            };
            if refused.is_empty() {
                ending.say();
                return;
            }

            let window = ending.parent_window.clone();
            if let Journalled::UndoOf(id) = journalled {
                let body = tr!(
                    "There is no wastebasket where the copies are, so they will be deleted permanently."
                );
                Self::ask_to_undo_copy(&window, &body, &tr!("Delete"), move |yes| {
                    // An undoing ends once: with the deletion, or here.
                    if yes {
                        ending.say_failures();
                        Self::delete_permanently(
                            refused,
                            Why::NoWastebasket,
                            &source_panel,
                            &ending.parent_window,
                            journalled,
                        );
                    } else if ending.asked == 0 {
                        crate::journal::end_undo(id, None);
                    } else {
                        crate::journal::undo_in_part();
                        ending.say();
                    }
                });
                return;
            }

            let to_delete = refused.clone();
            Self::confirm_permanent(&window, &refused, Why::NoWastebasket, move |yes| {
                if yes {
                    Self::delete_permanently(
                        to_delete,
                        Why::NoWastebasket,
                        &source_panel,
                        &ending.parent_window,
                        Journalled::New,
                    );
                }
                if ending.asked > 0 {
                    ending.say();
                }
            });
        });
    }

    /// Deletes `doomed` for good, each with everything under it, as an operation in the
    /// list: its progress counted by the entry, a pause, a cancellation, the question before
    /// the last window closes — what a copy has. [`crate::deletion`] does it, on the
    /// operation's thread of its own.
    ///
    /// It used to be a walk of unknown size on the shared pool, with nothing on screen and
    /// no way to stop it: a tree on a server took minutes, and a few of them left no thread
    /// to read a folder with. It takes no turn on its disk — it writes no data — and has no
    /// window in front: its row in the list, as Nautilus shows a deletion.
    ///
    /// Recursive, which is why this is not one `g_file_delete`: gio refuses a directory that
    /// is not empty ("Directory not empty", measured on WebDAV), so the one call would fail
    /// on exactly the case a file manager has to handle.
    pub(super) fn delete_permanently(
        doomed: Vec<Doomed>,
        why: Why,
        source_panel: &FilePanel,
        parent_window: &ApplicationWindow,
        journalled: Journalled,
    ) {
        let title = deletion_title(&doomed, why);
        let file_paths: Vec<PathBuf> = doomed.into_iter().map(|each| each.path).collect();
        let source_panel = source_panel.clone();
        let parent_window = parent_window.clone();

        crate::operations::begin(
            crate::operations::Kind::Delete,
            title,
            crate::operations::Footprint::Delete,
            move |id, progress| {
                // The widgets go to the worker and back untouched: a `ThreadGuard` is Send
                // for any T, and opens only on the main thread, where the answer is handled.
                let ui = glib::thread_guard::ThreadGuard::new((source_panel, parent_window));
                let began = crate::utils::now();
                crate::thread_pool::spawn_own("operation", move || {
                    let deleted = crate::deletion::delete(&file_paths, &progress);
                    glib::idle_add_once(move || {
                        let (source_panel, parent_window) = ui.into_inner();
                        Self::finish_permanent_deletion(
                            id,
                            journalled,
                            began,
                            &file_paths,
                            deleted,
                            &source_panel,
                            &parent_window,
                        );
                    });
                });
            },
        );
    }

    /// The end of a permanent deletion, on the main thread: the operation ended, the panels
    /// read again, the journal and what the user is told. In the window it began in — or,
    /// that one closed, in another ([`AppWindow::reporting_window`]).
    fn finish_permanent_deletion(
        id: crate::operations::Id,
        journalled: Journalled,
        began: i64,
        asked: &[PathBuf],
        deleted: crate::deletion::Deleted,
        source_panel: &FilePanel,
        began_in: &ApplicationWindow,
    ) {
        use crate::progress_dialog::OperationOutcome;
        crate::operations::end(
            id,
            match (deleted.failures.first(), deleted.cancelled) {
                (Some((_, error)), _) => OperationOutcome::Failed(error.clone()),
                (None, true) => OperationOutcome::Cancelled,
                (None, false) => OperationOutcome::Completed,
            },
        );

        let reporting = AppWindow::reporting_window(began_in);
        if let Some(window) = &reporting {
            if window.upcast_ref::<ApplicationWindow>() == began_in {
                // A folder of the wastebasket may be what went: that panel is the
                // wastebasket's to read again, up to its top.
                if !source_panel.in_wastebasket() {
                    source_panel.refresh();
                }
            } else {
                let mut folders: Vec<&std::path::Path> =
                    asked.iter().filter_map(|path| path.parent()).collect();
                folders.sort();
                folders.dedup();
                for folder in folders {
                    window.refresh_showing(folder);
                }
            }
            window.refresh_wastebasket();
        }

        let tally = Tally {
            asked: asked.len(),
            gone: &deleted.gone,
            in_part: &deleted.in_part,
            failures: &deleted.failures,
            stopped: deleted.cancelled.then_some((deleted.done, deleted.total)),
        };
        match &reporting {
            Some(window) => Self::finish_deletion(
                journalled,
                Kind::Delete,
                began,
                tally,
                window.upcast_ref(),
                &window.imp().toast_overlay,
            ),
            // No window left to say it in: the journal still has to hear of it.
            None => {
                Self::journal_ending(journalled, Kind::Delete, began, &tally);
            }
        }
    }

    /// Journals a deletion and says how it went — or, for the undoing of a copy, marks the
    /// copy undone and says that.
    fn finish_deletion(
        journalled: Journalled,
        kind: Kind,
        began: i64,
        tally: Tally,
        parent_window: &ApplicationWindow,
        toast_overlay: &ToastOverlay,
    ) {
        let permanent = kind == Kind::Delete;
        let journalled_as = Self::journal_ending(journalled, kind, began, &tally);
        if !tally.failures.is_empty() {
            Self::report_delete_result(parent_window, toast_overlay, &tally, permanent, None);
            return;
        }
        if let Some((done, total)) = tally.stopped {
            // What went is gone for good, so how far it got is said; nothing gone, nothing to say.
            if done > 0 {
                toast_overlay.add_toast(crate::ui::toast(&tr!(
                    "Deletion stopped: {} of {} deleted",
                    done,
                    total
                )));
            }
            return;
        }
        match journalled {
            Journalled::New => {
                let undo = (!permanent).then_some(journalled_as).flatten();
                Self::report_delete_result(parent_window, toast_overlay, &tally, permanent, undo);
            }
            Journalled::UndoOf(_) => {
                let done = tally.gone.len();
                let message = if permanent {
                    tr!("Copy undone: {n} copy deleted" | "Copy undone: {n} copies deleted" % done)
                } else {
                    tr!("Copy undone: {n} copy moved to the wastebasket"
                        | "Copy undone: {n} copies moved to the wastebasket" % done)
                };
                toast_overlay.add_toast(crate::ui::toast(&message));
            }
        }
    }

    /// What the journal keeps of a deletion: a new operation, its id returned — or the
    /// copy it undid marked undone, in part where only part went.
    ///
    /// A folder deleted in part is kept with those gone whole: what was in it is gone for good,
    /// and Ctrl+Z says so rather than undoing what was done before it. And a copy on a server
    /// taken away in part is undone in part: it is not what was copied any more, and undoing it
    /// again would keep it for changed, each time.
    fn journal_ending(
        journalled: Journalled,
        kind: Kind,
        began: i64,
        tally: &Tally,
    ) -> Option<u64> {
        use crate::journal::{Item, Operation, Outcome};
        match journalled {
            Journalled::New => {
                // Titled now, while the panel's Drive titles still name them.
                let went = tally.gone.iter().chain(tally.in_part);
                let items = went.map(|path| Item::new(Some(path), None, false)).collect();
                let outcome = match (tally.failures.first(), tally.stopped) {
                    (Some((_, error)), _) => Outcome::Failed(error.clone()),
                    (None, Some(_)) => Outcome::Cancelled,
                    (None, None) => Outcome::Completed,
                };
                crate::journal::record(Operation::new(kind, began, items, tally.asked, outcome))
            }
            Journalled::UndoOf(id) => {
                let partly = !tally.failures.is_empty() || tally.stopped.is_some();
                let went = !tally.gone.is_empty() || !tally.in_part.is_empty();
                crate::journal::end_undo(id, went.then_some(partly));
                None
            }
        }
    }

    /// Tells the user how the deletion went.
    ///
    /// Errors used to go to the log and nowhere else: the user pressed F8 and got
    /// neither a result nor any explanation of why the file was still there.
    fn report_delete_result(
        parent_window: &ApplicationWindow,
        toast_overlay: &ToastOverlay,
        tally: &Tally,
        permanent: bool,
        undo: Option<u64>,
    ) {
        let (total, failures) = (tally.asked, tally.failures);
        if failures.is_empty() {
            // Two whole sentences rather than one with a word swapped in: what happened is
            // different in each case, and Russian inflects the noun after the verb.
            let message = if permanent {
                tr!("{n} item deleted permanently" | "{n} items deleted permanently" % total)
            } else {
                tr!("{n} item moved to the wastebasket"
                    | "{n} items moved to the wastebasket" % total)
            };
            toast_overlay.add_toast(match undo {
                Some(id) => super::undo::undo_toast(&message, id),
                None => crate::ui::toast(&message),
            });
            return;
        }

        let details = failures
            .iter()
            .map(|(path, error)| format!("  {} — {}", path.display(), error))
            .collect::<Vec<_>>()
            .join("\n");

        // What went, not what did not fail: a deletion stopped halfway reached some of them
        // not at all.
        let message = if tally.gone.is_empty() {
            tr!("Could not delete:\n{}", details)
        } else {
            tr!("Deleted {} of {}. Could not delete:\n{}", tally.gone.len(), total, details)
        };

        Self::show_error_dialog(parent_window, &tr!("Deletion error"), &message);
    }
}

/// How a deletion ended, as the journal and the user are told: of how many items asked
/// for, which went, which went in part, which would not and why, and — stopped by the user —
/// how many entries had gone of how many.
struct Tally<'a> {
    asked: usize,
    gone: &'a [PathBuf],
    in_part: &'a [PathBuf],
    failures: &'a [(PathBuf, String)],
    stopped: Option<(u64, u64)>,
}

/// What came of moving files to the wastebasket, but for those it refused for want of one:
/// kept to be said once the question about them is answered.
struct TrashEnding {
    asked: usize,
    gone: Vec<PathBuf>,
    failures: Vec<(PathBuf, String)>,
    journalled: Journalled,
    began: i64,
    parent_window: ApplicationWindow,
    toast_overlay: ToastOverlay,
}

impl TrashEnding {
    fn tally(&self) -> Tally<'_> {
        Tally {
            asked: self.asked,
            gone: &self.gone,
            // Into the wastebasket an item goes whole or not at all.
            in_part: &[],
            failures: &self.failures,
            stopped: None,
        }
    }

    /// Journals it and says how it went.
    fn say(&self) {
        AppWindow::finish_deletion(
            self.journalled,
            Kind::Trash,
            self.began,
            self.tally(),
            &self.parent_window,
            &self.toast_overlay,
        );
    }

    /// Says what could not be moved, if anything, of an undoing that goes on without it.
    fn say_failures(&self) {
        if !self.failures.is_empty() {
            crate::journal::undo_in_part();
            AppWindow::report_delete_result(
                &self.parent_window,
                &self.toast_overlay,
                &self.tally(),
                false,
                None,
            );
        }
    }
}

/// What the operations' list calls a permanent deletion.
fn deletion_title(doomed: &[Doomed], why: Why) -> String {
    match doomed {
        _ if why == Why::Emptying => tr!("Emptying the wastebasket"),
        [one] => tr!("Deleting \"{}\"", one.name),
        many => tr!("Deleting {n} item" | "Deleting {n} items" % many.len()),
    }
}

/// The field a name or a number is typed into before the deletion may go ahead, with what
/// to type above it, put into `extra`. The answer that deletes is greyed until it matches,
/// and Enter in the field gives that answer only then: an insensitive default does nothing.
fn typing_field(extra: &gtk::Box, doomed: &[Doomed], dialog: &adw::AlertDialog) -> gtk::Entry {
    let typed = Typed::asked_of(doomed);
    let prompt = gtk::Label::builder().wrap(true).xalign(0.0).build();
    prompt.set_text(&match (&typed, doomed) {
        (Typed::Name(_), [one]) if one.folder => tr!("To confirm, type the name of the folder:"),
        (Typed::Name(_), _) => tr!("To confirm, type the name of the file:"),
        (Typed::Count(_), _) => tr!("To confirm, type how many items are deleted:"),
    });
    extra.append(&prompt);

    if let Typed::Name(name) = &typed {
        // Selectable, so that a name with a character no keyboard has — a name not in
        // UTF-8 shows one — can still be copied into the field.
        let shown = gtk::Label::builder()
            .label(name.as_str())
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .xalign(0.0)
            .selectable(true)
            .build();
        shown.add_css_class("heading");
        extra.append(&shown);
    }

    let entry = gtk::Entry::builder().activates_default(true).build();
    entry.update_relation(&[gtk::accessible::Relation::LabelledBy(&[prompt.upcast_ref()])]);
    extra.append(&entry);

    dialog.set_response_enabled(DELETE, false);
    entry.connect_changed(glib::clone!(
        #[weak]
        dialog,
        move |entry| dialog.set_response_enabled(DELETE, typed.accepts(&entry.text()))
    ));
    entry
}

/// The list of what a permanent deletion takes: an icon and a name a row — the shared
/// short list of [`crate::ui`], which the question before a merge lists its files in too.
fn doomed_list(doomed: &[Doomed]) -> gtk::ScrolledWindow {
    crate::ui::short_list(
        doomed
            .iter()
            .map(|each| crate::ui::ListRow {
                icon: if each.folder { "folder-symbolic" } else { "text-x-generic-symbolic" },
                text: each.name.clone(),
                detail: None,
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doomed(name: &str) -> Doomed {
        Doomed { path: PathBuf::from("/tmp").join(name), name: name.to_owned(), folder: false }
    }

    #[test]
    fn only_the_want_of_a_wastebasket_offers_deleting_past_it() {
        let error = |kind| glib::Error::new(kind, "whatever the backend says");
        assert!(no_wastebasket_there(&error(gio::IOErrorEnum::NotSupported)));
        assert!(!no_wastebasket_there(&error(gio::IOErrorEnum::PermissionDenied)));
        assert!(!no_wastebasket_there(&error(gio::IOErrorEnum::NotFound)));
        assert!(!no_wastebasket_there(&error(gio::IOErrorEnum::Busy)));
    }

    #[test]
    fn one_is_confirmed_by_its_name_to_the_letter() {
        let typed = Typed::asked_of(&[doomed(" photos 2024 ")]);
        assert_eq!(typed, Typed::Name(" photos 2024 ".into()));
        assert!(typed.accepts(" photos 2024 "));
        assert!(!typed.accepts("photos 2024"), "the spaces of a name are its own");
        assert!(!typed.accepts(" Photos 2024 "), "the case of a name is its own");
        assert!(!typed.accepts(" photos 2024"));
        assert!(!typed.accepts(""));
        assert!(!typed.accepts("1"), "the count stands for several, not one");
    }

    #[test]
    fn several_are_confirmed_by_their_number() {
        let typed = Typed::asked_of(&[doomed("a"), doomed("b"), doomed("c")]);
        assert_eq!(typed, Typed::Count(3));
        assert!(typed.accepts("3"));
        assert!(typed.accepts(" 3 "));
        assert!(typed.accepts("03"));
        assert!(!typed.accepts("4"));
        assert!(!typed.accepts("2"));
        assert!(!typed.accepts(""));
        assert!(!typed.accepts("three"));
        assert!(!typed.accepts("a"), "a name is not the number");
    }
}
