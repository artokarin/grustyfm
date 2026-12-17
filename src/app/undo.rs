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
//!   or on a server for good, after asking. What it replaced or merged into stays, since
//!   taking it away would take the rest; and what it replaced is gone in any case, as it
//!   is after Nautilus's undo;
//! - a **deletion into the wastebasket** is put back from there ([`crate::trash`]);
//! - a **permanent deletion** cannot be undone, and says so;
//! - a **symbolic link** is deleted while it is still a link;
//! - a **hard link** is deleted only while it is still a second name of the file it was
//!   made to: with that file gone or replaced, the link may be all that is left of the data.
//!
//! Undoing is not journalled itself: it marks the operation undone, in part where only part
//! of it could be. One undo runs at a time.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use libadwaita::Toast;
use libadwaita::prelude::*;
use std::path::{Path, PathBuf};
use tr::tr;

use crate::destination::Arrival;
use crate::journal::{self, Item, Journalled, Kind, Operation};

use super::AppWindow;

/// A toast with a button that undoes operation `id`.
pub(crate) fn undo_toast(message: &str, id: u64) -> Toast {
    Toast::builder()
        .title(message)
        .button_label(tr!("Undo"))
        .action_name("app.undo-operation")
        .action_target(&id.to_variant())
        .build()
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
        match op.kind {
            Kind::Rename => self.undo_each_item(op, rename_back, |_| tr!("Rename undone")),
            Kind::CreateFolder => {
                self.undo_each_item(op, remove_new_folder, |_| tr!("The new folder is removed"))
            }
            Kind::Trash => {
                let (began, ended) = (op.began, op.at);
                self.undo_each_item(
                    op,
                    move |item| put_back(item, began, ended),
                    |count| {
                        tr!("{n} item put back from the wastebasket"
                            | "{n} items put back from the wastebasket" % count)
                    },
                )
            }
            Kind::Symlink => self.undo_each_item(op, remove_symlink, links_removed),
            Kind::HardLink => self.undo_each_item(op, remove_hard_link, links_removed),
            Kind::Restore => self.undo_each_item(op, trash_again, |count| {
                tr!("{n} item put back into the wastebasket"
                    | "{n} items put back into the wastebasket" % count)
            }),
            Kind::Move => self.undo_move(op),
            Kind::Copy => self.undo_copy(op),
            // Never undoable, so never here.
            Kind::Delete => journal::end_undo(op.id, None),
        }
    }

    /// Undoes each item with `work`, on a thread of its own, then marks the operation undone
    /// as far as that went and says how it went.
    ///
    /// Not on the shared pool: each item is a call to its backend, and a server that stops
    /// answering would hold a thread that reading a folder needs.
    fn undo_each_item(
        &self,
        op: Operation,
        work: impl Fn(&Item) -> Result<(), String> + Send + 'static,
        done: fn(usize) -> String,
    ) {
        let window = glib::thread_guard::ThreadGuard::new(self.clone());
        crate::thread_pool::spawn_own("undo", move || {
            let failures: Vec<String> =
                op.items.iter().filter_map(|item| work(item).err()).collect();
            glib::idle_add_once(move || {
                let window = window.into_inner();
                let undone = op.items.len() - failures.len();
                journal::end_undo(op.id, (undone > 0).then_some(!failures.is_empty()));
                window.refresh_both_panels();
                if failures.is_empty() {
                    window.show_toast(&done(undone));
                } else {
                    Self::show_error_dialog(
                        window.upcast_ref::<gtk::ApplicationWindow>(),
                        &tr!("Undo error"),
                        &failures.join("\n"),
                    );
                }
            });
        });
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
        );
    }

    /// Takes away the copies that were made where nothing stood.
    fn undo_copy(&self, op: Operation) {
        let copies: Vec<PathBuf> =
            op.items.iter().filter(|item| item.fresh).filter_map(|item| item.to.clone()).collect();
        let panel = self.panel_showing(copies.first().and_then(|copy| copy.parent()));
        let window = self.clone().upcast::<gtk::ApplicationWindow>();
        let overlay = self.imp().toast_overlay.get();
        let id = op.id;

        if !copies.iter().any(|copy| crate::remote::deletes_permanently(copy)) {
            let copies = copies.into_iter().map(super::delete_ops::Doomed::at).collect();
            Self::move_to_wastebasket(copies, panel, window, overlay, Journalled::UndoOf(id));
            return;
        }

        // There is no wastebasket on a server: ask first, as F8 does.
        let dialog = libadwaita::AlertDialog::new(
            Some(&tr!("Undo the copy?")),
            Some(&tr!(
                "The copies are on a server and will be deleted permanently, without going to the wastebasket."
            )),
        );
        dialog.add_responses(&[("cancel", &tr!("Cancel")), ("delete", &tr!("Delete"))]);
        dialog.set_response_appearance("delete", libadwaita::ResponseAppearance::Destructive);
        // Enter cancels: the copies go for good, as Shift+F8's do.
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.choose(Some(&window.clone()), gio::Cancellable::NONE, move |answer| {
            if answer != "delete" {
                journal::end_undo(id, None);
                return;
            }
            let copies = copies.into_iter().map(super::delete_ops::Doomed::at).collect();
            Self::delete_permanently(
                copies,
                super::delete_ops::Why::NoWastebasket,
                &panel,
                &window,
                Journalled::UndoOf(id),
            );
        });
    }

    fn refresh_both_panels(&self) {
        let (active, other) = self.panels();
        active.refresh();
        other.refresh();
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

/// Renames back. Blocking.
fn rename_back(item: &Item) -> Result<(), String> {
    let gone = || tr!("\"{}\" is not there any more", name_in(&item.to_title));
    match way_back(item) {
        None => Err(tr!("Nothing is known of where \"{}\" went", item.name())),
        Some(WayBack::Path { now, before }) => {
            if !crate::gfile::exists(now) {
                return Err(gone());
            }
            if crate::gfile::exists(before) {
                return Err(tr!("Something called \"{}\" is in its place already", item.name()));
            }
            crate::gfile::rename_to(now, before, None).map_err(|error| error.to_string())
        }
        Some(WayBack::Title { at, now, before }) => {
            // Under the title it was given, or what bears it is no longer what was renamed:
            // renamed again since, and taking that back would undo the later rename.
            let titled = crate::gfile::file(at)
                .query_info(
                    "standard::display-name",
                    gio::FileQueryInfoFlags::NONE,
                    gio::Cancellable::NONE,
                )
                .is_ok_and(|info| info.display_name() == now);
            if !titled {
                return Err(gone());
            }
            crate::gfile::rename_in_place(at, before, None).map_err(|error| error.to_string())
        }
    }
}

/// Deletes a folder the operation created — only while it is a folder, and empty. Blocking.
///
/// `g_file_delete` deletes a file as readily as an empty folder, and for good: undoing an
/// old "New folder" took away a file that had come to stand under its name since.
fn remove_new_folder(item: &Item) -> Result<(), String> {
    let Some(folder) = &item.to else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    let name = name_in(&item.to_title);
    match crate::gfile::query(folder, false, None) {
        Ok(info) if info.kind == crate::gfile::Kind::Dir => {}
        Ok(_) => return Err(tr!("\"{}\" is not a folder any more", name)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(tr!("\"{}\" is not there any more", name));
        }
        Err(error) => return Err(error.to_string()),
    }
    match crate::gfile::file(folder).delete(gio::Cancellable::NONE) {
        Ok(()) => Ok(()),
        Err(error) if error.matches(gio::IOErrorEnum::NotEmpty) => {
            Err(tr!("The folder \"{}\" is not empty any more", name))
        }
        Err(error) if error.matches(gio::IOErrorEnum::NotFound) => {
            Err(tr!("\"{}\" is not there any more", name))
        }
        Err(error) => Err(error.to_string()),
    }
}

fn links_removed(count: usize) -> String {
    tr!("{n} link removed" | "{n} links removed" % count)
}

/// Deletes a symbolic link the operation made — while it is still a link. Blocking.
fn remove_symlink(item: &Item) -> Result<(), String> {
    let Some(link) = &item.to else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    let name = name_in(&item.to_title);
    match crate::gfile::query(link, false, None) {
        Ok(info) if info.kind == crate::gfile::Kind::Symlink => {
            crate::gfile::delete(link, None).map_err(|error| error.to_string())
        }
        Ok(_) => Err(tr!("\"{}\" is not a link any more", name)),
        Err(_) => Err(tr!("\"{}\" is not there any more", name)),
    }
}

/// Deletes a hard link the operation made — only while the file it was made to is still
/// there and still the same file, so that the data keeps a name. Blocking.
fn remove_hard_link(item: &Item) -> Result<(), String> {
    let (Some(original), Some(link)) = (&item.from, &item.to) else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    let name = name_in(&item.to_title);
    if !crate::gfile::exists(link) {
        return Err(tr!("\"{}\" is not there any more", name));
    }
    if !crate::gfile::same_file(original, link) {
        return Err(tr!(
            "The link \"{}\" is kept: the original file was deleted or replaced, and the data may be left only in this link",
            name
        ));
    }
    crate::gfile::delete(link, None).map_err(|error| error.to_string())
}

/// Puts what was restored back into the wastebasket. Blocking.
fn trash_again(item: &Item) -> Result<(), String> {
    let Some(restored) = &item.to else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    if !crate::gfile::exists(restored) {
        return Err(tr!("\"{}\" is not there any more", name_in(&item.to_title)));
    }
    crate::gfile::file(restored).trash(gio::Cancellable::NONE).map_err(|error| error.to_string())
}

/// Puts back what went into the wastebasket between `began` and `ended`. Blocking.
fn put_back(item: &Item, began: i64, ended: i64) -> Result<(), String> {
    let Some(original) = &item.from else {
        return Err(tr!("Nothing is known of where \"{}\" was", item.name()));
    };
    crate::trash::restore(original, began, ended).map_err(|error| error.message(&item.name()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(from: &Path, to: &Path) -> Item {
        Item::new(Some(from), Some(to), false)
    }

    #[test]
    fn a_symbolic_link_is_removed_while_it_is_one() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = tmp.path().join("a.txt");
        let link = tmp.path().join("link");
        std::fs::write(&target, "data").unwrap();

        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(remove_symlink(&made(&target, &link)), Ok(()));
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(target.exists());

        // Put back as a file by someone since: not ours to delete.
        std::fs::write(&link, "other").unwrap();
        assert!(remove_symlink(&made(&target, &link)).is_err());
        assert!(link.exists());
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
        assert!(remove_new_folder(&made).is_err());
        assert!(folder.join("a.txt").exists());

        std::fs::remove_file(folder.join("a.txt")).unwrap();
        assert_eq!(remove_new_folder(&made), Ok(()));
        assert!(std::fs::symlink_metadata(&folder).is_err());

        std::fs::write(&folder, "somebody's file").unwrap();
        assert!(remove_new_folder(&made).is_err());
        assert_eq!(std::fs::read_to_string(&folder).unwrap(), "somebody's file");

        std::fs::remove_file(&folder).unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
        assert!(remove_new_folder(&made).is_err());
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
        assert_eq!(rename_back(&made(&old, &new)), Ok(()));
        assert!(old.exists() && !new.exists());

        // Taken since: nothing is renamed over it.
        std::fs::write(&new, "other").unwrap();
        assert!(rename_back(&made(&old, &new)).is_err());
        assert!(new.exists());
    }

    #[test]
    fn a_hard_link_is_removed_only_while_the_file_keeps_a_name() {
        let tmp = tempfile::TempDir::new().unwrap();
        let original = tmp.path().join("a.txt");
        let link = tmp.path().join("b.txt");
        std::fs::write(&original, "data").unwrap();

        std::fs::hard_link(&original, &link).unwrap();
        assert_eq!(remove_hard_link(&made(&original, &link)), Ok(()));
        assert!(!link.exists());
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "data");

        // The original gone, the link is the data's last name.
        std::fs::hard_link(&original, &link).unwrap();
        std::fs::remove_file(&original).unwrap();
        assert!(remove_hard_link(&made(&original, &link)).is_err());
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "data");

        // Another file under the original's name is no second name either.
        std::fs::write(&original, "new").unwrap();
        assert!(remove_hard_link(&made(&original, &link)).is_err());
        assert!(link.exists());
    }
}
