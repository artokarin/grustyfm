use gtk::{ApplicationWindow, AlertDialog, gio};
use std::rc::Rc;
use std::path::Path;
use tracing::{info, debug, error, warn};
use crate::file_panel::FilePanel;

use super::AppWindow;

impl AppWindow {
    pub(crate) fn delete_files_multiple(parent_window: &ApplicationWindow, file_paths: &[std::path::PathBuf], source_panel: &Rc<FilePanel>) {
        let count = file_paths.len();
        let files_text = if count == 1 {
            let file_name = file_paths[0].file_name().unwrap().to_string_lossy();
            let file_type = if file_paths[0].is_dir() { "директорию" } else { "файл" };
            format!("{} '{}'", file_type, file_name)
        } else {
            format!("{} элементов", count)
        };

        // Создаем диалог подтверждения
        let dialog = AlertDialog::builder()
            .modal(true)
            .message(&format!("Удалить {}?", files_text))
            .detail("Файлы будут перемещены в корзину.")
            .buttons(vec!["Отмена", "Удалить"])
            .cancel_button(0)
            .default_button(1)
            .build();

        let file_paths_clone = file_paths.to_vec();
        let source_panel_clone = source_panel.clone();

        dialog.choose(Some(parent_window), Some(&gio::Cancellable::new()), move |result| {
            match result {
                Ok(1) => { // Кнопка "Удалить" нажата
                    for file_path in &file_paths_clone {
                        // Пытаемся удалить в корзину с помощью gio
                        match std::process::Command::new("gio")
                            .args(["trash", &file_path.to_string_lossy()])
                            .status()
                        {
                            Ok(status) if status.success() => {
                                info!(path = %file_path.display(), "File moved to trash");
                            }
                            Ok(_) => {
                                // Если gio не сработал, пробуем trash-put
                                match std::process::Command::new("trash-put")
                                    .arg(file_path)
                                    .status()
                                {
                                    Ok(status) if status.success() => {
                                        info!(path = %file_path.display(), "File moved to trash via trash-put");
                                    }
                                    Ok(_) | Err(_) => {
                                        error!(path = %file_path.display(), "Failed to move file to trash, make sure 'gio' or 'trash-put' is installed");
                                    }
                                }
                            }
                            Err(err) => {
                                error!(error = %err, "Failed to launch delete command");
                            }
                        }
                    }
                    source_panel_clone.refresh();
                }
                _ => {
                    // Отмена или ошибка
                    debug!("Delete cancelled");
                }
            }
        });
    }

    pub(crate) fn delete_file(parent_window: &ApplicationWindow, file_path: &Path, source_panel: &Rc<FilePanel>) {
        if !file_path.exists() {
            warn!(path = %file_path.display(), "File/directory does not exist");
            return;
        }

        let file_name = file_path.file_name().unwrap().to_string_lossy();
        let file_type = if file_path.is_dir() { "директорию" } else { "файл" };

        // Создаем диалог подтверждения
        let dialog = AlertDialog::builder()
            .modal(true)
            .message(&format!("Удалить {} '{}'?", file_type, file_name))
            .detail("Файл будет перемещен в корзину.")
            .buttons(vec!["Отмена", "Удалить"])
            .cancel_button(0)
            .default_button(1)
            .build();

        let file_path_clone = file_path.to_path_buf();
        let source_panel_clone = source_panel.clone();

        dialog.choose(Some(parent_window), Some(&gio::Cancellable::new()), move |result| {
            match result {
                Ok(1) => { // Кнопка "Удалить" нажата
                    // Пытаемся удалить в корзину с помощью gio
                    match std::process::Command::new("gio")
                        .args(["trash", &file_path_clone.to_string_lossy()])
                        .status()
                    {
                        Ok(status) if status.success() => {
                            info!(path = %file_path_clone.display(), "File moved to trash");
                            source_panel_clone.refresh();
                        }
                        Ok(_) => {
                            // Если gio не сработал, пробуем trash-put
                            match std::process::Command::new("trash-put")
                                .arg(&file_path_clone)
                                .status()
                            {
                                Ok(status) if status.success() => {
                                    info!(path = %file_path_clone.display(), "File moved to trash via trash-put");
                                    source_panel_clone.refresh();
                                }
                                Ok(_) | Err(_) => {
                                    error!(path = %file_path_clone.display(), "Failed to move file to trash, make sure 'gio' or 'trash-put' is installed");
                                }
                            }
                        }
                        Err(err) => {
                            error!(error = %err, "Failed to launch delete command");
                        }
                    }
                }
                _ => {
                    // Отмена или ошибка
                    debug!("Delete cancelled");
                }
            }
        });
    }
}
