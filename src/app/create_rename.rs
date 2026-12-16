// SPDX-License-Identifier: GPL-3.0-or-later

use crate::file_panel::FilePanel;
use crate::ui;
use gtk::prelude::*;
use gtk::{ApplicationWindow, gio, glib};
use std::path::Path;
use tr::tr;
use tracing::{error, info, warn};

use super::AppWindow;

impl AppWindow {
    pub(crate) fn create_directory(
        parent_window: &ApplicationWindow,
        current_dir: &std::path::Path,
        active_panel: &FilePanel,
    ) {
        // The window that asks for the directory name
        let dialog_window = ui::dialog_window(parent_window, &tr!("Create a new folder"), 400, 150);
        let main_box = ui::content_box();

        // Label
        let label = gtk::Label::new(Some(&tr!("Enter a name for the new folder:")));
        label.set_halign(gtk::Align::Start);
        main_box.append(&label);

        // Entry
        let entry = gtk::Entry::new();
        entry.set_text(&tr!("default name for a newly created folder" => "New folder"));
        entry.set_hexpand(true);
        main_box.append(&entry);

        // The button container
        let button_box = ui::button_row();

        let cancel_button = gtk::Button::with_label(&tr!("Cancel"));
        let create_button = gtk::Button::with_label(&tr!("Create"));
        create_button.add_css_class("suggested-action");

        button_box.append(&cancel_button);
        button_box.append(&create_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));

        let current_dir_clone = current_dir.to_path_buf();
        let active_panel_clone = active_panel.clone();
        let dialog_window_clone = dialog_window.clone();

        // What the "Create" button does
        let entry_clone = entry.clone();
        let dialog_window_for_create = dialog_window.clone();
        create_button.connect_clicked(move |button| {
            let folder_name = entry_clone.text().trim().to_string();

            if folder_name.is_empty() {
                Self::show_error_dialog(&dialog_window_for_create, &tr!("Error"), &tr!("The folder name cannot be empty"));
                return;
            }

            // Reject characters a name may not contain
            if folder_name.contains('/') || folder_name.contains('\0') {
                let message = tr!("Invalid characters in the folder name: {}\n\nA folder name cannot contain / or \\0", folder_name);
                Self::show_error_dialog(&dialog_window_for_create, &tr!("Error"), &message);
                return;
            }

            let new_dir_path = current_dir_clone.join(&folder_name);

            // Asynchronous, through the backend: on a server this is a round trip, and
            // the synchronous call over FUSE held the main loop for all of it. No check
            // for an existing name first — the answer comes back as `Exists`, with no
            // window for a race and no extra round trip.
            button.set_sensitive(false);
            let button = button.clone();
            let panel = active_panel_clone.clone();
            let dialog = dialog_window_for_create.clone();
            glib::spawn_future_local(async move {
                let began = crate::utils::now();
                let result = crate::gfile::file(&new_dir_path)
                    .make_directory_future(glib::Priority::DEFAULT)
                    .await;
                button.set_sensitive(true);
                match result {
                    Ok(()) => {
                        info!(path = %new_dir_path.display(), "Directory created");
                        // A failure is not journalled: the dialog stays up to try again.
                        crate::journal::record(crate::journal::Operation::new(
                            crate::journal::Kind::CreateFolder,
                            began,
                            vec![crate::journal::Item::new(None, Some(&new_dir_path), false)],
                            1,
                            crate::journal::Outcome::Completed,
                        ));
                        panel.refresh();
                        dialog.close();
                    }
                    Err(err) if err.matches(gio::IOErrorEnum::Exists) => {
                        let message = tr!("A folder named \"{}\" already exists in this directory", folder_name);
                        Self::show_error_dialog(&dialog, &tr!("Error"), &message);
                    }
                    Err(err) => {
                        let message = tr!("Could not create the folder \"{}\":\n\n{}", folder_name, err);
                        Self::show_error_dialog(&dialog, &tr!("Folder creation error"), &message);
                    }
                }
            });
        });

        // What the "Cancel" button does
        cancel_button.connect_clicked(move |_| {
            dialog_window_clone.close();
        });

        // Enter in the entry field
        let create_button_clone = create_button.clone();
        entry.connect_activate(move |_| {
            create_button_clone.emit_clicked();
        });

