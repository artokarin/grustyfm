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
//! - a **permanent deletion** cannot be undone, and says so.
//!
//! Undoing is not journalled itself: it marks the operation undone, in part where only part
//! of it could be. One undo runs at a time.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use libadwaita::Toast;
use std::path::{Path, PathBuf};
use tr::tr;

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
            Kind::Rename => self.undo_on_the_pool(op, rename_back, |_| tr!("Rename undone")),
            Kind::CreateFolder => {
                self.undo_on_the_pool(op, remove_new_folder, |_| tr!("The new folder is removed"))
            }
            Kind::Trash => {
                let (began, ended) = (op.began, op.at);
                self.undo_on_the_pool(
                    op,
                    move |item| put_back(item, began, ended),
                    |count| {
                        tr!(
                            "{n} item put back from the wastebasket"
                            | "{n} items put back from the wastebasket" % count
                        )
                    },
                )
            }
            Kind::Move => self.undo_move(op),
            Kind::Copy => self.undo_copy(op),
            // Never undoable, so never here.
            Kind::Delete => journal::end_undo(op.id, None),
        }
    }

    /// Undoes each item on the pool with `work`, then marks the operation undone as far as
    /// that went and says how it went.
    fn undo_on_the_pool(
        &self,
        op: Operation,
        work: impl Fn(&Item) -> Result<(), String> + Send + 'static,
        done: fn(usize) -> String,
    ) {
        let window = glib::thread_guard::ThreadGuard::new(self.clone());
        crate::thread_pool::spawn(move || {
            let failures: Vec<String> = op.items.iter().filter_map(|item| work(item).err()).collect();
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

    /// Moves what was moved back where it came from, through the move itself.
    fn undo_move(&self, op: Operation) {
        // A selection is one folder's, so everything goes back to one place.
        let Some(home) = op
            .items
            .iter()
            .find_map(|item| item.from.as_deref().and_then(Path::parent))
            .map(Path::to_path_buf)
        else {
            journal::end_undo(op.id, None);
            return;
        };
        let moved: Vec<PathBuf> = op
            .items
            .iter()
            .filter(|item| item.from.as_deref().and_then(Path::parent) == Some(home.as_path()))
            .filter_map(|item| item.to.clone())
            .collect();
        let (active, other) = self.panels();
        Self::move_files_multiple(
            &moved,
            &crate::destination::Arrival::into(home.clone()),
            &active,
            &other,
            Journalled::UndoOf(op.id),
            self.transfer_options(super::transfer_dialog::Transfer::Move),
        );
    }

    /// Takes away the copies that were made where nothing stood.
    fn undo_copy(&self, op: Operation) {
        let copies: Vec<PathBuf> = op
            .items
            .iter()
            .filter(|item| item.fresh)
            .filter_map(|item| item.to.clone())
            .collect();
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
        let dialog = gtk::AlertDialog::builder()
            .modal(true)
            .message(tr!("Undo the copy?"))
            .detail(tr!(
                "The copies are on a server and will be deleted permanently, without going to the wastebasket."
            ))
            .buttons(vec![tr!("Cancel"), tr!("Delete")])
            .cancel_button(0)
            .default_button(1)
            .build();
        dialog.choose(Some(&window.clone()), gio::Cancellable::NONE, move |answer| {
            if answer != Ok(1) {
                journal::end_undo(id, None);
                return;
            }
            Self::delete_permanently(copies, &panel, &window, &overlay, Journalled::UndoOf(id));
        });
    }

    fn refresh_both_panels(&self) {
        let (active, other) = self.panels();
        active.refresh();
        other.refresh();
    }
}

/// Renames back. Blocking.
fn rename_back(item: &Item) -> Result<(), String> {
    let (Some(old), Some(new)) = (&item.from, &item.to) else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    if !crate::gfile::exists(new) {
        return Err(tr!("\"{}\" is not there any more", name_in(&item.to_title)));
    }
    if crate::gfile::exists(old) {
        return Err(tr!("Something called \"{}\" is in its place already", item.name()));
    }
    crate::gfile::rename_to(new, old, None).map_err(|error| error.to_string())
}

/// Deletes a folder the operation created — only while it is empty. Blocking.
fn remove_new_folder(item: &Item) -> Result<(), String> {
    let Some(folder) = &item.to else {
        return Err(tr!("Nothing is known of where \"{}\" went", item.name()));
    };
    let name = name_in(&item.to_title);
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

/// Puts back what went into the wastebasket between `began` and `ended`. Blocking.
fn put_back(item: &Item, began: i64, ended: i64) -> Result<(), String> {
    let Some(original) = &item.from else {
        return Err(tr!("Nothing is known of where \"{}\" was", item.name()));
    };
    crate::trash::restore(original, began, ended).map_err(|error| error.message(&item.name()))
}
