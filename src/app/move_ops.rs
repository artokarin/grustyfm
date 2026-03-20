use gtk::prelude::*;
use gtk::ApplicationWindow;
use gtk::glib;
use std::rc::Rc;
use std::path::Path;
use tracing::{info, debug, warn, error};
use crate::file_panel::FilePanel;
use crate::progress_dialog::ProgressDialog;
use crate::copy_manager::{CopyManager, SymlinkMode};

use super::AppWindow;
use super::replace_dialog::ReplaceDecision;

impl AppWindow {
    pub(crate) fn move_files_multiple(source_paths: &[std::path::PathBuf], target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
        Self::process_move_files_sequentially(source_paths.to_vec(), target_dir.to_path_buf(), source_panel.clone(), target_panel.clone(), 0, false);
    }

    pub(crate) fn process_move_files_sequentially(
        source_paths: Vec<std::path::PathBuf>,
        target_dir: std::path::PathBuf,
        source_panel: Rc<FilePanel>,
        target_panel: Rc<FilePanel>,
        index: usize,
        replace_all_mode: bool
    ) {
        if index >= source_paths.len() {
            return; // Все файлы обработаны
        }

        let source_path = &source_paths[index];

        // Получаем родительское окно
        let parent_window = target_panel.widget()
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok())
            .or_else(|| {
                target_panel.widget()
                    .ancestor(gtk::Window::static_type())
                    .and_then(|w| w.downcast::<gtk::Window>().ok())
            });

