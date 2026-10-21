// SPDX-License-Identifier: GPL-3.0-or-later

use glib::subclass::prelude::*;
use gtk::prelude::*;
use std::path::Path;
use crate::file_panel::FilePanel;
use chrono::{DateTime, Local};
use tr::tr;

use super::AppWindow;

impl AppWindow {
    // Updates the view and edit buttons for whatever is selected
    pub(crate) fn update_button_states(&self, panel: &FilePanel) {
        let imp = self.imp();
        if let Some(selected_file) = panel.get_selected_file() {
            let is_file = selected_file.is_file();
            imp.view_button.set_sensitive(is_file);
            imp.edit_button.set_sensitive(is_file);
        } else {
            // Nothing selected: grey the buttons out
            imp.view_button.set_sensitive(false);
            imp.edit_button.set_sensitive(false);
        }
    }

    // A file's details (size, modification date)
    pub(crate) fn get_file_info(file_path: &Path) -> String {
        if let Ok(metadata) = file_path.metadata() {
            let size = if metadata.is_dir() {
                tr!("shown in place of a file size" => "Folder")
            } else {
                crate::utils::format_file_size(metadata.len())
            };

            if let Ok(modified) = metadata.modified() {
                let datetime: DateTime<Local> = modified.into();
                // Translatable because the order of the fields is not universal, and
                // the context names it for what it is: a strftime pattern, where only
                // the arrangement and the separators may be changed.
                let pattern = tr!("strftime date and time pattern" => "%d.%m.%Y %H:%M");
                format!("{}, {}", size, datetime.format(&pattern))
            } else {
                size
            }
        } else {
            tr!("shown when a file's details cannot be read" => "Unavailable")
        }
    }

}
