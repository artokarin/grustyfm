// SPDX-License-Identifier: GPL-3.0-or-later

//! What other programs hand over: `grustyfm <path>`, "Open with" on a folder, the default
//! application for folders, and — when this is the file manager — the calls of
//! `org.freedesktop.FileManager1` (see [`crate::file_manager`]). It goes to the window
//! there is — the active panel, and the other panel for a second place — rather than to a
//! window of its own, as a two-panel file manager is used: one window, its panels pointed
//! where the work is.

use gtk::{gio, glib};
use std::path::PathBuf;
use tr::tr;

use super::AppWindow;
use crate::file_manager::Request;
use crate::{gfile, remote};

impl AppWindow {
    /// Points the panels at `files`: the first in the active panel, which keeps the
    /// keyboard, the second in the other; any more are left. A folder is walked into, a
    /// file shown in its folder with the cursor on it.
    pub fn open_handed_over(&self, files: &[gio::File]) {
        let (active, other) = self.panels();
        let mut files = files.iter();
        if let Some(file) = files.next() {
            active.open_handed_over(file, true);
        }
        if let Some(file) = files.next() {
            other.open_handed_over(file, false);
        }
    }

    /// Does what another program asked of the file manager.
    pub fn serve_file_manager(&self, request: Request) {
        match request {
            Request::Folders(files) => self.open_handed_over(&files),
            Request::Items(files) => self.show_handed_over(&files),
            Request::Properties(files) => self.show_properties_of(&files),
        }
    }

    /// Shows items in the folders they are in: the first in the active panel with the
    /// cursor on it and the others in that folder marked, the first one elsewhere in the
    /// other panel. An item with no path — on a share not mounted yet — goes as a place
    /// handed over goes, mounted first.
    fn show_handed_over(&self, files: &[gio::File]) {
        let (active, other) = self.panels();
        let Some(first) = files.first() else {
            return;
        };
        let Some(first_path) = gfile::path_of(first) else {
            active.open_handed_over(first, true);
            return;
        };
        let folder = remote::parent_of(&first_path);
        let mut beside = Vec::new();
        let mut elsewhere = None;
        for file in &files[1..] {
            match gfile::path_of(file) {
                Some(path) if remote::parent_of(&path) == folder => beside.push(path),
                Some(path) => {
                    elsewhere.get_or_insert(path);
                }
                None => {}
            }
        }
        active.show_handed_over(&first_path, beside, true);
        if let Some(path) = elsewhere {
            other.show_handed_over(&path, Vec::new(), false);
        }
    }

    /// The properties window for `files`, each read off the main thread first.
    fn show_properties_of(&self, files: &[gio::File]) {
        let paths: Vec<PathBuf> = files.iter().filter_map(gfile::path_of).collect();
        if paths.is_empty() {
            return;
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = window)]
            self,
            async move {
                let read = gio::spawn_blocking(move || {
                    paths.iter().map(|path| crate::file_panel::entry_of(path)).collect()
                })
                .await;
                match read {
                    Ok(Ok(items)) => window.present_properties(items),
                    Ok(Err(error)) => {
                        let error: std::io::Error = error;
                        window.show_toast(&tr!("Could not show the properties: {}", error))
                    }
                    Err(_) => {}
                }
            }
        ));
    }
}