        // Show the window and give it focus
        dialog_window.present();
        entry.grab_focus();
        entry.select_region(0, -1);
    }

    /// `current_name` is the name the panel shows, which is what the entry starts with and
    /// what `g_file_set_display_name` replaces. Not the path's last component: on Google
    /// Drive that is the object's id, and offering it for editing would have the user
    /// write an id into the title.
    pub(crate) fn rename_file(
        parent_window: &ApplicationWindow,
        file_path: &Path,
        current_name: &str,
        active_panel: &FilePanel,
    ) {
        if !crate::utils::path_exists(file_path) {
            warn!(path = %file_path.display(), "File/directory does not exist");
            ui::error_dialog(
                parent_window,
                &tr!("Rename error"),
                &tr!("The file or directory does not exist:\n{}", file_path.display()),
            );
            return;
        }

        let current_name = current_name.to_string();

        // A title and a prompt per kind, not a noun slotted into a sentence: the
        // noun would have to change shape with the verb in most languages.
        let is_directory = crate::gfile::leads_to_dir(file_path);

        // The rename dialog
        let title = if is_directory { tr!("Rename the folder") } else { tr!("Rename the file") };
        let dialog_window = ui::dialog_window(parent_window, &title, 450, 150);
        let main_box = ui::content_box();

        // Label
        let prompt = if is_directory {
            tr!("Enter a new name for the folder:")
        } else {
            tr!("Enter a new name for the file:")
        };
        let label = gtk::Label::new(Some(&prompt));
        label.set_halign(gtk::Align::Start);
        main_box.append(&label);

        // The entry, pre-filled with the current name
        let entry = gtk::Entry::new();
        entry.set_text(&current_name);
        entry.set_hexpand(true);
        main_box.append(&entry);

        // The button container
        let button_box = ui::button_row();

        let cancel_button = gtk::Button::with_label(&tr!("Cancel"));
        let rename_button = gtk::Button::with_label(&tr!("Rename"));
        rename_button.add_css_class("suggested-action");

        button_box.append(&cancel_button);
        button_box.append(&rename_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));

        let file_path_clone = file_path.to_path_buf();
        let active_panel_clone = active_panel.clone();
        let dialog_window_clone = dialog_window.clone();

        // What the "Rename" button does
        let entry_clone = entry.clone();
        let dialog_window_for_rename = dialog_window.clone();
        rename_button.connect_clicked(move |button| {
            // The text as it stands first: Enter on a name left alone renames nothing, and
            // trimmed, "report " left alone became "report". Edited, it is trimmed, as
            // Nautilus trims it — a space at either end is more likely a slip than a wish.
            let typed = entry_clone.text();
            if typed == current_name {
                dialog_window_for_rename.close();
                return;
            }
            let new_name = typed.trim().to_string();

            // Every one of these used to be a `warn!` and nothing else: the button
            // simply did not respond, and the window sat there with no explanation. The
            // folder dialog above has always shown them.
            if new_name.is_empty() {
                warn!("New name cannot be empty");
                ui::error_dialog(
                    &dialog_window_for_rename,
                    &tr!("Error"),
                    &tr!("The name cannot be empty"),
                );
                return;
            }

            if new_name == current_name {
                // The name did not change; just close the dialog
                dialog_window_for_rename.close();
                return;
            }

            // Reject characters a name may not contain
            if new_name.contains('/') || new_name.contains('\0') {
                warn!(name = %new_name, "Invalid characters in name");
                ui::error_dialog(
                    &dialog_window_for_rename,
                    &tr!("Error"),
                    &tr!(
                        "Invalid characters in the name: {}\n\nA name cannot contain / or \\0",
                        new_name
                    ),
                );
                return;
            }

            // `g_file_set_display_name`, asynchronously. Not a move: on gvfs a rename
            // through FUSE is `g_file_move`, which mtp refuses within a folder and gphoto2
            // performs by downloading the file and uploading it again. And not a check for
            // an existing name first — the answer comes back as `Exists`.
            button.set_sensitive(false);
            let button = button.clone();
            let file_path = file_path_clone.clone();
            let current_name = current_name.clone();
            let panel = active_panel_clone.clone();
            let dialog = dialog_window_for_rename.clone();
            glib::spawn_future_local(async move {
                let began = crate::utils::now();
                // Asked before: afterwards the old path names nothing.
                let before = crate::journal::Item::new(Some(&file_path), None, false);
                let result = crate::gfile::file(&file_path)
                    .set_display_name_future(&new_name, glib::Priority::DEFAULT)
                    .await;
                button.set_sensitive(true);
                match result {
                    Ok(renamed) => {
                        info!(
                            old = %file_path.display(),
                            new = %renamed.uri(),
                            "Renamed"
                        );
                        // A failure is not journalled: the dialog stays up to try again.
                        // `path_of`, not `path`: in an administrator's place the renamed
                        // file has none, and the journal knew of nowhere to undo it from.
                        let after = crate::journal::Item::new(
                            None,
                            crate::gfile::path_of(&renamed).as_deref(),
                            false,
                        );
                        // Named by the names the user saw and typed. On Google Drive the
                        // path ends in an id and stays as it was, and the titles the
                        // listings taught still had the old one: the history read "a → a".
                        let folder = file_path.parent();
                        crate::journal::record(crate::journal::Operation::new(
                            crate::journal::Kind::Rename,
                            began,
                            vec![crate::journal::Item {
                                to: after.to,
                                from_title: titled_in(folder, &current_name),
                                to_title: titled_in(folder, &new_name),
                                ..before
                            }],
                            1,
                            crate::journal::Outcome::Completed,
                        ));
                        panel.refresh();
                        dialog.close();
                    }
                    Err(err) if err.matches(gio::IOErrorEnum::Exists) => {
                        warn!(name = %new_name, "File or directory with this name already exists");
                        ui::error_dialog(
                            &dialog,
                            &tr!("Error"),
                            &tr!(
                                "A file or folder named \"{}\" already exists in this directory",
                                new_name
                            ),
                        );
                    }
                    Err(err) => {
                        error!(
                            old = %file_path.display(),
                            new = %new_name,
                            error = %err,
                            "Rename failed"
                        );
                        ui::error_dialog(
                            &dialog,
                            &tr!("Rename error"),
                            &tr!("Could not rename \"{}\":\n\n{}", current_name, err),
                        );
                    }
                }
            });
        });

        // What the "Cancel" button does
        cancel_button.connect_clicked(move |_| {
            dialog_window_clone.close();
        });

        // Enter in the entry field
        let rename_button_clone = rename_button.clone();
        entry.connect_activate(move |_| {
            rename_button_clone.emit_clicked();
        });

        // Show the window and give it focus
        dialog_window.present();
        entry.grab_focus();
        entry.select_region(0, -1);
    }
}

/// What the journal calls `name` in `folder`: the folder as the panel shows it, then the
/// name.
fn titled_in(folder: Option<&std::path::Path>, name: &str) -> String {
    let Some(folder) = folder else { return name.to_owned() };
    let shown = crate::utils::format_path_for_display(folder);
    if shown.ends_with('/') { format!("{shown}{name}") } else { format!("{shown}/{name}") }
}
