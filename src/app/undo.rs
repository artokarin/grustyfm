// SPDX-License-Identifier: GPL-3.0-or-later

//! Undoing a file operation: Ctrl+Z for this session's, a toast's button or the history
//! window's for any one the journal holds.
//!
//! Each kind is undone by the mechanism that did it, run backwards, and checked first — an
//! old operation in particular may find the disk changed since:
//!
//! - a **rename** renames back, unless the new name is gone or the old one taken;
//! - a **new folder** is deleted, only while it is empty;
//! - a **move** is moved back by the move itself ([`AppWindow::move_files_multiple`]), with
//!   its questions about conflicts and its progress window across volumes;
//! - a **copy** loses what it made where nothing stood (`fresh`) — into the wastebasket,
//!   or on a server for good, after asking — and each only while it is as it was made
//!   ([`crate::fingerprint`]): what has been changed since stays, and is said. What it
//!   replaced or merged into stays too, since taking it away would take the rest; and what
//!   it replaced is gone in any case, as it is after Nautilus's undo. Nor is one touched in
//!   whose place a later operation has put something ([`Item::taken_by`]);
//! - a **deletion into the wastebasket** is put back from there ([`crate::trash`]);
//! - a **permanent deletion** cannot be undone, and says so;
//! - a **symbolic link** is deleted while it is still a link;
//! - a **hard link** is deleted only while it is still a second name of the file it was
//!   made to: with that file gone or replaced, the link may be all that is left of the data.
//!
//! **Undoing is an operation as any other**, in the list with its count, a pause and a
//! cancellation, and called there what it does: a deletion undone puts back from the
//! wastebasket, links undone are deleted. It is not journalled itself: it marks the operation
//! undone, in part where only part of it could be. One undo runs at a time — and can be called
//! off: what it waits for may be a server that has stopped answering, and every later Ctrl+Z was
//! refused on its account.

use gtk::prelude::*;
use gtk::{gio, glib};
use libadwaita::Toast;
use libadwaita::prelude::*;
use std::path::{Path, PathBuf};
use tr::tr;

use crate::destination::Arrival;
use crate::gfile;
use crate::journal::{self, Item, Journalled, Kind, Operation};
use crate::links;
use crate::operations;
use crate::progress_dialog::{MultiFileProgressReporter, OperationOutcome, Steps};
use crate::within::{self, Within};

use super::AppWindow;
use super::delete_ops::Doomed;

/// What came of undoing one item: done, or why it was not — `None` where the undo was called off
/// before it was done.
type Answer = Result<(), Option<String>>;

/// A toast with a button that undoes operation `id`.
pub(crate) fn undo_toast(message: &str, id: u64) -> Toast {
    let toast = crate::ui::toast(message);
    toast.set_button_label(Some(&tr!("Undo")));
    toast.set_action_name(Some("app.undo-operation"));
    toast.set_action_target_value(Some(&id.to_variant()));
    toast
}

/// The last component of a title, which is how a message names the thing.
fn name_in(title: &str) -> &str {
    let trimmed = title.trim_end_matches('/');
    trimmed.rsplit_once('/').map_or(trimmed, |(_, name)| name)
}

impl AppWindow {
    /// Ctrl+Z, and the menu's "Undo": the latest operation of this session not yet undone.
    /// One that cannot be undone stops it there — an earlier one is not undone in its place.
    pub(crate) fn undo_latest(&self) {
        match journal::with(|journal| journal.latest_in_session().cloned()) {
            None => self.show_toast(&tr!("Nothing to undo")),
            Some(op) => self.undo(op),
        }
    }

    /// Undoes operation `id`: a toast's button, or the history window's.
    pub(crate) fn undo_operation(&self, id: u64) {
        if let Some(op) = journal::with(|journal| journal.get(id).cloned()) {
            self.undo(op);
        }
    }

    fn undo(&self, op: Operation) {
        if let Some(reason) = op.why_not_undoable() {
            self.show_toast(&reason);
            return;
        }
        // An operation in an administrator's place needs `admin:///` mounted — it is not,
        // in a later session — and polkit's answer still good: asked here, on the main
        // loop, rather than by the first call on the pool.
        let as_admin = op.items.iter().any(|item| {
            [&item.from, &item.to].into_iter().flatten().any(|path| crate::admin::is_admin(path))
        });
        if !as_admin {
            return self.start_undo(op);
        }
        let window = self.clone();
        glib::spawn_future_local(async move {
            match crate::admin::open(Some(window.upcast_ref())).await {
                Ok(()) => window.start_undo(op),
                Err(error) if crate::admin::was_dismissed(&error) => {}
                Err(error) => window
                    .show_toast(&tr!("Could not act as the administrator: {}", error.message())),
            }
        });
    }

    fn start_undo(&self, op: Operation) {
        if !journal::begin_undo(op.id) {
            self.show_toast(&tr!("Another undo is still running"));
            return;
        }
        use operations::Kind as Listed;
        match op.kind {
            Kind::Rename => {
                self.undo_each_item(Listed::Rename, op, rename_back, |_| tr!("Rename undone"))
            }
            Kind::CreateFolder => {
                self.undo_each_item(Listed::Delete, op, remove_new_folder, |_| {
                    tr!("The new folder is removed")
                })
            }
            Kind::Trash => {
                let (began, ended) = (op.began, op.at);
                self.undo_items(
                    Listed::Restore,
                    op,
                    move |items, progress| put_back_all(items, began, ended, progress),
                    |count| {
                        tr!("{n} item put back from the wastebasket"
                            | "{n} items put back from the wastebasket" % count)
                    },
                )
            }
            Kind::Symlink => self.undo_each_item(Listed::Delete, op, remove_symlink, links_removed),
            Kind::HardLink => {
                self.undo_each_item(Listed::Delete, op, remove_hard_link, links_removed)
            }
            Kind::Restore => self.undo_each_item(Listed::Trash, op, trash_again, |count| {
                tr!("{n} item put back into the wastebasket"
                    | "{n} items put back into the wastebasket" % count)
            }),
            Kind::Move => self.undo_move(op),
            Kind::Copy => self.undo_copy(op),
            // Never undoable, so never here.
            Kind::Delete => journal::end_undo(op.id, None),
        }
    }

