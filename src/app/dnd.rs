// SPDX-License-Identifier: GPL-3.0-or-later

//! Carrying out a drop: the window's half of drag and drop.
//!
//! A panel says what was dropped, where, and whether to copy or move
//! ([`crate::file_panel::DropAction`]); this runs the very paths F5 and F6 run, so a drop
//! asks about conflicts, shows its progress, goes into the journal and is undone by Ctrl+Z
//! like any other copy or move. A copy starts at once with the dialog's defaults unless
//! the `drop-asks` setting wants the F5 dialog first; a move starts at once either way, as
//! F6 has no dialog.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{glib, ApplicationWindow};
use std::path::PathBuf;

use crate::copy_manager::WriteMode;
use crate::copy_plan::SymlinkMode;
use crate::file_panel::{DropAction, FilePanel, DROP_ASKS_KEY};
use crate::journal::Journalled;

use super::copy_ops::CopyOptions;
use super::AppWindow;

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
            DropAction::Copy if self.drop_asks() => {
                Self::show_copy_dialog_multiple(window, &sources, &names, &place, target)
            }
            DropAction::Copy => {
                let options = CopyOptions {
                    verify_checksums: false,
                    symlink_mode: SymlinkMode::default(),
                    write_mode: WriteMode::default(),
                };
                Self::check_file_conflicts_and_copy(&sources, &place, target, options, window);
            }
            DropAction::Move => {
                // Read again when the move is done, as F6's source is: the panel the files
                // were in, if one is there.
                let source = self.panel_showing(sources.first().and_then(|first| first.parent()));
                Self::move_files_multiple(&sources, &place, &source, target, Journalled::New);
            }
        }
    }

    fn drop_asks(&self) -> bool {
        self.imp()
            .settings
            .get()
            .is_some_and(|settings| settings.boolean(DROP_ASKS_KEY))
    }
}
