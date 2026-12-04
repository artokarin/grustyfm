// SPDX-License-Identifier: GPL-3.0-or-later

use glib::subclass::prelude::*;
use gtk::gio;
use gtk::prelude::*;
use std::path::Path;
use crate::file_panel::FilePanel;
use chrono::{DateTime, Local};
use tr::tr;

use super::AppWindow;

impl AppWindow {
    // Updates the view and edit buttons for the row under the cursor, which they act on
    pub(crate) fn update_button_states(&self, panel: &FilePanel) {
        let imp = self.imp();
        // What the row knows, rather than a `stat` per move of the cursor: that is a round
        // trip on a server, and an administrator's place has no path to `stat` at all.
        if let Some(selected) = panel.cursor_entry() {
            let is_file = !selected.is_dir() && !selected.is_broken();
            imp.view_button.set_sensitive(is_file);
            imp.edit_button.set_sensitive(is_file);
        } else {
            // On "..": grey the buttons out
            imp.view_button.set_sensitive(false);
            imp.edit_button.set_sensitive(false);
        }
        // The panel may have gone where there is no wastebasket, or come back from there.
        self.sync_deletion_shows();
    }

    // A file's details (size, modification date). Through GIO, so that a share and an
    // administrator's place answer as a local file does.
    pub(crate) fn get_file_info(file_path: &Path) -> String {
        let info = crate::gfile::file(file_path).query_info(
            "standard::type,standard::size,time::modified",
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        );
        let Ok(info) = info else {
            return tr!("shown when a file's details cannot be read" => "Unavailable");
        };
        let size = if info.file_type() == gio::FileType::Directory {
            tr!("shown in place of a file size" => "Folder")
        } else if info.has_attribute("standard::size") {
            crate::utils::format_file_size(u64::try_from(info.size()).unwrap_or(0))
        } else {
            tr!("shown when a file's details cannot be read" => "Unavailable")
        };

        let modified = info
            .has_attribute("time::modified")
            .then(|| info.attribute_uint64("time::modified"))
            .and_then(|seconds| DateTime::from_timestamp(i64::try_from(seconds).ok()?, 0));
        match modified {
            Some(modified) => {
                let datetime: DateTime<Local> = modified.with_timezone(&Local);
                // Translatable because the order of the fields is not universal, and
                // the context names it for what it is: a strftime pattern, where only
                // the arrangement and the separators may be changed.
                let pattern = tr!("strftime date and time pattern" => "%d.%m.%Y %H:%M");
                format!("{}, {}", size, datetime.format(&pattern))
            }
            None => size,
        }
    }

}