    /// Undoes each item with `work`: see [`Self::undo_items`].
    fn undo_each_item(
        &self,
        listed_as: operations::Kind,
        op: Operation,
        work: impl Fn(&Item, &gio::Cancellable) -> Result<(), String> + Send + 'static,
        done: fn(usize) -> String,
    ) {
        let each = move |items: &[Item], progress: &MultiFileProgressReporter| {
            undo_one_by_one(items, work, progress)
        };
        self.undo_items(listed_as, op, each, done);
    }

    /// Undoes the items with one piece of work, which answers for each in their order, then
    /// marks the operation undone as far as that went and says how it went.
    ///
    /// An operation in the list, as what it does ([`listed_title`]): each item is a call to its
    /// backend, which may take its time, or never answer. Called off, what it undoes is undone
    /// in part — or not at all, and can be undone yet.
    fn undo_items(
        &self,
        listed_as: operations::Kind,
        op: Operation,
        work: impl FnOnce(&[Item], &MultiFileProgressReporter) -> Vec<Answer> + Send + 'static,
        done: fn(usize) -> String,
    ) {
        let window = self.clone();
        let title = listed_title(op.kind, &op.items);
        let (undoing, items) = (op.id, op.items);
        let count = items.len();
        Self::run_operation(
            listed_as,
            title,
            move |progress| work(&items, progress),
            move |id, _, answers| {
                let undone = answers.iter().filter(|answer| answer.is_ok()).count();
                let called_off = answers.contains(&Err(None));
                let failures: Vec<String> =
                    answers.into_iter().filter_map(|answer| answer.err().flatten()).collect();
                journal::end_undo(undoing, (undone > 0).then_some(undone < count));
                operations::end(
                    id,
                    match failures.first() {
                        Some(error) => OperationOutcome::Failed(error.clone()),
                        None if called_off => OperationOutcome::Cancelled,
                        None => OperationOutcome::Completed,
                    },
                );
                let Some(window) = Self::reporting_window(window.upcast_ref()) else { return };
                window.refresh_both_panels();
                if !failures.is_empty() {
                    window.say_operation_failed(id, &tr!("Undo error"), &failures.join("\n"));
                } else if undone > 0 {
                    window.show_toast(&done(undone));
                }
            },
        );
    }

    /// Moves what was moved back where it came from, through the move itself: each item
    /// into its own folder, under the name it had there.
    ///
    /// A selection is one folder's, but a search's results and the recent files hold many:
    /// everything used to go back into the first item's folder — only what had come from
    /// there, the rest staying where it was while the whole move counted as undone.
    ///
    /// Except what the move poured into a folder that was there ("Merge"): taken back
    /// whole, that folder took what it held before with it — a folder merged from a stick
    /// into Documents went back to the stick with all of Documents. It stays, and is said.
    fn undo_move(&self, op: Operation) {
        let (merged, moved): (Vec<&Item>, Vec<&Item>) =
            op.items.iter().partition(|item| item.merged);
        match merged.as_slice() {
            [] => {}
            [one] => self.show_toast(&tr!(
                "The folder \"{}\" stays where it is: the move merged it into the one that was there",
                one.name()
            )),
            many => self.show_toast(&tr!(
                "{n} folder stays where it is: the move merged it into the one that was there"
                    | "{n} folders stay where they are: the move merged them into the ones that were there"
                    % many.len()
            )),
        }
        if !merged.is_empty() {
            journal::undo_in_part();
        }
        let items: Vec<(PathBuf, Arrival)> = moved
            .into_iter()
            .filter_map(|item| {
                let (from, to) = (item.from.as_deref()?, item.to.as_deref()?);
                Some((to.to_path_buf(), arrival_back(from, to)?))
            })
            .collect();
        if items.is_empty() {
            journal::end_undo(op.id, None);
            return;
        }
        Self::move_each(
            self.upcast_ref::<gtk::ApplicationWindow>(),
            items,
            Journalled::UndoOf(op.id),
            self.transfer_options(super::transfer_dialog::Transfer::Move),
            false,
        );
    }

    /// Takes away the copies that were made where nothing stood — each only while it is as
    /// it was made. What has been changed since is somebody's work: a folder copied to a
    /// server, worked on there for a week, went whole, past the wastebasket, when its copy
    /// was undone from the history.
    ///
    /// Each copy is looked at first, off the main thread — the whole tree of it, which on a
    /// server may take a while, or for ever: a toast says so, with a "Cancel". What has been
    /// changed is kept, and said; what is gone is let be; what nothing was noted of — a copy an
    /// earlier version recorded — is asked about. What the copy replaced or merged into is not
    /// brought back, which is said too, and then the copy is undone only in part.
    fn undo_copy(&self, op: Operation) {
        let stays: Vec<String> = op
            .items
            .iter()
            .filter(|item| !item.fresh)
            .map(|item| name_in(&item.to_title).to_owned())
            .collect();
        let taken: Vec<&str> = op
            .items
            .iter()
            .filter(|item| item.fresh && !item.taken_by.is_empty())
            .map(|item| name_in(&item.to_title))
            .collect();
        if !taken.is_empty() {
            self.say_what_was_taken(&taken);
            journal::undo_in_part();
        }
        let copies: Vec<Made> = op
            .items
            .iter()
            .filter(|item| item.fresh && item.taken_by.is_empty())
            .filter_map(|item| {
                let name = name_in(&item.to_title).to_owned();
                Some(Made { path: item.to.clone()?, name, print: item.made })
            })
            .collect();
        let (window, id) = (self.clone(), op.id);
        self.look_at_copies(copies, move |found| match found {
            Some(found) => window.undo_copy_as_found(id, found, stays),
            // Called off: nothing has been taken away, and it can be undone yet.
            None => journal::end_undo(id, None),
        });
    }