        if !source_path.exists() {
            let message = format!("Файл или директория не существует:\n{}", source_path.display());
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                Self::show_error_dialog(&window, "Ошибка перемещения", &message);
            }
            // Переходим к следующему файлу
            Self::process_move_files_sequentially(source_paths, target_dir, source_panel, target_panel, index + 1, replace_all_mode);
            return;
        }

        let file_name = source_path.file_name().unwrap();
        let target_path = target_dir.join(file_name);

        if target_path.exists() {
            if replace_all_mode {
                // В режиме "Заменить все" - просто заменяем без диалога
                Self::perform_move_operation(source_path, &target_dir, &source_panel, &target_panel);
                // Переходим к следующему файлу
                Self::process_move_files_sequentially(source_paths, target_dir, source_panel, target_panel, index + 1, replace_all_mode);
                return;
            }

            // Показываем диалог замены файла
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                let source_path_clone = source_path.clone();
                let target_dir_clone = target_dir.clone();
                let source_panel_clone = source_panel.clone();
                let target_panel_clone = target_panel.clone();
                let source_paths_clone = source_paths.clone();

                // Показываем кнопку "Заменить все" только если есть еще файлы для обработки
                let has_more_files = index + 1 < source_paths.len();

                Self::show_replace_dialog(
                    &window,
                    &source_path,
                    &target_path,
                    "перемещения",
                    has_more_files,
                    move |replace_decision| {
                        match replace_decision {
                            ReplaceDecision::Replace => {
                                // Продолжаем перемещение с заменой
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone);
                                // Переходим к следующему файлу
                                Self::process_move_files_sequentially(source_paths_clone.clone(), target_dir_clone.clone(), source_panel_clone.clone(), target_panel_clone.clone(), index + 1, false);
                            },
                            ReplaceDecision::ReplaceAll => {
                                // Включаем режим "Заменить все" и перемещаем текущий файл
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone);
                                // Переходим к следующему файлу в режиме "Заменить все"
                                Self::process_move_files_sequentially(source_paths_clone.clone(), target_dir_clone.clone(), source_panel_clone.clone(), target_panel_clone.clone(), index + 1, true);
                            },
                            ReplaceDecision::Skip => {
                                // Пропускаем файл, переходим к следующему
                                Self::process_move_files_sequentially(source_paths_clone.clone(), target_dir_clone.clone(), source_panel_clone.clone(), target_panel_clone.clone(), index + 1, false);
                            },
                            ReplaceDecision::Cancel => {
                                // Отменяем всю операцию
                                return;
                            }
                        }
                    }
                );
            }
            return;
        }

        // Файл не существует, просто перемещаем
        Self::perform_move_operation(source_path, &target_dir, &source_panel, &target_panel);

        // Переходим к следующему файлу
        Self::process_move_files_sequentially(source_paths, target_dir, source_panel, target_panel, index + 1, replace_all_mode);
    }

    pub(crate) fn move_file(source_path: &Path, target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
        // Получаем родительское окно
        let parent_window = target_panel.widget()
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok())
            .or_else(|| {
                target_panel.widget()
                    .ancestor(gtk::Window::static_type())
                    .and_then(|w| w.downcast::<gtk::Window>().ok())
            });

        if !source_path.exists() {
            let message = format!("Файл или директория не существует:\n{}", source_path.display());
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                Self::show_error_dialog(&window, "Ошибка перемещения", &message);
            }
            return;
        }

        let file_name = source_path.file_name().unwrap();
        let target_path = target_dir.join(file_name);

        if target_path.exists() {
            // Показываем диалог замены файла
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                let source_path_clone = source_path.to_path_buf();
                let target_dir_clone = target_dir.to_path_buf();
                let source_panel_clone = source_panel.clone();
                let target_panel_clone = target_panel.clone();

                Self::show_replace_dialog(
                    &window,
                    &source_path,
                    &target_path,
                    "перемещения",
                    false, // Для единичного файла не показываем "Заменить все"
                    move |replace_decision| {
                        match replace_decision {
                            ReplaceDecision::Replace => {
                                // Продолжаем перемещение с заменой
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone);
                            },
                            ReplaceDecision::ReplaceAll => {
                                // Для единичного файла ReplaceAll работает как Replace
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone);
                            },
                            ReplaceDecision::Skip => {
                                // Пропускаем файл
                                return;
                            },
                            ReplaceDecision::Cancel => {
                                // Отменяем операцию
                                return;
                            }
                        }
                    }
                );
            }
            return;
        }

        Self::perform_move_operation(source_path, target_dir, source_panel, target_panel);
    }

    // Выполнение операции перемещения (выделено в отдельную функцию)
    pub(crate) fn perform_move_operation(
        source_path: &Path,
        target_dir: &Path,
        source_panel: &Rc<FilePanel>,
        target_panel: &Rc<FilePanel>
    ) {
        let parent_window = target_panel.widget()
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok())
            .or_else(|| {
                target_panel.widget()
                    .ancestor(gtk::Window::static_type())
                    .and_then(|w| w.downcast::<gtk::Window>().ok())
            });

        let parent_window = match parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
            Some(window) => window,
            None => {
                warn!("Failed to get parent window for move operation");
                return;
            }
        };

        let target_path = target_dir.join(source_path.file_name().unwrap());

        // Оптимизация: на одном томе используем fs::rename() (атомарно и мгновенно)
        if is_same_device(source_path, target_dir) {
            let source_path_clone = source_path.to_path_buf();
            let target_path_clone = target_path.clone();

            crate::thread_pool::spawn(move || {
                let result = std::fs::rename(&source_path_clone, &target_path_clone);
                glib::idle_add_once(move || {
                    match result {
                        Ok(()) => {
                            info!(
                                source = %source_path_clone.display(),
                                target = %target_path_clone.display(),
                                "File/directory moved via rename"
                            );
                        }
                        Err(err) => {
                            error!(
                                source = %source_path_clone.display(),
                                target = %target_path_clone.display(),
                                error = %err,
                                "rename() failed on same device"
                            );
                        }
                    }
                });
            });

            // Обновляем панели с задержкой (rename мгновенен, но ждём завершения thread)
            glib::timeout_add_seconds_local(1, {
                let source_panel_refresh = source_panel.clone();
                let target_panel_refresh = target_panel.clone();
                move || {
                    source_panel_refresh.refresh();
                    target_panel_refresh.refresh();
                    glib::ControlFlow::Break
                }
            });
            return;
        }

        // Разные тома — copy + delete с прогрессом
        let file_name = source_path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let progress_dialog = ProgressDialog::new(
            &parent_window,
            "Перемещение файла",
            &file_name,
        );

        let progress_reporter = progress_dialog.get_reporter();
        progress_dialog.show();

        let copy_manager = CopyManager::new(progress_reporter);

        let source_path_clone = source_path.to_path_buf();

        if source_path.is_dir() {
            copy_manager.copy_directory_async(
                source_path_clone.clone(),
                target_path.clone(),
                SymlinkMode::Preserve,
                move |result| {
                    match result {
                        Ok(()) => {
                            match std::fs::remove_dir_all(&source_path_clone) {
                                Ok(()) => {
                                    info!(
                                        source = %source_path_clone.display(),
                                        target = %target_path.display(),
                                        "Directory moved (copy+delete)"
                                    );
                                }
                                Err(err) => {
                                    warn!(
                                        source = %source_path_clone.display(),
                                        error = %err,
                                        "Directory copied but failed to remove source"
                                    );
                                    if let Err(e) = std::fs::remove_dir_all(&target_path) {
                                        warn!(
                                            path = %target_path.display(),
                                            error = %e,
                                            "Failed to remove target directory during rollback"
                                        );
                                    }
                                }
                            }
                        }
                        Err(ref error) if error.is_cancelled() => {
                            debug!("Directory move cancelled");
                        }
                        Err(error) => {
                            error!(error = %error, "Directory move failed");
                        }
                    }
                }
            );
        } else {
            copy_manager.copy_file_async(
                source_path_clone.clone(),
                target_path.clone(),
                move |result| {
                    match result {
                        Ok(()) => {
                            match std::fs::remove_file(&source_path_clone) {
                                Ok(()) => {
                                    info!(
                                        source = %source_path_clone.display(),
                                        target = %target_path.display(),
                                        "File moved (copy+delete)"
                                    );
                                }
                                Err(err) => {
                                    warn!(
                                        source = %source_path_clone.display(),
                                        error = %err,
                                        "File copied but failed to remove source"
                                    );
                                    if let Err(e) = std::fs::remove_file(&target_path) {
                                        warn!(
                                            path = %target_path.display(),
                                            error = %e,
                                            "Failed to remove target file during rollback"
                                        );
                                    }
                                }
                            }
                        }
                        Err(ref error) if error.is_cancelled() => {
                            debug!("File move cancelled");
                        }
                        Err(error) => {
                            error!(error = %error, "File move failed");
                        }
                    }
                }
            );
        }

        // Обновляем обе панели после запуска операции
        glib::timeout_add_seconds_local(1, {
            let source_panel_refresh = source_panel.clone();
            let target_panel_refresh = target_panel.clone();
            move || {
                source_panel_refresh.refresh();
                target_panel_refresh.refresh();
                glib::ControlFlow::Break
            }
        });
    }
}

/// Проверяет, находятся ли source и target на одном устройстве (разделе).
#[cfg(unix)]
fn is_same_device(src: &Path, dst_parent: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (src.metadata(), dst_parent.metadata()) {
        (Ok(s), Ok(d)) => s.dev() == d.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_same_device(_src: &Path, _dst_parent: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn same_device_in_tmpdir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("test.txt");
        std::fs::write(&file, "hello").unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir(&sub).unwrap();

        assert!(is_same_device(&file, &sub));
    }

    #[cfg(unix)]
    #[test]
    fn same_device_nonexistent_returns_false() {
        let tmp = tempfile::TempDir::new().unwrap();
        let nonexistent = tmp.path().join("no_such_file");
        assert!(!is_same_device(&nonexistent, tmp.path()));
    }
}
