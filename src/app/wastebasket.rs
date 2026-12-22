// SPDX-License-Identifier: GPL-3.0-or-later

//! Putting back from the wastebasket, and emptying it: the menu's "Restore from the
//! Wastebasket" and the panel's bar. What is in it and where it goes is
//! [`crate::trash`]; deleting an item of it for good is F8's own path
//! ([`super::delete_ops`]), which knows to take its `.trashinfo` along.

use std::path::{Path, PathBuf};

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use tr::tr;

use crate::file_entry::FileEntry;
use crate::file_panel::{FilePanel, wastebasket::Ask};
use crate::journal::{self, Item, Operation, Outcome};

use super::delete_ops::{Doomed, Why};
use super::{AppWindow, PanelSide};

impl AppWindow {
    /// Each panel's bar: its buttons act on that panel, made the active one.
    pub(super) fn connect_wastebasket(&self) {
        let imp = self.imp();
        for (side, panel) in
            [(PanelSide::Left, imp.left_panel.get()), (PanelSide::Right, imp.right_panel.get())]
        {
            panel.set_on_wastebasket_callback(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |panel, ask| {
                    window.activate_panel(side);
                    match ask {
                        Ask::Restore => window.restore_from_wastebasket(panel),
                        Ask::Empty => window.empty_wastebasket(panel),
                    }
                }
            ));
        }
    }

    /// Reads again the panels standing in the wastebasket: something went in, came out or
    /// was deleted there. One standing in a folder of it that is gone goes up to the top.
    pub(crate) fn refresh_wastebasket(&self) {
        let imp = self.imp();
        for panel in [imp.left_panel.get(), imp.right_panel.get()] {
            if !panel.in_wastebasket() {
                continue;
            }
            let here = panel.current_path();
            if crate::trash::is_top(&here) || here.is_dir() {
                panel.refresh();
            } else {
                panel.navigate_to(&crate::trash::root());
            }
        }
    }

    /// Puts the targets of `panel` back where they were — the items of the wastebasket
    /// among them; what is inside one goes back with it. An operation, as a permanent
    /// deletion is: in the operations' list, counted by the item, paused and stopped there
    /// ([`crate::trash::restore_items`]); then journalled, and Ctrl+Z puts them in again.
    pub(super) fn restore_from_wastebasket(&self, panel: &FilePanel) {
        let items: Vec<(PathBuf, String)> = panel
            .targets()
            .iter()
            .filter(|entry| crate::trash::is_item(&entry.path()))
            .map(|entry: &FileEntry| (entry.path(), entry.name()))
            .collect();
        if items.is_empty() {
            return;
        }
        let title = match items.as_slice() {
            [(_, name)] => tr!("Restoring \"{}\"", name),
            many => tr!("Restoring {n} item" | "Restoring {n} items" % many.len()),
        };
        let window = self.clone();
        crate::operations::begin(
            crate::operations::Kind::Restore,
            title,
            crate::operations::Footprint::Restore,
            move |id, progress| {
                let window = glib::thread_guard::ThreadGuard::new(window);
                let began = crate::utils::now();
                crate::thread_pool::spawn_own("operation", move || {
                    let paths: Vec<PathBuf> = items.iter().map(|(path, _)| path.clone()).collect();
                    let restored = crate::trash::restore_items(&paths, &progress);
                    glib::idle_add_once(move || {
                        window.into_inner().report_restored(id, began, &items, restored);
                    });
                });
            },
        );
    }

    /// Ends the operation, journals what was put back, reads again where it went, and says
    /// so — and how far it got, stopped.
    fn report_restored(
        &self,
        id: crate::operations::Id,
        began: i64,
        items: &[(PathBuf, String)],
        outcome: crate::trash::Restored,
    ) {
        let name_of = |path: &Path| {
            items
                .iter()
                .find(|(item, _)| item == path)
                .map_or_else(String::new, |(_, name)| name.clone())
        };
        let failures: Vec<String> =
            outcome.failures.iter().map(|(item, error)| error.message(&name_of(item))).collect();
        let records: Vec<Item> = outcome
            .restored
            .iter()
            .map(|(item, original)| {
                let mut record = Item::new(Some(item), Some(original), false);
                // Where it was in the wastebasket, by the name it has: its trash info is gone.
                record.from_title = format!("{}{}", crate::trash::ADDRESS, name_of(item));
                record
            })
            .collect();
        let journalled = match (failures.first(), outcome.cancelled) {
            (_, true) => Outcome::Cancelled,
            (None, false) => Outcome::Completed,
            (Some(error), false) => Outcome::Failed(error.clone()),
        };
        let journal_id = journal::record(Operation::new(
            journal::Kind::Restore,
            began,
            records,
            items.len(),
            journalled,
        ));
        crate::operations::end(
            id,
            match failures.first() {
                _ if outcome.cancelled => crate::progress_dialog::OperationOutcome::Cancelled,
                None => crate::progress_dialog::OperationOutcome::Completed,
                Some(error) => crate::progress_dialog::OperationOutcome::Failed(error.clone()),
            },
        );

        self.refresh_wastebasket();
        for (_, original) in &outcome.restored {
            if let Some(folder) = original.parent() {
                self.refresh_showing(folder);
            }
        }
        if outcome.cancelled {
            self.show_toast(&tr!(
                "Restoring stopped: {} of {} restored",
                outcome.done,
                outcome.total
            ));
        }
        match failures.as_slice() {
            [] if outcome.cancelled => {}
            [] => {
                if let Some(journal_id) = journal_id {
                    self.show_toast_with_undo(
                        &tr!("{n} item restored from the wastebasket"
                            | "{n} items restored from the wastebasket" % outcome.restored.len()),
                        journal_id,
                    );
                }
            }
            [one] => self.show_toast(one),
            many => Self::show_error_dialog(
                self.upcast_ref::<gtk::ApplicationWindow>(),
                &tr!("Not everything was restored"),
                &many.join("\n"),
            ),
        }
    }

    /// Deletes everything in the wastebasket for good, every trash's, after asking — with
    /// the number typed, where the preferences ask for typing.
    ///
    /// What is there, and the name each had, are gathered off the main thread: gvfsd-trash
    /// asked, and a `.trashinfo` read apiece, thousands in a wastebasket long unemptied —
    /// it used to stand the window still before the question came up. A toast says so once it
    /// takes a moment, and calls it off. One that cannot be listed (no gvfs) says so.
    pub(super) fn empty_wastebasket(&self, panel: &FilePanel) {
        let window = self.clone();
        let panel = panel.clone();
        let gather = |cancellable: &gio::Cancellable| {
            let items = crate::trash::list(cancellable)?;
            let named = |path: &Path| named_as_it_was(path, cancellable);
            Ok(items.iter().map(|item| named(&item.path)).collect::<Vec<Doomed>>())
        };
        self.look_aside(tr!("Looking through the wastebasket..."), gather, move |gathered| {
            let Some(gathered) = gathered else { return };
            let doomed = match gathered {
                Ok(doomed) => doomed,
                Err(error) if crate::gfile::is_cancelled(&error) => return,
                Err(error) => {
                    window.show_toast(&tr!("The wastebasket cannot be read: {}", error));
                    return;
                }
            };
            if doomed.is_empty() {
                window.refresh_wastebasket();
                return;
            }
            let asked_over = window.clone();
            let to_delete = doomed.clone();
            Self::confirm_permanent(asked_over.upcast_ref(), &doomed, Why::Emptying, move |yes| {
                if !yes {
                    return;
                }
                Self::delete_permanently(
                    to_delete,
                    Why::Emptying,
                    &panel,
                    window.upcast_ref(),
                    journal::Journalled::New,
                );
            });
        });
    }
}

/// An item of the wastebasket as the dialog names it: by the name it had.
fn named_as_it_was(item: &Path, cancellable: &gio::Cancellable) -> Doomed {
    let shown = crate::trash::display(item).unwrap_or_default();
    let name = shown.rsplit('/').next().unwrap_or_default().to_owned();
    Doomed { path: item.to_path_buf(), name, folder: crate::gfile::is_dir(item, cancellable) }
}