    /// Looks at the `copies`, aside, and hands what became of them to `then` — `None` when that
    /// was called off.
    fn look_at_copies(&self, copies: Vec<Made>, then: impl FnOnce(Option<Vec<Found>>) + 'static) {
        self.look_aside(
            tr!("Checking whether the copies have been changed..."),
            move |cancellable| {
                let look = |Made { path, name, print }| {
                    let since = look_at_copy(&path, print, cancellable);
                    Found { path, name, since }
                };
                copies.into_iter().map(look).collect()
            },
            then,
        );
    }

    /// Looks at `copies` once more, a question about them having been answered, and hands on
    /// those that are what the question was about; what has been changed since is kept, and
    /// said. `then` gets with them whether any had gone meanwhile; or `None` when the look was
    /// called off.
    ///
    /// A question may stand open over somebody's lunch. What was changed on the server
    /// meanwhile went for good with the "Delete" pressed after it.
    pub(super) fn those_still_so(
        &self,
        copies: Vec<Doomed>,
        then: impl FnOnce(Option<(Vec<Doomed>, bool)>) + 'static,
    ) {
        let window = self.clone();
        let copies = copies
            .into_iter()
            .map(|copy| Made { print: copy.print(), path: copy.path, name: copy.name })
            .collect();
        self.look_at_copies(copies, move |found| {
            let Some(found) = found.map(Sorted::from) else { return then(None) };
            window.say_what_is_kept(&found);
            if found.keeps_any() {
                journal::undo_in_part();
            }
            then(Some((found.same, !found.gone.is_empty())));
        });
    }

    /// Says which of the copies are not taken away, and why.
    fn say_what_is_kept(&self, found: &Sorted) {
        match found.changed.as_slice() {
            [] => {}
            [(name, true)] => self.show_toast(&tr!(
                "The folder \"{}\" is kept: something in it has been changed since it was copied",
                name
            )),
            [(name, false)] => self.show_toast(&tr!(
                "The copy \"{}\" is kept: it has been changed since it was made",
                name
            )),
            many => {
                self.show_toast(&tr!("{n} copy is kept: it has been changed since it was made"
                    | "{n} copies are kept: they have been changed since they were made"
                        % many.len()))
            }
        }
        if !found.unreadable.is_empty() {
            let lines: Vec<String> = found
                .unreadable
                .iter()
                .map(|(name, error)| {
                    tr!(
                        "\"{}\" is kept: whether it has been changed since it was copied could not be checked: {}",
                        name,
                        error
                    )
                })
                .collect();
            Self::show_error_dialog(
                self.upcast_ref::<gtk::ApplicationWindow>(),
                &tr!("Undo error"),
                &lines.join("\n"),
            );
        }
    }

    /// Goes on with undoing copy `id` once its copies have been looked at; `stays` are the names
    /// of what it replaced or merged into.
    fn undo_copy_as_found(&self, id: u64, found: Vec<Found>, stays: Vec<String>) {
        let found = Sorted::from(found);
        self.say_what_is_kept(&found);
        let kept = found.keeps_any();
        let Sorted { mut same, unknown, gone, .. } = found;

        if same.is_empty() && unknown.is_empty() {
            // Nothing to take away. Undone, if what is gone is all there was left of it.
            match gone.as_slice() {
                [] => {}
                [name] if !kept => self.show_toast(&tr!(
                    "The copy \"{}\" is not there any more, so there is nothing to take away",
                    name
                )),
                _ if !kept => self.show_toast(&tr!(
                    "The copies are not there any more, so there is nothing to take away"
                )),
                _ => {}
            }
            if !gone.is_empty() {
                self.say_what_stays(&stays);
            }
            journal::end_undo(id, (!gone.is_empty()).then_some(kept || !stays.is_empty()));
            return;
        }
        if kept || !stays.is_empty() {
            journal::undo_in_part();
        }

        let on_server =
            same.iter().chain(&unknown).any(|copy| crate::remote::deletes_permanently(&copy.path));
        if unknown.is_empty() && !on_server {
            self.say_what_stays(&stays);
            return self.take_copies_away(id, same, false);
        }

        // Asked once: about what nothing is known of, and on a server about going past the
        // wastebasket, which there is none of there.
        let body = match (unknown.is_empty(), on_server) {
            (false, false) => tr!(
                "Whether the copies have been changed since they were made is not known: nothing was noted of them then. They will be moved to the wastebasket."
            ),
            (false, true) => tr!(
                "Whether the copies have been changed since they were made is not known: nothing was noted of them then. They are on a server and will be deleted permanently, without going to the wastebasket."
            ),
            (true, _) => tr!(
                "The copies are on a server and will be deleted permanently, without going to the wastebasket."
            ),
        };
        let doomed: Vec<Doomed> = same.iter().chain(&unknown).cloned().collect();
        let for_good = on_server.then_some(doomed.as_slice());
        let window = self.clone();
        Self::ask_to_undo_copy(self.upcast_ref(), &body, for_good, move |yes| {
            if !yes {
                journal::end_undo(id, None);
                return;
            }
            same.extend(unknown);
            let then = window.clone();
            window.those_still_so(same, move |still| match still {
                Some((same, _)) if !same.is_empty() => {
                    then.say_what_stays(&stays);
                    then.take_copies_away(id, same, on_server);
                }
                Some((_, true)) => journal::end_undo(id, Some(false)),
                // Every one was changed while the question stood, or the look was called off.
                Some((_, false)) | None => journal::end_undo(id, None),
            });
        });
    }

