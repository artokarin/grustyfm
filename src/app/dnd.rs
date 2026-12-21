// SPDX-License-Identifier: GPL-3.0-or-later

//! Carrying out a drop: the window's half of drag and drop.
//!
//! A panel says what was dropped, where, and whether to copy or move
//! ([`crate::file_panel::DropAction`]); this runs the very paths F5 and F6 run, so a drop
//! asks about conflicts, shows its progress, goes into the journal and is undone by Ctrl+Z
//! like any other copy or move. Each starts at once with its dialog's defaults unless its
//! setting wants the dialog first: `drop-asks` the F5 one, `drop-move-asks` the F6 one.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{ApplicationWindow, glib};
use std::path::PathBuf;

use crate::destination::Arrival;
use crate::file_panel::{DROP_ASKS_KEY, DROP_MOVE_ASKS_KEY, DropAction, FilePanel};
use crate::journal::Journalled;

use super::AppWindow;
use super::transfer_dialog::Transfer;

impl AppWindow {
    /// `names` are what rows showed for `sources`, in the same order; `target` is the
    /// panel the drop landed on, and `place` the folder in it the files go to.
    pub(super) fn handle_drop(
        &self,
        target: &FilePanel,
        sources: Vec<PathBuf>,
        names: Vec<String>,
        place: PathBuf,
        action: DropAction,
    ) {
        let is_move = action == DropAction::Move;
        if !self.transfer_allowed(&sources, &place, is_move) {
            return;
        }
        let window = self.upcast_ref::<ApplicationWindow>();
        match action {
            DropAction::Copy if self.drop_asks(DROP_ASKS_KEY) => {
                Self::show_copy_dialog_multiple(window, &sources, &names, &place, target)
            }
            DropAction::Copy => Self::check_file_conflicts_and_copy(
                &sources,
                &Arrival::into(place.clone()),
                target,
                self.transfer_options(Transfer::Copy),
                window,
                true,
            ),
            DropAction::Move => {
                // Read again when the move is done, as F6's source is: the panel the files
                // were in, if one is there.
                let source = self.panel_showing(sources.first().and_then(|first| first.parent()));
                if self.drop_asks(DROP_MOVE_ASKS_KEY) {
                    Self::show_move_dialog(window, &sources, &names, &place, &source, target);
                } else {
                    Self::move_files_multiple(
                        &sources,
                        &Arrival::into(place.clone()),
                        &source,
                        target,
                        Journalled::New,
                        self.transfer_options(Transfer::Move),
                        true,
                    );
                }
            }
        }
    }

    /// Whether `key`, `drop-asks` or `drop-move-asks`, wants the dialog first.
    fn drop_asks(&self, key: &str) -> bool {
        self.imp().settings.get().is_some_and(|settings| settings.boolean(key))
    }
}
