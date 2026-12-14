// SPDX-License-Identifier: GPL-3.0-or-later

//! The panel's bookmarks: the standard directories plus the user's own, read from
//! GTK's bookmarks file.

use gtk::prelude::*;
use gtk::{Box, Image, Label, ListBox, ListBoxRow, Orientation};
use std::path::PathBuf;
use tr::tr;
use tracing::debug;

use super::FilePanel;

impl FilePanel {
    /// Fills the menu in and hands back what it holds, `(name, path)` in row order: the
    /// rows say which one was picked by index, and the path entry offers them by name.
    pub(super) fn load_bookmarks_into_list(bookmarks_list: &ListBox) -> Vec<(String, PathBuf)> {
        let mut bookmark_paths = Vec::new();
        let mut existing_paths = std::collections::HashSet::new();

        // The standard bookmarks come first
        // The names are the XDG special directories'. They are spelled out rather
        // than taken from the directory itself, because the path may well be in
        // English on a system whose interface is not.
        let standard_places = vec![
            (
                glib::user_special_dir(glib::UserDirectory::Documents),
                tr!("user folder" => "Documents"),
                "folder-documents-symbolic",
            ),
            (
                glib::user_special_dir(glib::UserDirectory::Downloads),
                tr!("user folder" => "Downloads"),
                "folder-download-symbolic",
            ),
            (
                glib::user_special_dir(glib::UserDirectory::Music),
                tr!("user folder" => "Music"),
                "folder-music-symbolic",
            ),
            (
                glib::user_special_dir(glib::UserDirectory::Pictures),
                tr!("user folder" => "Pictures"),
                "folder-pictures-symbolic",
            ),
            (
                glib::user_special_dir(glib::UserDirectory::Videos),
                tr!("user folder" => "Videos"),
                "folder-videos-symbolic",
            ),
        ];

        // Put the standard places at the top
        for (dir_opt, name, icon_name) in standard_places {
            if let Some(dir) = dir_opt {
                if dir.exists() {
                    existing_paths.insert(dir.clone());

                    let row = ListBoxRow::new();
                    let row_box = Box::new(Orientation::Horizontal, 6);
                    row_box.set_margin_start(12);
                    row_box.set_margin_end(12);
                    row_box.set_margin_top(6);
                    row_box.set_margin_bottom(6);

                    let icon = Image::from_icon_name(icon_name);
                    icon.set_pixel_size(16);

                    let label = Label::new(Some(name.as_str()));
                    label.set_halign(gtk::Align::Start);
                    label.set_hexpand(true);

                    row_box.append(&icon);
                    row_box.append(&label);
                    row.set_child(Some(&row_box));

                    bookmarks_list.append(&row);
                    bookmark_paths.push((name, dir.clone()));
                }
            }
        }

        // Where GTK keeps its bookmarks file
        let config_dir = glib::user_config_dir();
        let bookmarks_file = config_dir.join("gtk-3.0/bookmarks");

        // Read that file and append the user's own bookmarks
        if let Ok(content) = std::fs::read_to_string(&bookmarks_file).map_err(|e| {
            debug!(path = %bookmarks_file.display(), error = %e, "Failed to read bookmarks file");
            e
        }) {
            for line in content.lines() {
                if line.trim().is_empty() {
                    continue;
                }

                // Parse the bookmark line
                let parts: Vec<&str> = line.splitn(2, ' ').collect();
                let uri = parts[0];
                let custom_name = parts.get(1).copied();

                // Turn the URI into a path. `admin:///` has none (see `crate::admin`), and
                // stands in with one of ours.
                let path = gio::File::for_uri(uri).path().or_else(|| {
                    crate::admin::local_from_uri(uri)
                        .and_then(|local| crate::admin::path_of(&local))
                });
                if let Some(path) = path {
                    // Skip a path we already have
                    if existing_paths.contains(&path) {
                        continue;
                    }
                    existing_paths.insert(path.clone());

                    // Build the row for the bookmarks list
                    let row = ListBoxRow::new();
                    let row_box = Box::new(Orientation::Horizontal, 6);
                    row_box.set_margin_start(12);
                    row_box.set_margin_end(12);
                    row_box.set_margin_top(6);
                    row_box.set_margin_bottom(6);

                    // Icon
                    let icon = Image::from_icon_name("folder-symbolic");
                    icon.set_pixel_size(16);

                    // Bookmark name
                    let name = if let Some(custom) = custom_name {
                        custom.to_string()
                    } else {
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| tr!("Unknown folder"))
                    };

                    let label = Label::new(Some(&name));
                    label.set_halign(gtk::Align::Start);
                    label.set_hexpand(true);

                    // On Google Drive the last component is an id, and the bookmarks file
                    // (Nautilus writes it too) holds no name unless the user gave one. The
                    // title is asked for without waiting: the menu is built on the main
                    // thread, and a share that does not answer must not hold it up. Not
                    // asked as the administrator: a name there is its title, and asking
                    // could bring up polkit's password dialog with the menu.
                    if custom_name.is_none()
                        && crate::remote::is_remote(&path)
                        && !crate::admin::is_admin(&path)
                    {
                        let label = label.clone();
                        let file = crate::gfile::file(&path);
                        gtk::glib::spawn_future_local(async move {
                            if let Ok(info) = file
                                .query_info_future(
                                    "standard::display-name",
                                    gio::FileQueryInfoFlags::NONE,
                                    gtk::glib::Priority::DEFAULT,
                                )
                                .await
                            {
                                label.set_text(&info.display_name());
                            }
                        });
                    }

                    row_box.append(&icon);
                    row_box.append(&label);
                    row.set_child(Some(&row_box));

                    bookmarks_list.append(&row);
                    bookmark_paths.push((name, path.clone()));
                }
            }
        }

        bookmark_paths
    }
}
