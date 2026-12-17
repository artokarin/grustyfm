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
    /// among them; what is inside one goes back with it. On a thread of its own, then
    /// journalled: Ctrl+Z puts them in again.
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
        let window = glib::thread_guard::ThreadGuard::new(self.clone());
        let began = crate::utils::now();
        crate::thread_pool::spawn_own("restore", move || {
            let mut restored = Vec::new();
            let mut failures = Vec::new();
            for (item, name) in &items {
                match crate::trash::restore_item(item) {
                    Ok(original) => restored.push((item.clone(), name.clone(), original)),
                    Err(error) => failures.push(error.message(name)),
                }
            }
            glib::idle_add_once(move || {
                window.into_inner().report_restored(began, items.len(), restored, failures);
            });
        });
    }

    /// Journals what was put back, reads again where it went, and says so.
    fn report_restored(
        &self,
        began: i64,
        asked: usize,
        restored: Vec<(PathBuf, String, PathBuf)>,
        failures: Vec<String>,
    ) {
        let records: Vec<Item> = restored
            .iter()
            .map(|(item, name, original)| {
                let mut record = Item::new(Some(item), Some(original), false);
                // Where it was in the wastebasket, by the name it has: its trash info is gone.
                record.from_title = format!("{}{}", crate::trash::ADDRESS, name);
                record
            })
            .collect();
        let outcome = match failures.first() {
            None => Outcome::Completed,
            Some(error) => Outcome::Failed(error.clone()),
        };
        let id =
            journal::record(Operation::new(journal::Kind::Restore, began, records, asked, outcome));

        self.refresh_wastebasket();
        for (_, _, original) in &restored {
            if let Some(folder) = original.parent() {
                self.refresh_showing(folder);
            }
        }
        match failures.as_slice() {
            [] => self.show_toast_with_undo(
                &tr!("{n} item restored from the wastebasket"
                    | "{n} items restored from the wastebasket" % restored.len()),
                id,
            ),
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
    /// it used to stand the window still before the question came up. One that cannot be
    /// listed (no gvfs) says so.
    pub(super) fn empty_wastebasket(&self, panel: &FilePanel) {
        let window = self.clone();
        let panel = panel.clone();
        glib::spawn_future_local(async move {
            let gathered = gio::spawn_blocking(|| {
                crate::trash::list(None).map(|items| {
                    items.iter().map(|item| named_as_it_was(&item.path)).collect::<Vec<Doomed>>()
                })
            })
            .await;
            let Ok(gathered) = gathered else { return };
            let doomed = match gathered {
                Ok(doomed) => doomed,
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
fn named_as_it_was(item: &Path) -> Doomed {
    let shown = crate::trash::display(item).unwrap_or_default();
    let name = shown.rsplit('/').next().unwrap_or_default().to_owned();
    Doomed { path: item.to_path_buf(), name, folder: item.is_dir() }
}
