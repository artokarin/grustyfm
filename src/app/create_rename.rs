use gtk::prelude::*;
use gtk::ApplicationWindow;
use std::path::Path;
use tr::tr;
use tracing::{info, warn, error};
use crate::file_panel::FilePanel;
use crate::ui;

use super::AppWindow;

impl AppWindow {
    pub(crate) fn create_directory(parent_window: &ApplicationWindow, current_dir: &std::path::Path, active_panel: &FilePanel) {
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
        create_button.connect_clicked(move |_| {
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

            if crate::utils::path_exists(&new_dir_path) {
                let message = tr!("A folder named \"{}\" already exists in this directory", folder_name);
                Self::show_error_dialog(&dialog_window_for_create, &tr!("Error"), &message);
                return;
            }

            // Create the directory
            match std::fs::create_dir(&new_dir_path) {
                Ok(()) => {
                    info!(path = %new_dir_path.display(), "Directory created");
                    active_panel_clone.refresh();
                    dialog_window_for_create.close();
                }
                Err(err) => {
                    let message = tr!("Could not create the folder \"{}\":\n\n{}", folder_name, err);
                    Self::show_error_dialog(&dialog_window_for_create, &tr!("Folder creation error"), &message);
                }
            }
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

    pub(crate) fn rename_file(parent_window: &ApplicationWindow, file_path: &Path, active_panel: &FilePanel) {
        if !crate::utils::path_exists(file_path) {
            warn!(path = %file_path.display(), "File/directory does not exist");
            ui::error_dialog(
                parent_window,
                &tr!("Rename error"),
                &tr!("The file or directory does not exist:\n{}", file_path.display()),
            );
            return;
        }

        let current_name = file_path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new(""))
            .to_string_lossy()
            .to_string();

        // A title and a prompt per kind, not a noun slotted into a sentence: the
        // noun would have to change shape with the verb in most languages.
        let is_directory = file_path.is_dir();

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
        rename_button.connect_clicked(move |_| {
            let new_name = entry_clone.text().trim().to_string();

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
                    &tr!("Invalid characters in the name: {}\n\nA name cannot contain / or \\0", new_name),
                );
                return;
            }

            let parent_dir = file_path_clone.parent().unwrap_or_else(|| Path::new("/"));
            let new_path = parent_dir.join(&new_name);

            if crate::utils::path_exists(&new_path) {
                warn!(name = %new_name, "File or directory with this name already exists");
                ui::error_dialog(
                    &dialog_window_for_rename,
                    &tr!("Error"),
                    &tr!("A file or folder named \"{}\" already exists in this directory", new_name),
                );
                return;
            }

            // Do the rename
            match std::fs::rename(&file_path_clone, &new_path) {
                Ok(()) => {
                    info!(
                        old = %file_path_clone.display(),
                        new = %new_path.display(),
                        "Renamed"
                    );
                    active_panel_clone.refresh();
                    dialog_window_for_rename.close();
                }
                Err(err) => {
                    error!(
                        old = %file_path_clone.display(),
                        new = %new_name,
                        error = %err,
                        "Rename failed"
                    );
                    ui::error_dialog(
                        &dialog_window_for_rename,
                        &tr!("Rename error"),
                        &tr!("Could not rename \"{}\":\n\n{}", current_name, err),
                    );
                }
            }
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