    /// Says that the copies of these names are not touched, their places having been taken since.
    fn say_what_was_taken(&self, names: &[&str]) {
        match names {
            [name] => self.show_toast(&taken_since(name)),
            many => self.show_toast(&tr!(
                "{n} item stays as it is: another operation has put something in its place since"
                    | "{n} items stay as they are: other operations have put something in their places since"
                    % many.len()
            )),
        }
    }

    /// Says that undoing the copy leaves the items of these names as they are.
    fn say_what_stays(&self, names: &[String]) {
        match names {
            [] => {}
            [name] => self.show_toast(&tr!(
                "\"{}\" stays as it is: the copy replaced what was there, or merged into it",
                name
            )),
            many => self.show_toast(&tr!(
                "{n} item stays as it is: the copy replaced what was there, or merged into it"
                    | "{n} items stay as they are: the copy replaced what was there, or merged into it"
                    % many.len()
            )),
        }
    }

    /// Asks whether to take the copies away, and gives `answer` the yes or the no. `for_good`
    /// are those that will go past the wastebasket, asked about as any deletion of that kind:
    /// the setting that has a name typed before one was passed by here.
    pub(super) fn ask_to_undo_copy(
        parent: &gtk::ApplicationWindow,
        body: &str,
        for_good: Option<&[Doomed]>,
        answer: impl FnOnce(bool) + 'static,
    ) {
        let dialog = crate::ui::question(&tr!("Undo the copy?"), body);
        let take = if for_good.is_some() { tr!("Delete") } else { tr!("Move to Wastebasket") };
        dialog.add_responses(&[("cancel", &tr!("Cancel")), ("take", &take)]);
        dialog.set_response_appearance("take", libadwaita::ResponseAppearance::Destructive);
        // Enter cancels: what goes may be somebody's work, or go for good.
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        if let Some(doomed) = for_good {
            Self::show_what_goes_for_good(parent, &dialog, doomed, "take");
        }
        dialog.choose(Some(parent), gio::Cancellable::NONE, move |response| {
            answer(response == "take");
        });
    }

    /// Takes the copies away: into the wastebasket, or on a server — asked already — for good.
    /// Where the wastebasket turns out to refuse them, there being none, it asks then.
    fn take_copies_away(&self, id: u64, copies: Vec<Doomed>, on_server: bool) {
        let panel = self.panel_showing(copies.first().and_then(|copy| copy.path.parent()));
        let window = self.clone().upcast::<gtk::ApplicationWindow>();
        if on_server {
            Self::delete_permanently(
                copies,
                super::delete_ops::Why::NoWastebasket,
                &panel,
                &window,
                Journalled::UndoOf(id),
            );
        } else {
            Self::move_to_wastebasket(copies, &panel, &window, Journalled::UndoOf(id));
        }
    }

    fn refresh_both_panels(&self) {
        let (active, other) = self.panels();
        active.refresh();
        other.refresh();
    }
}

/// What the operations' list calls undoing `items` of an operation of `kind`: by what it does
/// to them, as it calls the same done by the user. F2 renames one thing at a time.
fn listed_title(kind: Kind, items: &[Item]) -> String {
    // What there is now, not what it was made of: a link undone is not the file it leads to.
    let now = items.first().map(|item| name_in(&item.to_title)).unwrap_or_default();
    let names: Vec<String> = items.iter().map(Item::name).collect();
    match (kind, names.as_slice()) {
        (Kind::Rename, [before, ..]) => tr!("Renaming \"{}\" back to \"{}\"", now, before),
        (Kind::Symlink | Kind::HardLink, [_]) => tr!("Deleting the link \"{}\"", now),
        (Kind::Symlink | Kind::HardLink, many) => {
            tr!("Deleting {n} link" | "Deleting {n} links" % many.len())
        }
        (Kind::Trash, [name]) => tr!("Restoring \"{}\"", name),
        (Kind::Trash, many) => tr!("Restoring {n} item" | "Restoring {n} items" % many.len()),
        (Kind::Restore, names) => super::delete_ops::trashing_title(names),
        (_, names) => super::delete_ops::deleting_title(names),
    }
}

/// Undoes the items with `work` until it is called off: the rest are left as they are.
fn undo_one_by_one(
    items: &[Item],
    work: impl Fn(&Item, &gio::Cancellable) -> Result<(), String>,
    progress: &MultiFileProgressReporter,
) -> Vec<Answer> {
    let mut steps = Steps::new(progress, items.len());
    let undo = |item| {
        if !steps.go_on() {
            return Err(None);
        }
        // What fails once it is called off fails for that, whatever it says.
        work(item, &progress.cancellable)
            .map_err(|why| (!progress.is_cancelled()).then_some(why))?;
        steps.done();
        Ok(())
    };
    items.iter().map(undo).collect()
}

/// What became of a copy since it was made.
#[derive(Debug, PartialEq)]
enum Since {
    /// As it was made, which is this: taken away.
    Same(u64),
    /// Changed since: kept. Whether it is a folder, for what is said.
    Changed { folder: bool },
    /// Not there any more: nothing to take away.
    Gone,
    /// There, and nothing was noted of what it was like: asked about, as it is now.
    Unknown(u64),
    /// Could not be looked at: kept, and the error said.
    Unreadable(String),
}

/// One copy to be looked at, and what it was like when it was made, or was last looked at.
struct Made {
    path: PathBuf,
    name: String,
    print: Option<u64>,
}

/// One copy, looked at.
struct Found {
    path: PathBuf,
    name: String,
    since: Since,
}

/// The copies looked at, by what became of them.
#[derive(Default)]
struct Sorted {
    same: Vec<Doomed>,
    unknown: Vec<Doomed>,
    /// The name of each, and whether it is a folder.
    changed: Vec<(String, bool)>,
    /// The name of each, and the error.
    unreadable: Vec<(String, String)>,
    gone: Vec<String>,
}

