// SPDX-License-Identifier: GPL-3.0-or-later

use crate::aside::Latest;
use crate::deletion::{Asked, Deleted, Item};
use crate::file_entry::FileEntry;
use crate::file_panel::FilePanel;
use crate::journal::{Journalled, Kind};
use crate::operations;
use crate::progress_dialog::OperationOutcome;
use adw::prelude::*;
use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{ApplicationWindow, gio, glib};
use libadwaita as adw;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use tr::tr;
use tracing::{debug, warn};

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
    /// What the question about it is about: that, and nothing that has come in its place since, is
    /// what goes. `None` until it is looked at ([`Looking`]).
    pub asked: Option<Asked>,
    /// The disks and servers mounted inside, which the question says will stay.
    pub leaving: Vec<PathBuf>,
}

impl Doomed {
    pub fn of(entry: &FileEntry) -> Self {
        let (path, name, folder) = (entry.path(), entry.name(), entry.is_dir());
        Doomed { path, name, folder, asked: None, leaving: Vec::new() }
    }

    /// A copy an undo takes away, with no row behind it, and what it was like when it was looked
    /// at ([`crate::fingerprint`]): once a question about it is answered, it is looked at again.
    pub fn copy(path: PathBuf, name: String, print: u64) -> Self {
        Doomed { path, name, folder: false, asked: Some(Asked::Copy(print)), leaving: Vec::new() }
    }

    /// What a copy was like: see [`Self::copy`].
    pub fn print(&self) -> Option<u64> {
        match self.asked {
            Some(Asked::Copy(print)) => Some(print),
            _ => None,
        }
    }

    fn item(self) -> Item {
        let asked = self.asked.unwrap_or_else(|| {
            warn!(path = %self.path.display(), "Nobody has looked at what is to be deleted");
            Asked::Unseen(crate::within::another_here().to_string())
        });
        Item { path: self.path, asked, leaving: self.leaving }
    }
}

/// What a question before a deletion is about, looked at from the moment it comes up, beside it:
/// the question waits for no server, and only an answer that comes before the server's does.
struct Looking {
    doomed: Vec<Doomed>,
    found: mpsc::Receiver<Vec<Asked>>,
    /// Calls the look off, should the answer be no.
    latest: Latest,
}

impl Looking {
    fn at(doomed: Vec<Doomed>) -> Self {
        let latest = Latest::default();
        let cancellable = latest.ask();
        let (sender, found) = mpsc::channel();
        let shown: Vec<_> = doomed.iter().map(|each| (each.path.clone(), each.folder)).collect();
        crate::thread_pool::spawn_own("look", move || {
            // Nobody waits for it any more: the question is answered, or the window gone.
            let _ = sender.send(crate::deletion::look_as_asked(&shown, &cancellable));
        });
        Self { doomed, found, latest }
    }

    /// Hands `then` what is to be deleted, each with what it was as the question came up. Not
    /// where the look is called off, or failed: nothing is deleted then.
    fn over(self, window: &AppWindow, then: impl FnOnce(Vec<Doomed>) + 'static) {
        let Self { doomed, found, latest } = self;
        let with = |asked: Vec<Asked>| {
            let doomed = doomed.into_iter().zip(asked);
            doomed.map(|(each, asked)| Doomed { asked: Some(asked), ..each }).collect()
        };
        if let Ok(asked) = found.try_recv() {
            return then(with(asked));
        }
        let wait = move |cancellable: &gio::Cancellable| loop {
            match found.recv_timeout(Duration::from_millis(20)) {
                Ok(asked) => return Some(asked),
                Err(mpsc::RecvTimeoutError::Timeout) if !cancellable.is_cancelled() => {}
                Err(_) => return None,
            }
        };
        window.look_aside(tr!("Looking at what is to be deleted..."), wait, move |asked| {
            drop(latest);
            if let Some(asked) = asked.flatten() {
                then(with(asked));
            }
        });
    }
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
    ) {
        let Some(window) = parent_window.downcast_ref::<AppWindow>().cloned() else {
            warn!("No window to ask from; nothing is deleted");
            return;
        };
        let file_paths: Vec<PathBuf> = doomed.iter().map(|each| each.path.clone()).collect();
        let source_panel = source_panel.clone();
        let mut doomed = doomed;

        // There is no wastebasket on a server: gvfs answers `trash` with "operation not
        // supported" while deleting works (measured on WebDAV). The selection comes from
        // one directory, so it is all on a server or none of it is — and deciding by
        // location rather than by trying is what lets the confirmation say what will
        // happen *before* the user agrees to it.
        let no_wastebasket = file_paths.iter().any(|path| crate::remote::deletes_permanently(path));
        // What is deleted there is gone: there is no wastebasket in the wastebasket.
        let from_wastebasket = file_paths.iter().any(|path| crate::trash::is_item(path));
        // An item of the wastebasket cannot go in part: with a disk inside it stays, and is named.
        if !from_wastebasket {
            let mounted = crate::mounts::inside(file_paths.iter().map(PathBuf::as_path));
            for (each, disks) in doomed.iter_mut().zip(mounted) {
                if disks.contains(&each.path) {
                    window.show_toast(&tr!(
                        "\"{}\" was not deleted: a disk or a server is connected there. Disconnect it first",
                        each.name
                    ));
                    return;
                }
                each.leaving = disks;
            }
        }
        if permanent || no_wastebasket || from_wastebasket {
            let why = if from_wastebasket {
                Why::FromWastebasket
            } else if no_wastebasket {
                Why::NoWastebasket
            } else {
                Why::Asked
            };
            let looking = Looking::at(doomed.clone());
            Self::confirm_permanent(parent_window, &doomed, why, move |yes| {
                if !yes {
                    return;
                }
                let parent = window.clone();
                looking.over(&window, move |doomed| {
                    let (parent, journalled) = (parent.upcast_ref(), Journalled::New);
                    Self::delete_permanently(doomed, why, &source_panel, parent, journalled);
                });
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

        let mut body = tr!("The files will be moved to the wastebasket.");
        let mut answer_label = tr!("Delete");
        if let Some((said, but_the_disks)) = around_the_disks(&doomed) {
            body = format!("{body}\n\n{said}");
            answer_label = but_the_disks;
        }
        let dialog = crate::ui::question(&question, &body);
        dialog.add_responses(&[("cancel", &tr!("Cancel")), ("delete", &answer_label)]);
        dialog.set_default_response(Some("delete"));
        dialog.set_close_response("cancel");

        let looking = Looking::at(doomed);
        dialog.choose(Some(parent_window), gio::Cancellable::NONE, move |answer| {
            if answer != "delete" {
                debug!("Delete cancelled");
                return;
            }
            let parent = window.clone();
            looking.over(&window, move |doomed| {
                let (parent, journalled) = (parent.upcast_ref(), Journalled::New);
                Self::move_to_wastebasket(doomed, &source_panel, parent, journalled);
            });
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

        let (body, answer_label) = match around_the_disks(doomed) {
            Some((said, but_the_disks)) => (format!("{body}\n\n{said}"), but_the_disks),
            None if why == Why::Emptying => (body, tr!("Empty the Wastebasket")),
            None => (body, tr!("Delete permanently")),
        };
        let dialog = crate::ui::question(&heading, &body);
        dialog.set_close_response(CANCEL);
        dialog.set_default_response(Some(CANCEL));
        dialog.add_responses(&[(CANCEL, &tr!("Cancel")), (DELETE, &answer_label)]);
        dialog.set_response_appearance(DELETE, adw::ResponseAppearance::Destructive);

        Self::show_what_goes_for_good(parent, &dialog, doomed, DELETE);

        dialog.choose(Some(parent), gio::Cancellable::NONE, move |response| {
            if response != DELETE {
                debug!("Permanent deletion cancelled");
            }
            answer(response == DELETE);
        });
    }

    /// What a question before deleting `doomed` for good holds under its text: what goes, if
    /// that is several, and with [`CONFIRM_PERMANENT_KEY`] on the field to type in, until which
    /// `response` is grey.
    ///
    /// Enter cancels, as Nautilus's does: Shift+F8 and an Enter in passing took files for good.
    /// Typed for, the name or the number is the confirmation, and Enter in the field deletes
    /// once it is right.
    pub(super) fn show_what_goes_for_good(
        parent: &ApplicationWindow,
        dialog: &adw::AlertDialog,
        doomed: &[Doomed],
        response: &'static str,
    ) {
        let extra = gtk::Box::new(gtk::Orientation::Vertical, 12);
        if doomed.len() > 1 {
            extra.append(&doomed_list(doomed));
        }
        let asks_for_typing = parent
            .downcast_ref::<AppWindow>()
            .and_then(|window| window.imp().settings.get())
            .is_some_and(|settings| settings.boolean(CONFIRM_PERMANENT_KEY));
        if asks_for_typing {
            let entry = typing_field(&extra, doomed, dialog, response);
            dialog.set_default_response(Some(response));
            dialog.set_focus(Some(&entry));
        }
        if extra.first_child().is_some() {
            dialog.set_extra_child(Some(&extra));
        }
    }

    /// Moves the files to the wastebasket, as an operation in the list: counted by the item,
    /// paused and stopped there ([`crate::deletion::to_wastebasket`]).
    ///
    /// They used to go one after another with nothing on screen and nothing to stop them, and
    /// the window closed meanwhile without asking: of a thousand files, those that had gone by
    /// then were in no journal, and could not be brought back but by hand.
    ///
    /// `journalled` says whether this is a deletion of the user's or the undoing of a copy.
    pub(super) fn move_to_wastebasket(
        doomed: Vec<Doomed>,
        source_panel: &FilePanel,
        parent_window: &ApplicationWindow,
        journalled: Journalled,
    ) {
        let title = trashing_title(&names_of(&doomed));
        Self::begin_deletion(Kind::Trash, title, doomed, source_panel, parent_window, journalled);
    }

    /// Deletes `doomed` for good, each with everything under it, as an operation in the
    /// list: its progress counted by the entry, a pause, a cancellation, the question before
    /// the last window closes — what a copy has. [`crate::deletion::delete`] does it.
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
        let title = match why {
            Why::Emptying => tr!("Emptying the wastebasket"),
            _ => deleting_title(&names_of(&doomed)),
        };
        Self::begin_deletion(Kind::Delete, title, doomed, source_panel, parent_window, journalled);
    }

    /// Begins the operation: into the wastebasket for [`Kind::Trash`], else for good.
    fn begin_deletion(
        kind: Kind,
        title: String,
        doomed: Vec<Doomed>,
        source_panel: &FilePanel,
        parent_window: &ApplicationWindow,
        journalled: Journalled,
    ) {
        let (listed_as, delete): (_, fn(&[Item], &_) -> Deleted) = match kind {
            Kind::Trash => (operations::Kind::Trash, crate::deletion::to_wastebasket),
            _ => (operations::Kind::Delete, crate::deletion::delete),
        };
        let items: Vec<Item> = doomed.iter().cloned().map(Doomed::item).collect();
        let source_panel = source_panel.clone();
        let began_in = parent_window.clone();
        Self::run_operation(
            listed_as,
            title,
            move |progress| delete(&items, progress),
            move |id, began, deleted| {
                let ending = Ending { kind, journalled, began, doomed, deleted };
                Self::deletion_ended(id, ending, &source_panel, &began_in);
            },
        );
    }

    /// The end of a deletion, on the main thread: the journal, the operation ended, the panels
    /// read again and what the user is told. In the window it began in — or, that one closed,
    /// in another ([`AppWindow::reporting_window`]).
    ///
    /// What the wastebasket refused for want of one where it is — `/dev/shm`, a disk with no
    /// room for a trash folder — is asked about: whether to delete it past it, as Nautilus
    /// does, rather than ending in an error with the file still there. **What went is
    /// journalled before that**, and said after the answer: it used to wait for the answer
    /// too, and a window closed over the question had it in no journal.
    fn deletion_ended(
        id: operations::Id,
        ending: Ending,
        source_panel: &FilePanel,
        began_in: &ApplicationWindow,
    ) {
        let refused = ending.to_ask_about();
        // The undoing of a copy ends once, after the answer.
        let undoing = matches!(ending.journalled, Journalled::UndoOf(_));
        let noted = if undoing && !refused.is_empty() { None } else { ending.journal() };
        operations::end(id, ending.outcome());

        let Some(window) = AppWindow::reporting_window(began_in) else {
            // Nobody to ask: what was refused stays.
            if undoing && !refused.is_empty() {
                crate::journal::undo_in_part();
                ending.journal();
            }
            return;
        };
        if window.upcast_ref::<ApplicationWindow>() == began_in {
            // A folder of the wastebasket may be what went: that panel is the
            // wastebasket's to read again, up to its top.
            if !source_panel.in_wastebasket() {
                source_panel.refresh();
            }
        } else {
            let mut folders: Vec<&std::path::Path> =
                ending.doomed.iter().filter_map(|each| each.path.parent()).collect();
            folders.sort();
            folders.dedup();
            for folder in folders {
                window.refresh_showing(folder);
            }
        }
        // A panel at the wastebasket's top shows what came in; on a stick's own trash,
        // nothing else would.
        window.refresh_wastebasket();

        if refused.is_empty() {
            window.say_deleted(id, &ending, noted);
        } else if undoing {
            window.ask_about_refused_copies(id, ending, refused, source_panel);
        } else {
            window.ask_about_refused(id, ending, noted, refused, source_panel);
        }
    }

    /// Offers to delete `refused`, which there is no wastebasket for, past it. That is an
    /// operation of its own; what went into the wastebasket, `noted` in the journal, is said
    /// after the answer.
    fn ask_about_refused(
        &self,
        id: operations::Id,
        ending: Ending,
        noted: Option<u64>,
        refused: Vec<Doomed>,
        source_panel: &FilePanel,
    ) {
        let (window, source_panel) = (self.clone(), source_panel.clone());
        let to_delete = refused.clone();
        Self::confirm_permanent(self.upcast_ref(), &refused, Why::NoWastebasket, move |yes| {
            if yes {
                Self::delete_permanently(
                    to_delete,
                    Why::NoWastebasket,
                    &source_panel,
                    window.upcast_ref(),
                    Journalled::New,
                );
            }
            if ending.asked() > 0 {
                window.say_deleted(id, &ending, noted);
            }
        });
    }

    /// [`Self::ask_about_refused`] for the undoing of a copy, in its own words. It used to end
    /// in an error, and Ctrl+Z stayed on the copy for good.
    fn ask_about_refused_copies(
        &self,
        id: operations::Id,
        ending: Ending,
        refused: Vec<Doomed>,
        source_panel: &FilePanel,
    ) {
        let (window, source_panel) = (self.clone(), source_panel.clone());
        let body = tr!(
            "There is no wastebasket where the copies are, so they will be deleted permanently."
        );
        let parent = self.upcast_ref();
        Self::ask_to_undo_copy(parent, &body, Some(&refused.clone()), move |yes| {
            let done = window.clone();
            let kept = move |ending: Ending| {
                crate::journal::undo_in_part();
                ending.journal();
                if ending.asked() > 0 {
                    done.say_deleted(id, &ending, None);
                }
            };
            if !yes {
                return kept(ending);
            }
            let then = window.clone();
            window.those_still_so(refused, move |still| {
                // Changed while the question stood, every one, or the look was called off.
                let Some((refused, _)) = still.filter(|(same, _)| !same.is_empty()) else {
                    return kept(ending);
                };
                if !ending.deleted.failures.is_empty() {
                    crate::journal::undo_in_part();
                    then.say_not_deleted(id, &ending);
                }
                Self::delete_permanently(
                    refused,
                    Why::NoWastebasket,
                    &source_panel,
                    then.upcast_ref(),
                    ending.journalled,
                );
            });
        });
    }

    /// Says how the deletion went; `noted` is its id in the journal, for undoing it.
    fn say_deleted(&self, id: operations::Id, ending: &Ending, noted: Option<u64>) {
        let Deleted { gone, failures, cancelled, done, total, .. } = &ending.deleted;
        let permanent = ending.kind == Kind::Delete;
        if !failures.is_empty() {
            self.say_not_deleted(id, ending);
            return;
        }
        let message = match (ending.journalled, *cancelled) {
            // How far it got; nothing gone, nothing to say.
            (_, true) if *done == 0 => return,
            (_, true) if permanent => {
                tr!("Deletion stopped: {} of {} deleted", done, total)
            }
            (_, true) => tr!("Moving to the wastebasket stopped: {} of {} moved", done, total),
            // Two whole sentences rather than one with a word swapped in: what happened is
            // different in each case, and Russian inflects the noun after the verb.
            (Journalled::New, false) if permanent => {
                tr!("{n} item deleted permanently" | "{n} items deleted permanently" % gone.len())
            }
            (Journalled::New, false) => tr!("{n} item moved to the wastebasket"
                | "{n} items moved to the wastebasket" % gone.len()),
            (Journalled::UndoOf(_), false) if permanent => {
                tr!("Copy undone: {n} copy deleted"
                    | "Copy undone: {n} copies deleted" % gone.len())
            }
            (Journalled::UndoOf(_), false) => tr!("Copy undone: {n} copy moved to the wastebasket"
                | "Copy undone: {n} copies moved to the wastebasket" % gone.len()),
        };
        // What went into the wastebasket can be brought back, stopped halfway too.
        match noted.filter(|_| !permanent) {
            Some(noted) => self.show_toast_with_undo(&message, noted),
            None => self.show_toast(&message),
        }
    }

    /// Says what would not go, and why.
    ///
    /// Errors used to go to the log and nowhere else: the user pressed F8 and got
    /// neither a result nor any explanation of why the file was still there.
    fn say_not_deleted(&self, id: operations::Id, ending: &Ending) {
        let Deleted { gone, failures, .. } = &ending.deleted;
        let details = failures
            .iter()
            .map(|(path, error)| {
                format!("  {} — {error}", crate::utils::format_path_for_display(path))
            })
            .collect::<Vec<_>>()
            .join("\n");

        // What went, not what did not fail: a deletion stopped halfway reached some of them
        // not at all.
        let message = if gone.is_empty() {
            tr!("Could not delete:\n{}", details)
        } else {
            tr!("Deleted {} of {}. Could not delete:\n{}", gone.len(), ending.asked(), details)
        };
        self.say_operation_failed(id, &tr!("Deletion error"), &message);
    }
}

/// How a deletion ended, as the journal and the user are told.
struct Ending {
    /// Into the wastebasket, or for good.
    kind: Kind,
    journalled: Journalled,
    began: i64,
    /// What was to go.
    doomed: Vec<Doomed>,
    deleted: Deleted,
}

impl Ending {
    /// How many things it was about: those there is no wastebasket for are another deletion's.
    fn asked(&self) -> usize {
        self.deleted.asked
    }

    /// The items there is no wastebasket for, whose deletion for good is asked about — unless
    /// the user has stopped it all.
    fn to_ask_about(&self) -> Vec<Doomed> {
        if self.deleted.cancelled {
            return Vec::new();
        }
        let refused = |each: &&Doomed| self.deleted.refused.contains(&each.path);
        self.doomed.iter().filter(refused).cloned().collect()
    }

    /// How it ends in the operations' list. With a question to follow it is not done yet, and
    /// has nothing to say.
    fn outcome(&self) -> OperationOutcome {
        match self.deleted.failures.first() {
            Some((_, error)) => OperationOutcome::Failed(error.clone()),
            None if self.deleted.cancelled || !self.deleted.refused.is_empty() => {
                OperationOutcome::Cancelled
            }
            None => OperationOutcome::Completed,
        }
    }

    /// What the journal keeps of it: a new operation, its id returned — or the copy it undid
    /// marked undone, in part where only part went.
    ///
    /// A folder deleted in part is kept with those gone whole: what was in it is gone for good,
    /// and Ctrl+Z says so rather than undoing what was done before it. And a copy on a server
    /// taken away in part is undone in part: it is not what was copied any more, and undoing it
    /// again would keep it for changed, each time.
    fn journal(&self) -> Option<u64> {
        use crate::journal::{Item, Operation, Outcome};
        let Deleted { gone, in_part, failures, cancelled, .. } = &self.deleted;
        match self.journalled {
            Journalled::New => {
                // Titled now, while the panel's Drive titles still name them.
                let went = gone.iter().chain(in_part);
                let items = went.map(|path| Item::new(Some(path), None, false)).collect();
                let outcome = match failures.first() {
                    Some((_, error)) => Outcome::Failed(error.clone()),
                    None if *cancelled => Outcome::Cancelled,
                    None => Outcome::Completed,
                };
                let operation = Operation::new(self.kind, self.began, items, self.asked(), outcome);
                crate::journal::record(operation)
            }
            Journalled::UndoOf(id) => {
                let partly = !failures.is_empty() || *cancelled;
                let went = !gone.is_empty() || !in_part.is_empty();
                crate::journal::end_undo(id, went.then_some(partly));
                None
            }
        }
    }
}

/// What a question about deleting `doomed` says of the disks mounted in there, which stay, and what
/// its answer is called then. `None`, where there are none.
fn around_the_disks(doomed: &[Doomed]) -> Option<(String, String)> {
    let disks: Vec<PathBuf> = doomed.iter().flat_map(|each| each.leaving.clone()).collect();
    let said = super::helpers::disks_that_stay(&disks, doomed.len() == 1)?;
    let answer = match disks.as_slice() {
        [_] => tr!("Delete everything but the disk"),
        _ => tr!("Delete everything but the disks"),
    };
    Some((said, answer))
}

fn names_of(doomed: &[Doomed]) -> Vec<String> {
    doomed.iter().map(|each| each.name.clone()).collect()
}

/// What the operations' list calls putting items of these names into the wastebasket.
pub(super) fn trashing_title(names: &[String]) -> String {
    match names {
        [one] => tr!("Moving \"{}\" to the wastebasket", one),
        many => tr!("Moving {n} item to the wastebasket"
            | "Moving {n} items to the wastebasket" % many.len()),
    }
}

/// What the operations' list calls deleting items of these names for good.
pub(super) fn deleting_title(names: &[String]) -> String {
    match names {
        [one] => tr!("Deleting \"{}\"", one),
        many => tr!("Deleting {n} item" | "Deleting {n} items" % many.len()),
    }
}

/// The field a name or a number is typed into before the deletion may go ahead, with what
/// to type above it, put into `extra`. The answer that deletes is greyed until it matches,
/// and Enter in the field gives that answer only then: an insensitive default does nothing.
fn typing_field(
    extra: &gtk::Box,
    doomed: &[Doomed],
    dialog: &adw::AlertDialog,
    response: &'static str,
) -> gtk::Entry {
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

    dialog.set_response_enabled(response, false);
    entry.connect_changed(glib::clone!(
        #[weak]
        dialog,
        move |entry| dialog.set_response_enabled(response, typed.accepts(&entry.text()))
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
        let path = PathBuf::from("/tmp").join(name);
        Doomed { path, name: name.to_owned(), folder: false, asked: None, leaving: Vec::new() }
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