impl From<Vec<Found>> for Sorted {
    fn from(found: Vec<Found>) -> Self {
        let mut sorted = Self::default();
        for Found { path, name, since } in found {
            match since {
                Since::Same(print) => sorted.same.push(Doomed::copy(path, name, print)),
                Since::Unknown(print) => sorted.unknown.push(Doomed::copy(path, name, print)),
                Since::Changed { folder } => sorted.changed.push((name, folder)),
                Since::Unreadable(error) => sorted.unreadable.push((name, error)),
                Since::Gone => sorted.gone.push(name),
            }
        }
        sorted
    }
}

impl Sorted {
    /// Whether any is there and stays there.
    fn keeps_any(&self) -> bool {
        !self.changed.is_empty() || !self.unreadable.is_empty()
    }
}

/// What became of the copy at `path` that was `made` like that. Blocking: the whole tree.
fn look_at_copy(path: &Path, made: Option<u64>, cancellable: &gio::Cancellable) -> Since {
    match crate::fingerprint::of(path, cancellable) {
        Ok(print) if made.is_none() => Since::Unknown(print.value),
        Ok(print) if made == Some(print.value) => Since::Same(print.value),
        Ok(print) => Since::Changed { folder: print.folder },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Since::Gone,
        Err(error) => Since::Unreadable(error.to_string()),
    }
}

/// Where undoing a move takes what went to `to`: into the folder `from` is in, under
/// `from`'s name where the move gave it another — F6 to a path ending in a new name. It
/// used to come back under the new one.
///
/// Not where a path ends in an object's id ([`crate::remote::names_by_id`], Google Drive):
/// there the last components differ with no rename at all, and an id is no name to give —
/// the copy engine would make it the title. There it comes back under the name it has.
fn arrival_back(from: &Path, to: &Path) -> Option<Arrival> {
    let folder = from.parent()?.to_path_buf();
    let renamed = from.file_name() != to.file_name()
        && !crate::remote::names_by_id(from)
        && !crate::remote::names_by_id(to);
    let rename = renamed.then(|| from.file_name().map(ToOwned::to_owned)).flatten();
    Some(Arrival { folder, rename })
}

/// How a rename is taken back.
#[derive(Debug, PartialEq)]
enum WayBack<'a> {
    /// To the path it had: a name in a folder, as on every disk of this machine.
    Path { now: &'a Path, before: &'a Path },
    /// To the title it had, at the path it still has. On Google Drive a path is made of
    /// ids ([`crate::remote::names_by_id`]) and F2 changes the title alone, so the path
    /// before and after is one — and renaming back by the path found "something in its
    /// place already", every time: itself.
    Title { at: &'a Path, now: &'a str, before: &'a str },
}

/// What [`rename_back`] does, decided by the journal alone: a rename that kept its path
/// changed only a title.
fn way_back(item: &Item) -> Option<WayBack<'_>> {
    let (Some(old), Some(new)) = (&item.from, &item.to) else { return None };
    Some(if old == new {
        WayBack::Title { at: new, now: name_in(&item.to_title), before: name_in(&item.from_title) }
    } else {
        WayBack::Path { now: new, before: old }
    })
}

fn taken_since(name: &str) -> String {
    tr!("\"{}\" stays as it is: another operation has put something in its place since", name)
}

fn not_there(name: &str) -> String {
    tr!("\"{}\" is not there any more", name)
}

/// What is at `path`, called `name`; or why there is nothing to undo there. A place that did
/// not answer is not one where nothing is: it says so itself.
fn at(path: &Path, name: &str, cancellable: &gio::Cancellable) -> Result<gfile::Info, String> {
    gfile::query(path, false, cancellable).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => not_there(name),
        _ => error.to_string(),
    })
}

/// Renames back. Blocking.
fn rename_back(item: &Item, cancellable: &gio::Cancellable) -> Result<(), String> {
    match way_back(item) {
        None => Err(tr!("Nothing is known of where \"{}\" went", item.name())),
        Some(WayBack::Path { now, before }) => {
            at(now, name_in(&item.to_title), cancellable)?;
            match gfile::query(before, false, cancellable) {
                // On a disk that does not tell case apart, the old name finds the file itself.
                Ok(_) if gfile::one_entry(now, before, cancellable) => {}
                Ok(_) => {
                    return Err(tr!(
                        "Something called \"{}\" is in its place already",
                        item.name()
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
            gfile::rename_to(now, before, cancellable).map_err(|error| error.to_string())
        }
        Some(WayBack::Title { at, now, before }) => {
            // Under the title it was given, or what bears it is no longer what was renamed:
            // renamed again since, and taking that back would undo the later rename.
            let titled = gfile::info(at, true, "standard::display-name", cancellable)
                .is_ok_and(|info| info.display_name() == now);
            if !titled {
                return Err(not_there(name_in(&item.to_title)));
            }
            gfile::rename_in_place(at, before, cancellable).map_err(|error| error.to_string())
        }
    }
}

/// Deletes a folder the operation created — only while it is a folder, and empty. Blocking.
///
/// `g_file_delete` deletes a file as readily as an empty folder, and for good: undoing an
/// old "New folder" took away a file that had come to stand under its name since.
fn remove_new_folder(item: &Item, cancellable: &gio::Cancellable) -> Result<(), String> {
    let Some(folder) = &item.to else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    let name = name_in(&item.to_title);
    let is_folder = |now: &gfile::Info| now.kind == gfile::Kind::Dir;
    delete_only(folder, is_folder, cancellable).map_err(|error| match error.kind() {
        std::io::ErrorKind::DirectoryNotEmpty => {
            tr!("The folder \"{}\" is not empty any more", name)
        }
        std::io::ErrorKind::NotFound => not_there(name),
        _ if within::is_another(&error) => tr!("\"{}\" is not a folder any more", name),
        _ => error.to_string(),
    })
}

/// Deletes what is at `path` if it `is_it`, looked at right before: what an undo made sure of a
/// moment ago may be something else by now ([`Within::delete`]). Blocking.
fn delete_only(
    path: &Path,
    is_it: impl FnOnce(&gfile::Info) -> bool + Send + 'static,
    cancellable: &gio::Cancellable,
) -> std::io::Result<()> {
    Within::around(path, cancellable)?.delete(path, is_it, cancellable)
}

fn links_removed(count: usize) -> String {
    tr!("{n} link removed" | "{n} links removed" % count)
}

/// Deletes a symbolic link the operation made — while it is still a link, and leads where
/// the one made did. Blocking.
///
/// Any link of the name went: one somebody had put in its place since, leading elsewhere,
/// was deleted with what it held. What it holds is compared with what a link made to the
/// same file would hold, absolute or relative — which the journal does not keep.
fn remove_symlink(item: &Item, cancellable: &gio::Cancellable) -> Result<(), String> {
    let (Some(target), Some(link)) = (&item.from, &item.to) else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    let name = name_in(&item.to_title);
    let info = at(link, name, cancellable)?;
    if info.kind != gfile::Kind::Symlink {
        return Err(tr!("\"{}\" is not a link any more", name));
    }
    let folder = link.parent().unwrap_or(Path::new("/"));
    let folders = links::Folders::default();
    let made = [false, true]
        .into_iter()
        .map(|relative| links::link_text(folder, target, relative, &folders, cancellable))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    let is_made = move |now: &gfile::Info| {
        now.symlink_target.as_ref().is_some_and(|holds| made.contains(holds))
    };
    delete_only(link, is_made, cancellable).map_err(|error| {
        if within::is_another(&error) {
            tr!("The link \"{}\" is kept: it leads elsewhere than the one that was made", name)
        } else {
            error.to_string()
        }
    })
}

/// Deletes a hard link the operation made — only while the file it was made to is still
/// there and still the same file, so that the data keeps a name. Blocking.
///
/// The file itself is to be in its place, and the data to have another name than the link's. The
/// number alone, asked about through links, said yes of a link to the hard link that had come in
/// the place of the original, or in the place of its folder: the data had one name left then, and
/// it was deleted.
fn remove_hard_link(item: &Item, cancellable: &gio::Cancellable) -> Result<(), String> {
    let (Some(original), Some(link)) = (&item.from, &item.to) else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    let name = name_in(&item.to_title);
    at(link, name, cancellable)?;
    let first = gfile::query(original, false, cancellable).ok();
    let first = first.filter(|info| info.kind == gfile::Kind::File).and_then(|info| info.file_id);
    let is_second_name = move |now: &gfile::Info| {
        first.is_some() && now.file_id == first && now.names.is_some_and(|names| names > 1)
    };
    delete_only(link, is_second_name, cancellable).map_err(|error| {
        if within::is_another(&error) {
            tr!(
                "The link \"{}\" is kept: the original file was deleted or replaced, and the data may be left only in this link",
                name
            )
        } else {
            error.to_string()
        }
    })
}

/// Puts what was restored back into the wastebasket. Blocking.
fn trash_again(item: &Item, cancellable: &gio::Cancellable) -> Result<(), String> {
    let Some(restored) = &item.to else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    let name = name_in(&item.to_title);
    if !item.taken_by.is_empty() {
        return Err(taken_since(name));
    }
    at(restored, name, cancellable)?;
    if let Some(disk) = crate::mounts::inside([restored.as_path()]).concat().first() {
        return Err(within::another_disk_at(disk).to_string());
    }
    gfile::trash(restored, cancellable).map_err(|error| error.to_string())
}

/// Puts back what F8 put into the wastebasket between `began` and `ended`, each where it
/// was: the wastebasket read once for all of them ([`crate::trash::restore_all`]). Blocking.
fn put_back_all(
    items: &[Item],
    began: i64,
    ended: i64,
    progress: &MultiFileProgressReporter,
) -> Vec<Answer> {
    let known: Vec<(usize, PathBuf)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| Some((index, item.from.clone()?)))
        .collect();
    let originals: Vec<PathBuf> = known.iter().map(|(_, original)| original.clone()).collect();
    let mut answers = crate::trash::restore_all(&originals, began, ended, progress).into_iter();
    let mut results: Vec<Answer> = items
        .iter()
        .map(|item| Err(Some(tr!("Nothing is known of where \"{}\" was", item.name()))))
        .collect();
    for (index, _) in &known {
        if let Some(answer) = answers.next() {
            results[*index] = match answer {
                Some(back) => back.map_err(|error| Some(error.message(&items[*index].name()))),
                None => Err(None),
            };
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(from: &Path, to: &Path) -> Item {
        Item::new(Some(from), Some(to), false)
    }

    /// What was put back from the wastebasket does not go there again once another operation has put
    /// something in its place: that would go for it.
    #[test]
    fn what_was_restored_is_left_alone_once_its_place_was_taken() {
        let tmp = tempfile::TempDir::new().unwrap();
        let place = tmp.path().join("a.txt");
        std::fs::write(&place, "moved here since").unwrap();
        let item = Item { taken_by: vec![7], ..made(Path::new("/trash/a.txt"), &place) };
        let said = trash_again(&item, &gfile::never()).unwrap_err();
        assert!(said.contains("a.txt"), "{said}");
        assert_eq!(std::fs::read_to_string(&place).unwrap(), "moved here since");
    }

    #[test]
    fn a_symbolic_link_is_removed_while_it_is_one() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = tmp.path().join("a.txt");
        let link = tmp.path().join("link");
        std::fs::write(&target, "data").unwrap();

        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(remove_symlink(&made(&target, &link), &gfile::never()), Ok(()));
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(target.exists());

        // Put back as a file by someone since: not ours to delete.
        std::fs::write(&link, "other").unwrap();
        assert!(remove_symlink(&made(&target, &link), &gfile::never()).is_err());
        assert!(link.exists());
    }

    /// A link of the name that leads elsewhere is somebody's since, and stays; one made
    /// relative is the one made.
    #[test]
    fn a_symbolic_link_is_removed_only_while_it_leads_where_it_did() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = tmp.path().join("a.txt");
        std::fs::write(&target, "data").unwrap();
        let folder = tmp.path().join("links");
        std::fs::create_dir(&folder).unwrap();
        let link = folder.join("a.txt");

        links::make(
            links::LinkKind::Symbolic,
            &target,
            &link,
            true,
            &links::Folders::default(),
            &gfile::never(),
        )
        .unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("../a.txt"));
        assert_eq!(remove_symlink(&made(&target, &link), &gfile::never()), Ok(()));

        std::os::unix::fs::symlink("/elsewhere", &link).unwrap();
        assert!(remove_symlink(&made(&target, &link), &gfile::never()).is_err());
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("/elsewhere"));
    }

    /// A move is undone into the folder each item came from, under the name it had there —
    /// except where a path ends in an id, which is no name to give back.
    #[test]
    fn a_move_goes_back_into_its_folder_under_its_name_there() {
        let back = |from: &str, to: &str| arrival_back(Path::new(from), Path::new(to)).unwrap();
        assert_eq!(back("/a/x.txt", "/b/x.txt"), Arrival::into("/a"));
        assert_eq!(
            back("/a/x.txt", "/b/y.txt"),
            Arrival { folder: PathBuf::from("/a"), rename: Some("x.txt".into()) }
        );
        assert_eq!(arrival_back(Path::new("/"), Path::new("/b/x")), None);

        let gvfs = crate::remote::gvfs_root();
        let drive = gvfs.join("google-drive:host=example.com,user=someone/0AbC");
        assert_eq!(
            arrival_back(&drive.join("1AbC"), Path::new("/b/Report.pdf")),
            Some(Arrival::into(drive))
        );
    }

    /// What stands under a new folder's name when its making is undone: only the folder
    /// itself goes, and only empty — a file or a link put there since stays as it is.
    #[test]
    fn a_new_folder_is_removed_only_while_it_is_an_empty_folder() {
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = tmp.path().join("new");
        let made = Item::new(None, Some(&folder), false);

        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), "data").unwrap();
        assert!(remove_new_folder(&made, &gfile::never()).is_err());
        assert!(folder.join("a.txt").exists());

        std::fs::remove_file(folder.join("a.txt")).unwrap();
        assert_eq!(remove_new_folder(&made, &gfile::never()), Ok(()));
        assert!(std::fs::symlink_metadata(&folder).is_err());

        std::fs::write(&folder, "somebody's file").unwrap();
        assert!(remove_new_folder(&made, &gfile::never()).is_err());
        assert_eq!(std::fs::read_to_string(&folder).unwrap(), "somebody's file");

        std::fs::remove_file(&folder).unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
        assert!(remove_new_folder(&made, &gfile::never()).is_err());
        assert!(std::fs::symlink_metadata(&folder).unwrap().file_type().is_symlink());
        assert!(elsewhere.is_dir());
    }

    /// A rename that kept its path changed a title — Google Drive's F2 — and goes back to
    /// the title it had; any other goes back to the path. Renaming back by the path found
    /// the file itself in its own place, and every undo of F2 on Drive failed.
    #[test]
    fn a_rename_goes_back_by_its_path_or_where_the_path_stayed_by_its_title() {
        let drive = Path::new("/run/user/1000/gvfs/google-drive:host=x/0AbC/1AbC");
        let titled = Item {
            from_title: "google-drive://x/My Drive/report".to_owned(),
            to_title: "google-drive://x/My Drive/summary".to_owned(),
            ..made(drive, drive)
        };
        assert_eq!(
            way_back(&titled),
            Some(WayBack::Title { at: drive, now: "summary", before: "report" })
        );

        let (old, new) = (Path::new("/home/u/report"), Path::new("/home/u/summary"));
        assert_eq!(way_back(&made(old, new)), Some(WayBack::Path { now: new, before: old }));
        assert_eq!(way_back(&Item::new(Some(old), None, false)), None);
    }

    #[test]
    fn a_rename_is_taken_back_on_the_disk() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (old, new) = (tmp.path().join("report "), tmp.path().join("summary"));
        std::fs::write(&new, "data").unwrap();
        assert_eq!(rename_back(&made(&old, &new), &gfile::never()), Ok(()));
        assert!(old.exists() && !new.exists());

        // Taken since: nothing is renamed over it.
        std::fs::write(&new, "other").unwrap();
        assert!(rename_back(&made(&old, &new), &gfile::never()).is_err());
        assert!(new.exists());
    }

    /// On a disk that does not tell the case of letters: see `casefold_probe` in
    /// [`crate::copy_manager`], which this is run with.
    #[test]
    #[ignore]
    fn casefold_probe_of_undoing_a_rename() {
        let base = PathBuf::from(std::env::var("GRUSTYFM_CASEFOLD_DIR").unwrap()).join("undo");
        std::fs::create_dir(&base).unwrap();
        std::fs::write(base.join("Report"), "data").unwrap();
        let (old, new) = (base.join("report"), base.join("Report"));

        assert_eq!(rename_back(&made(&old, &new), &gfile::never()), Ok(()));

        let names: Vec<_> = std::fs::read_dir(&base).unwrap().flatten().collect();
        assert_eq!(names.iter().map(|entry| entry.file_name()).collect::<Vec<_>>(), ["report"]);
    }

    #[test]
    fn a_hard_link_is_removed_only_while_the_file_keeps_a_name() {
        let tmp = tempfile::TempDir::new().unwrap();
        let original = tmp.path().join("a.txt");
        let link = tmp.path().join("b.txt");
        std::fs::write(&original, "data").unwrap();

        std::fs::hard_link(&original, &link).unwrap();
        assert_eq!(remove_hard_link(&made(&original, &link), &gfile::never()), Ok(()));
        assert!(!link.exists());
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "data");

        // The original gone, the link is the data's last name.
        std::fs::hard_link(&original, &link).unwrap();
        std::fs::remove_file(&original).unwrap();
        assert!(remove_hard_link(&made(&original, &link), &gfile::never()).is_err());
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "data");

        // Another file under the original's name is no second name either.
        std::fs::write(&original, "new").unwrap();
        assert!(remove_hard_link(&made(&original, &link), &gfile::never()).is_err());
        assert!(link.exists());
    }

    /// A link to the hard link, come in the place of the original or of the folder it was in, reads
    /// as the same file: undone, the data lost its last name.
    #[test]
    fn a_hard_link_with_the_datas_last_name_stays_whatever_leads_to_it() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().unwrap();
        let (was_in, is_in) = (tmp.path().join("was"), tmp.path().join("is"));
        std::fs::create_dir_all(&was_in).unwrap();
        std::fs::create_dir_all(&is_in).unwrap();
        let (original, link) = (was_in.join("a.txt"), is_in.join("a.txt"));
        std::fs::write(&original, "data").unwrap();
        std::fs::hard_link(&original, &link).unwrap();
        let undo = || remove_hard_link(&made(&original, &link), &gfile::never());

        std::fs::remove_file(&original).unwrap();
        symlink(&link, &original).unwrap();
        assert!(undo().is_err());
        // Nor with a third name somewhere: what is in the original's place leads to nothing then.
        std::fs::hard_link(&link, tmp.path().join("third")).unwrap();
        assert!(undo().is_err());
        std::fs::remove_file(tmp.path().join("third")).unwrap();

        std::fs::remove_dir_all(&was_in).unwrap();
        symlink(&is_in, &was_in).unwrap();
        assert!(undo().is_err());
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "data");
    }

    /// Called off in the middle, an undo leaves the rest as they were, and says nothing of
    /// them: that nobody waited for an answer is no failure to tell of.
    #[test]
    fn an_undo_called_off_leaves_the_rest() {
        let items: Vec<Item> =
            ["a", "b", "c", "d"].map(|name| made(Path::new("/from"), Path::new(name))).to_vec();
        let progress = MultiFileProgressReporter::new();
        let undone = std::cell::RefCell::new(Vec::new());
        let answers = undo_one_by_one(
            &items,
            |item, _| match item.to_title.as_str() {
                "a" => Err("in its place already".to_owned()),
                "c" => {
                    progress.cancel();
                    Err("Operation was cancelled".to_owned())
                }
                name => {
                    undone.borrow_mut().push(name.to_owned());
                    Ok(())
                }
            },
            &progress,
        );
        assert_eq!(undone.into_inner(), ["b"]);
        let failed = Err(Some("in its place already".to_owned()));
        assert_eq!(answers, [failed, Ok(()), Err(None), Err(None)]);
    }

    /// The operations' list says of an undoing what it does. A link undone is called after itself:
    /// "Deleting "a.txt"", after the file it was made to, read as that file going.
    #[test]
    fn an_undoing_is_called_what_it_does() {
        let link = made(Path::new("/files/a.txt"), Path::new("/links/to a"));
        for kind in [Kind::Symlink, Kind::HardLink] {
            assert_eq!(
                listed_title(kind, std::slice::from_ref(&link)),
                "Deleting the link \"to a\""
            );
        }
        assert_eq!(listed_title(Kind::Symlink, &[link.clone(), link]), "Deleting 2 links");
        let renamed = made(Path::new("/files/a.txt"), Path::new("/files/b.txt"));
        assert_eq!(listed_title(Kind::Rename, &[renamed]), "Renaming \"b.txt\" back to \"a.txt\"");
        let trashed = Item::new(Some(Path::new("/files/a.txt")), None, false);
        assert_eq!(listed_title(Kind::Trash, &[trashed]), "Restoring \"a.txt\"");
        let folder = Item::new(None, Some(Path::new("/files/New")), true);
        assert_eq!(listed_title(Kind::CreateFolder, &[folder]), "Deleting \"New\"");
    }

    /// A copy is taken away only as it was made: one changed since — deep inside, or by
    /// a file added — is kept; one gone is let be; one nothing was noted of is asked about.
    #[test]
    fn a_copy_is_looked_at_before_it_is_taken_away() {
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = tmp.path().join("Project");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        std::fs::write(folder.join("src/main.rs"), "fn main() {}").unwrap();
        let file = tmp.path().join("report.txt");
        std::fs::write(&file, "report").unwrap();
        let made =
            |path: &Path| Some(crate::fingerprint::of(path, &crate::gfile::never()).unwrap().value);
        let (folder_made, file_made) = (made(&folder), made(&file));

        let same = |made: Option<u64>| Since::Same(made.unwrap());
        assert_eq!(look_at_copy(&folder, folder_made, &gfile::never()), same(folder_made));
        assert_eq!(look_at_copy(&file, file_made, &gfile::never()), same(file_made));
        // Asked about as it is now, and looked at by that once the question is answered.
        let shown = look_at_copy(&file, None, &gfile::never());
        assert_eq!(shown, Since::Unknown(file_made.unwrap()));
        let found = Found { path: file.clone(), name: "report.txt".to_owned(), since: shown };
        assert_eq!(Sorted::from(vec![found]).unknown[0].print(), file_made);

        std::fs::write(folder.join("src/main.rs"), "fn main() { work(); }").unwrap();
        assert_eq!(
            look_at_copy(&folder, folder_made, &gfile::never()),
            Since::Changed { folder: true }
        );
        std::fs::write(&file, "edited").unwrap();
        assert_eq!(
            look_at_copy(&file, file_made, &gfile::never()),
            Since::Changed { folder: false }
        );

        std::fs::remove_file(&file).unwrap();
        assert_eq!(look_at_copy(&file, file_made, &gfile::never()), Since::Gone);
        assert_eq!(look_at_copy(&file, None, &gfile::never()), Since::Gone);
    }
}
