use gtk::prelude::*;
use gtk::{ApplicationWindow, Window, Switch};
use gtk::glib;
use std::rc::Rc;
use std::cell::RefCell;
use std::path::Path;
use crate::file_panel::FilePanel;
use crate::progress_dialog::{ProgressDialog, MultiFileProgressDialog};
use crate::copy_manager::CopyManager;

use super::AppWindow;
use super::checksum::ChecksumResult;
use super::replace_dialog::ReplaceDecision;

impl AppWindow {
    pub(crate) fn show_copy_dialog_multiple(parent_window: &ApplicationWindow, source_paths: &[std::path::PathBuf], target_dir: &std::path::Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
        let count = source_paths.len();
        let files_text = if count == 1 {
            let file_name = source_paths[0].file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new(""))
                .to_string_lossy()
                .to_string();
            let file_type = if source_paths[0].is_dir() { "папку" } else { "файл" };
            format!("{} \"{}\"", file_type, file_name)
        } else {
            format!("{} элементов", count)
        };

        // Создаем диалоговое окно для копирования
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title("Копировать файлы")
            .default_width(500)
            .default_height(300)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Информационная метка
        let info_label = gtk::Label::new(Some(&format!("Копировать {} в:", files_text)));
        info_label.set_halign(gtk::Align::Start);
        main_box.append(&info_label);

        // Путь назначения
        let path_frame = gtk::Frame::new(Some("Путь назначения"));
        let path_label = gtk::Label::new(Some(&target_dir.display().to_string()));
        path_label.set_halign(gtk::Align::Start);
        path_label.set_margin_top(8);
        path_label.set_margin_bottom(8);
        path_label.set_margin_start(12);
        path_label.set_margin_end(12);
        path_label.set_wrap(true);
        path_label.add_css_class("monospace");
        path_frame.set_child(Some(&path_label));
        main_box.append(&path_frame);

        // Список файлов (если их больше 1)
        if count > 1 {
            let files_frame = gtk::Frame::new(Some("Файлы для копирования"));
            let scrolled = gtk::ScrolledWindow::new();
            scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
            scrolled.set_max_content_height(100);

            let files_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
            files_box.set_margin_top(8);
            files_box.set_margin_bottom(8);
            files_box.set_margin_start(12);
            files_box.set_margin_end(12);

            for source_path in source_paths {
                let file_name = source_path.file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new(""))
                    .to_string_lossy()
                    .to_string();
                let file_label = gtk::Label::new(Some(&file_name));
                file_label.set_halign(gtk::Align::Start);
                file_label.add_css_class("monospace");
                files_box.append(&file_label);
            }

            scrolled.set_child(Some(&files_box));
            files_frame.set_child(Some(&scrolled));
            main_box.append(&files_frame);
        }

        // Переключатель проверки контрольных сумм
        let checksum_frame = gtk::Frame::new(Some("Параметры копирования"));
        let checksum_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        checksum_box.set_margin_top(8);
        checksum_box.set_margin_bottom(8);
        checksum_box.set_margin_start(12);
        checksum_box.set_margin_end(12);

        let checksum_label = gtk::Label::new(Some("Проверить контрольные суммы после копирования (MD5):"));
        checksum_label.set_halign(gtk::Align::Start);
        checksum_label.set_hexpand(true);

        let checksum_switch = Switch::new();
        checksum_switch.set_active(false);
        checksum_switch.set_tooltip_text(Some("Включить проверку целостности файлов с помощью MD5"));

        checksum_box.append(&checksum_label);
        checksum_box.append(&checksum_switch);
        checksum_frame.set_child(Some(&checksum_box));
        main_box.append(&checksum_frame);

        // Контейнер для кнопок
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        button_box.set_halign(gtk::Align::End);

        let cancel_button = gtk::Button::with_label("Отмена");
        let copy_button = gtk::Button::with_label("Копировать");
        copy_button.add_css_class("suggested-action");

        button_box.append(&cancel_button);
        button_box.append(&copy_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));

        let source_paths_clone = source_paths.to_vec();
        let target_dir_clone = target_dir.to_path_buf();
        let source_panel_clone = source_panel.clone();
        let target_panel_clone = target_panel.clone();
        let dialog_window_clone = dialog_window.clone();
        let checksum_switch_clone = checksum_switch.clone();
        let parent_window_clone = parent_window.clone();

        // Обработчик кнопки "Копировать"
        copy_button.connect_clicked(move |_| {
            let verify_checksums = checksum_switch_clone.is_active();

            // Используем новую последовательную функцию для обработки конфликтов
            Self::copy_files_multiple_sequential(
                &source_paths_clone,
                &target_dir_clone,
                &source_panel_clone,
                &target_panel_clone,
                verify_checksums,
                &parent_window_clone
            );

            dialog_window_clone.close();
        });

        // Обработчик кнопки "Отмена"
        let dialog_window_for_cancel = dialog_window.clone();
        cancel_button.connect_clicked(move |_| {
            dialog_window_for_cancel.close();
        });

        // Показываем окно
        dialog_window.present();
        copy_button.grab_focus();
    }

    pub(crate) fn show_copy_dialog(parent_window: &ApplicationWindow, source_path: &Path, target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
        let file_name = source_path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new(""))
            .to_string_lossy()
            .to_string();

        let file_type = if source_path.is_dir() { "папку" } else { "файл" };

        // Создаем диалоговое окно для копирования
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(&format!("Копировать {}", file_type))
            .default_width(500)
            .default_height(200)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Информационная метка
        let info_label = gtk::Label::new(Some(&format!("Копировать {} \"{}\" в:", file_type, file_name)));
        info_label.set_halign(gtk::Align::Start);
        main_box.append(&info_label);

        // Путь назначения
        let path_frame = gtk::Frame::new(Some("Путь назначения"));
        let path_label = gtk::Label::new(Some(&target_dir.display().to_string()));
        path_label.set_halign(gtk::Align::Start);
        path_label.set_margin_top(8);
        path_label.set_margin_bottom(8);
        path_label.set_margin_start(12);
        path_label.set_margin_end(12);
        path_label.set_wrap(true);
        path_label.add_css_class("monospace");
        path_frame.set_child(Some(&path_label));
        main_box.append(&path_frame);

        // Контейнер для кнопок
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        button_box.set_halign(gtk::Align::End);

        let cancel_button = gtk::Button::with_label("Отмена");
        let copy_button = gtk::Button::with_label("Копировать");
        copy_button.add_css_class("suggested-action");

        button_box.append(&cancel_button);
        button_box.append(&copy_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));

        let source_path_clone = source_path.to_path_buf();
        let target_dir_clone = target_dir.to_path_buf();
        let source_panel_clone = source_panel.clone();
        let target_panel_clone = target_panel.clone();
        let dialog_window_clone = dialog_window.clone();
        let parent_window_clone = parent_window.clone();

        // Обработчик кнопки "Копировать"
        copy_button.connect_clicked(move |_| {
            // Для простого диалога копирования не проверяем контрольные суммы
            Self::copy_file_with_checksum(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone, false, &parent_window_clone);
            dialog_window_clone.close();
        });

        // Обработчик кнопки "Отмена"
        let dialog_window_for_cancel = dialog_window.clone();
        cancel_button.connect_clicked(move |_| {
            dialog_window_for_cancel.close();
        });

        // Показываем окно
        dialog_window.present();
        copy_button.grab_focus();
    }

    pub(crate) fn copy_file(source_path: &Path, target_dir: &Path, _source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
        // Создаем окно для отображения ошибок - получаем его из target_panel
        let parent_window = target_panel.widget()
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok())
            .or_else(|| {
                // Резервный способ получения родительского окна
                target_panel.widget()
                    .ancestor(gtk::Window::static_type())
                    .and_then(|w| w.downcast::<gtk::Window>().ok())
            });

        if !source_path.exists() {
            let message = format!("Файл или директория не существует:\n{}", source_path.display());
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                Self::show_error_dialog(&window, "Ошибка копирования", &message);
            }
            return;
        }

        let file_name = source_path.file_name().unwrap();
        let target_path = target_dir.join(file_name);

        if target_path.exists() {
            let message = format!(
                "Файл или директория с таким именем уже существует в целевой директории:\n{}",
                target_path.display()
            );
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                Self::show_error_dialog(&window, "Ошибка копирования", &message);
            }
            return;
        }

        if source_path.is_dir() {
            // Копирование директории рекурсивно
            match Self::copy_directory_recursive(source_path, &target_path) {
                Ok(()) => {
                    println!("Директория скопирована: {:?} -> {:?}", source_path, target_path);
                    // Обновляем целевую панель
                    target_panel.refresh();
                }
                Err(err) => {
                    let message = format!(
                        "Не удалось скопировать директорию:\n{}\n\nОшибка: {}",
                        source_path.display(),
                        err
                    );
                    if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                        Self::show_error_dialog(&window, "Ошибка копирования", &message);
                    }
                }
            }
        } else {
            // Копирование файла
            match std::fs::copy(source_path, &target_path) {
                Ok(bytes_copied) => {
                    println!("Скопировано {} байт: {:?} -> {:?}", bytes_copied, source_path, target_path);
                    // Обновляем целевую панель
                    target_panel.refresh();
                }
                Err(err) => {
                    let message = format!(
                        "Не удалось скопировать файл:\n{}\n\nОшибка: {}",
                        source_path.display(),
                        err
                    );
                    if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                        Self::show_error_dialog(&window, "Ошибка копирования", &message);
                    }
                }
            }
        }
    }

    pub(crate) fn copy_directory_recursive(source: &Path, target: &Path) -> std::io::Result<()> {
        // Создаем целевую директорию
        std::fs::create_dir_all(target)?;

        // Читаем содержимое исходной директории
        let entries = std::fs::read_dir(source)?;

        for entry in entries {
            let entry = entry?;
            let source_path = entry.path();
            let file_name = entry.file_name();
            let target_path = target.join(file_name);

            if source_path.is_dir() {
                // Рекурсивно копируем поддиректории
                Self::copy_directory_recursive(&source_path, &target_path)?;
            } else {
                // Копируем файл
                std::fs::copy(&source_path, &target_path)?;
            }
        }

        Ok(())
    }

    pub(crate) fn copy_directory_recursive_with_checksum(source: &Path, target: &Path, verify_checksums: bool) -> std::io::Result<Vec<ChecksumResult>> {
        // Создаем целевую директорию
        std::fs::create_dir_all(target)?;

        let mut checksum_results = Vec::new();

        // Читаем содержимое исходной директории
        let entries = std::fs::read_dir(source)?;

        for entry in entries {
            let entry = entry?;
            let source_path = entry.path();
            let file_name = entry.file_name();
            let target_path = target.join(file_name);

            if source_path.is_dir() {
                // Рекурсивно копируем поддиректории
                let mut sub_results = Self::copy_directory_recursive_with_checksum(&source_path, &target_path, verify_checksums)?;
                checksum_results.append(&mut sub_results);
            } else {
                // Копируем файл
                let source_checksum = if verify_checksums {
                    match Self::calculate_md5_checksum(&source_path) {
                        Ok(checksum) => Some(checksum),
                        Err(err) => {
                            checksum_results.push(ChecksumResult {
                                source_path: source_path.clone(),
                                target_path: target_path.clone(),
                                source_checksum: None,
                                target_checksum: None,
                                checksums_match: false,
                                error_message: Some(format!("Ошибка вычисления контрольной суммы исходного файла: {}", err)),
                            });
                            continue;
                        }
                    }
                } else {
                    None
                };

                // Копируем файл
                match std::fs::copy(&source_path, &target_path) {
                    Ok(_) => {
                        if let Some(source_checksum) = source_checksum {
                            // Проверяем контрольную сумму скопированного файла
                            match Self::calculate_md5_checksum(&target_path) {
                                Ok(target_checksum) => {
                                    let checksums_match = source_checksum == target_checksum;
                                    checksum_results.push(ChecksumResult {
                                        source_path: source_path.clone(),
                                        target_path: target_path.clone(),
                                        source_checksum: Some(source_checksum),
                                        target_checksum: Some(target_checksum),
                                        checksums_match,
                                        error_message: None,
                                    });
                                }
                                Err(err) => {
                                    checksum_results.push(ChecksumResult {
                                        source_path: source_path.clone(),
                                        target_path: target_path.clone(),
                                        source_checksum: Some(source_checksum),
                                        target_checksum: None,
                                        checksums_match: false,
                                        error_message: Some(format!("Ошибка вычисления контрольной суммы скопированного файла: {}", err)),
                                    });
                                }
                            }
                        }
                    }
                    Err(err) => {
                        return Err(err);
                    }
                }
            }
        }

        Ok(checksum_results)
    }

    pub(crate) fn copy_files_multiple_sequential(source_paths: &[std::path::PathBuf], target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>, verify_checksums: bool, parent_window: &ApplicationWindow) {
        // Новая реализация с единым прогресс-диалогом
        Self::perform_multiple_copy_operation(source_paths, target_dir, source_panel, target_panel, verify_checksums, parent_window);
    }

    pub(crate) fn process_copy_files_sequentially(
        source_paths: Vec<std::path::PathBuf>,
        target_dir: std::path::PathBuf,
        source_panel: Rc<FilePanel>,
        target_panel: Rc<FilePanel>,
        parent_window: ApplicationWindow,
        index: usize,
        replace_all_mode: bool,
        verify_checksums: bool,
        accumulated_checksum_results: Rc<RefCell<Vec<ChecksumResult>>>
    ) {
        if index >= source_paths.len() {
            // Все файлы обработаны - показываем результаты контрольных сумм если есть
            let results = accumulated_checksum_results.borrow();
            if verify_checksums && !results.is_empty() {
                Self::show_multiple_files_checksum_verification_dialog(
                    &parent_window,
                    &source_paths,
                    &target_dir,
                    results.clone(),
                );
            }
            return;
        }

        let source_path = &source_paths[index];

        if !source_path.exists() {
            let message = format!("Файл или директория не существует:\n{}", source_path.display());
            Self::show_error_dialog(&parent_window, "Ошибка копирования", &message);
            // Переходим к следующему файлу
            Self::process_copy_files_sequentially(source_paths, target_dir, source_panel, target_panel, parent_window, index + 1, replace_all_mode, verify_checksums, accumulated_checksum_results);
            return;
        }

        let file_name = source_path.file_name().unwrap();
        let target_path = target_dir.join(file_name);

        if target_path.exists() {
            if replace_all_mode {
                // В режиме "Заменить все" - просто заменяем без диалога
                if let Some(mut new_results) = Self::perform_copy_operation_with_results(source_path, &target_dir, &source_panel, &target_panel, verify_checksums, &parent_window) {
                    accumulated_checksum_results.borrow_mut().append(&mut new_results);
                }
                // Переходим к следующему файлу
                Self::process_copy_files_sequentially(source_paths, target_dir, source_panel, target_panel, parent_window, index + 1, replace_all_mode, verify_checksums, accumulated_checksum_results);
                return;
            }

            // Показываем диалог замены файла
            let source_path_clone = source_path.clone();
            let target_dir_clone = target_dir.clone();
            let source_panel_clone = source_panel.clone();
            let target_panel_clone = target_panel.clone();
            let source_paths_clone = source_paths.clone();
            let parent_window_clone = parent_window.clone();

            // Показываем кнопку "Заменить все" только если есть еще файлы для обработки
            let has_more_files = index + 1 < source_paths.len();
            let accumulated_results_for_callback = accumulated_checksum_results.clone();

            Self::show_replace_dialog(
                &parent_window,
                &source_path,
                &target_path,
                "копирования",
                has_more_files,
                move |replace_decision| {
                    match replace_decision {
                        ReplaceDecision::Replace => {
                            // Продолжаем копирование с заменой
                            if let Some(mut new_results) = Self::perform_copy_operation_with_results(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone, verify_checksums, &parent_window_clone) {
                                accumulated_results_for_callback.borrow_mut().append(&mut new_results);
                            }
                            // Переходим к следующему файлу
                            Self::process_copy_files_sequentially(source_paths_clone.clone(), target_dir_clone.clone(), source_panel_clone.clone(), target_panel_clone.clone(), parent_window_clone.clone(), index + 1, false, verify_checksums, accumulated_results_for_callback.clone());
                        },
                        ReplaceDecision::ReplaceAll => {
                            // Включаем режим "Заменить все" и копируем текущий файл
                            if let Some(mut new_results) = Self::perform_copy_operation_with_results(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone, verify_checksums, &parent_window_clone) {
                                accumulated_results_for_callback.borrow_mut().append(&mut new_results);
                            }
                            // Переходим к следующему файлу в режиме "Заменить все"
                            Self::process_copy_files_sequentially(source_paths_clone.clone(), target_dir_clone.clone(), source_panel_clone.clone(), target_panel_clone.clone(), parent_window_clone.clone(), index + 1, true, verify_checksums, accumulated_results_for_callback.clone());
                        },
                        ReplaceDecision::Skip => {
                            // Пропускаем файл, переходим к следующему
                            Self::process_copy_files_sequentially(source_paths_clone.clone(), target_dir_clone.clone(), source_panel_clone.clone(), target_panel_clone.clone(), parent_window_clone.clone(), index + 1, false, verify_checksums, accumulated_results_for_callback.clone());
                        },
                        ReplaceDecision::Cancel => {
                            // Отменяем всю операцию
                            return;
                        }
                    }
                }
            );
            return;
        }

        // Файл не существует, просто копируем
        if let Some(mut new_results) = Self::perform_copy_operation_with_results(source_path, &target_dir, &source_panel, &target_panel, verify_checksums, &parent_window) {
            accumulated_checksum_results.borrow_mut().append(&mut new_results);
        }

        // Переходим к следующему файлу
        Self::process_copy_files_sequentially(source_paths, target_dir, source_panel, target_panel, parent_window, index + 1, replace_all_mode, verify_checksums, accumulated_checksum_results);
    }

    // Копирование файла с опциональной проверкой контрольных сумм
    pub(crate) fn copy_file_with_checksum(source_path: &Path, target_dir: &Path, _source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>, verify_checksums: bool, parent_window: &ApplicationWindow) {
        // Создаем окно для отображения ошибок - получаем его из target_panel
        let parent_window_for_errors = target_panel.widget()
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok())
            .or_else(|| {
                // Резервный способ получения родительского окна
                target_panel.widget()
                    .ancestor(gtk::Window::static_type())
                    .and_then(|w| w.downcast::<gtk::Window>().ok())
            });

        if !source_path.exists() {
            let message = format!("Файл или директория не существует:\n{}", source_path.display());
            if let Some(window) = parent_window_for_errors.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                Self::show_error_dialog(&window, "Ошибка копирования", &message);
            }
            return;
        }

        let file_name = source_path.file_name().unwrap();
        let target_path = target_dir.join(file_name);

        if target_path.exists() {
            // Клонируем данные для использования в callback
            let source_path_clone = source_path.to_path_buf();
            let target_dir_clone = target_dir.to_path_buf();
            let source_panel_clone = _source_panel.clone();
            let target_panel_clone = target_panel.clone();
            let parent_window_clone = parent_window.clone();

            // Показываем диалог замены файла
            Self::show_replace_dialog(
                parent_window,
                &source_path,
                &target_path,
                "копирования",
                false, // Для единичных файлов не показываем "Заменить все"
                move |replace_decision| {
                    match replace_decision {
                        ReplaceDecision::Replace => {
                            // Продолжаем копирование с заменой
                            Self::perform_copy_operation(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone, verify_checksums, &parent_window_clone);
                        },
                        ReplaceDecision::ReplaceAll => {
                            // Для единичного файла ReplaceAll работает как Replace
                            Self::perform_copy_operation(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone, verify_checksums, &parent_window_clone);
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
            return;
        }

        Self::perform_copy_operation(source_path, target_dir, _source_panel, target_panel, verify_checksums, parent_window);
    }

    // Выполнение операции копирования с возвратом результатов проверки контрольных сумм
    pub(crate) fn perform_copy_operation_with_results(
        source_path: &Path,
        target_dir: &Path,
        _source_panel: &Rc<FilePanel>,
        target_panel: &Rc<FilePanel>,
        verify_checksums: bool,
        parent_window: &ApplicationWindow
    ) -> Option<Vec<ChecksumResult>> {
        // Используем обычную функцию копирования с прогресс-баром
        // Для результатов с контрольными суммами мы пока используем синхронное копирование
        // TODO: В будущем можно добавить асинхронную версию с возвратом результатов

        Self::perform_copy_operation(source_path, target_dir, _source_panel, target_panel, verify_checksums, parent_window);

        // Возвращаем пустой результат, так как асинхронная версия обрабатывает результаты внутри
        None
    }

    // Выполнение операции копирования с прогресс-баром
    pub(crate) fn perform_copy_operation(
        source_path: &Path,
        target_dir: &Path,
        _source_panel: &Rc<FilePanel>,
        target_panel: &Rc<FilePanel>,
        verify_checksums: bool,
        parent_window: &ApplicationWindow
    ) {
        let file_name = source_path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        // Создаём прогресс-диалог
        let progress_dialog = ProgressDialog::new(
            parent_window,
            "Копирование файла",
            &file_name,
        );

        // Получаем reporter из диалога и показываем диалог
        let progress_reporter = progress_dialog.get_reporter();
        progress_dialog.show();

        // Создаём менеджер копирования с reporter
        let copy_manager = CopyManager::new(progress_reporter);

        let target_path = target_dir.join(source_path.file_name().unwrap());
        let source_path_clone = source_path.to_path_buf();

        if source_path.is_dir() {
            // Копирование директории
            copy_manager.copy_directory_async(
                source_path_clone,
                target_path,
                move |result| {
                    // Логгируем результат
                    if result.is_ok() {
                        println!("✓ Директория успешно скопирована");
                    } else if let Err(error) = result {
                        if error.kind() != std::io::ErrorKind::Interrupted {
                            println!("✗ Ошибка копирования директории: {}", error);
                        }
                    }
                }
            );
        } else {
            // Копирование файла
            copy_manager.copy_file_async(
                source_path_clone.clone(),
                target_path.clone(),
                move |result| {
                    match result {
                        Ok(()) => {
                            println!("✓ Файл успешно скопирован");

                            // Если нужно проверить контрольные суммы
                            if verify_checksums {
                                let source_path_for_checksum = source_path_clone.clone();
                                let target_path_for_checksum = target_path.clone();

                                std::thread::spawn(move || {
                                    let source_checksum = Self::calculate_md5_checksum(&source_path_for_checksum);
                                    let target_checksum = Self::calculate_md5_checksum(&target_path_for_checksum);

                                    // Выводим результат в консоль
                                    match (source_checksum, target_checksum) {
                                        (Ok(source), Ok(target)) => {
                                            let checksums_match = source == target;
                                            if checksums_match {
                                                println!("✓ Контрольные суммы совпадают для файла: {:?}", source_path_for_checksum);
                                            } else {
                                                println!("✗ Контрольные суммы НЕ совпадают для файла: {:?}", source_path_for_checksum);
                                                println!("  Исходный: {}", source);
                                                println!("  Целевой:  {}", target);
                                            }
                                        }
                                        (Err(e), _) | (_, Err(e)) => {
                                            println!("Ошибка проверки контрольной суммы: {}", e);
                                        }
                                    }
                                });
                            }
                        }
                        Err(error) => {
                            if error.kind() != std::io::ErrorKind::Interrupted {
                                println!("✗ Ошибка копирования файла: {}", error);
                            }
                        }
                    }
                }
            );
        }

        // Обновляем целевую панель после запуска операции
        // (рефреш произойдет после завершения операции через некоторое время)
        glib::timeout_add_seconds_local(1, {
            let target_panel_refresh = target_panel.clone();
            move || {
                target_panel_refresh.refresh();
                glib::ControlFlow::Break
            }
        });
    }

    // Новая функция для копирования множественных файлов с многофайловым прогресс-диалогом
    pub(crate) fn perform_multiple_copy_operation(
        source_paths: &[std::path::PathBuf],
        target_dir: &Path,
        _source_panel: &Rc<FilePanel>,
        target_panel: &Rc<FilePanel>,
        verify_checksums: bool,
        parent_window: &ApplicationWindow
    ) {
        // Сначала проверяем конфликты файлов перед началом операции копирования
        Self::check_file_conflicts_and_copy(
            source_paths,
            target_dir,
            _source_panel,
            target_panel,
            verify_checksums,
            parent_window
        );
    }

    // Проверка конфликтов файлов и запуск копирования после разрешения
    pub(crate) fn check_file_conflicts_and_copy(
        source_paths: &[std::path::PathBuf],
        target_dir: &Path,
        _source_panel: &Rc<FilePanel>,
        target_panel: &Rc<FilePanel>,
        verify_checksums: bool,
        parent_window: &ApplicationWindow
    ) {
        // Проверяем каждый файл на конфликты
        for (index, source_path) in source_paths.iter().enumerate() {
            if !source_path.exists() {
                let message = format!("Файл или директория не существует:\n{}", source_path.display());
                Self::show_error_dialog(parent_window, "Ошибка копирования", &message);
                continue;
            }

            let file_name = source_path.file_name().unwrap();
            let target_path = target_dir.join(file_name);

            if target_path.exists() {
                // Показываем диалог замены файла
                let target_dir_clone = target_dir.to_path_buf();
                let source_panel_clone = _source_panel.clone();
                let target_panel_clone = target_panel.clone();
                let source_paths_clone = source_paths.to_vec();
                let parent_window_clone = parent_window.clone();

                // Показываем кнопку "Заменить все" только если есть еще файлы для обработки
                let has_more_files = index + 1 < source_paths.len();

                Self::show_replace_dialog(
                    parent_window,
                    &source_path,
                    &target_path,
                    "копирования",
                    has_more_files,
                    move |replace_decision| {
                        match replace_decision {
                            ReplaceDecision::Replace => {
                                // Продолжаем копирование с заменой этого файла
                                Self::start_actual_copy_operation(
                                    &source_paths_clone,
                                    &target_dir_clone,
                                    &source_panel_clone,
                                    &target_panel_clone,
                                    verify_checksums,
                                    &parent_window_clone
                                );
                            },
                            ReplaceDecision::ReplaceAll => {
                                // Включаем режим "Заменить все" и продолжаем копирование
                                Self::start_actual_copy_operation(
                                    &source_paths_clone,
                                    &target_dir_clone,
                                    &source_panel_clone,
                                    &target_panel_clone,
                                    verify_checksums,
                                    &parent_window_clone
                                );
                            },
                            ReplaceDecision::Skip => {
                                // Пропускаем все файлы
                                return;
                            },
                            ReplaceDecision::Cancel => {
                                // Отменяем всю операцию
                                return;
                            }
                        }
                    }
                );
                return; // Выходим и ждем решения пользователя
            }
        }

        // Если дошли сюда, значит конфликтов нет - запускаем копирование
        Self::start_actual_copy_operation(
            source_paths,
            target_dir,
            _source_panel,
            target_panel,
            verify_checksums,
            parent_window
        );
    }

    // Запуск фактической операции копирования после разрешения конфликтов
    pub(crate) fn start_actual_copy_operation(
        source_paths: &[std::path::PathBuf],
        target_dir: &Path,
        _source_panel: &Rc<FilePanel>,
        target_panel: &Rc<FilePanel>,
        verify_checksums: bool,
        parent_window: &ApplicationWindow
    ) {
        let _count = source_paths.len();

        // Проверяем, есть ли папки среди выбранных файлов
        let has_directories = source_paths.iter().any(|path| path.is_dir());

        if has_directories {
            // Если есть папки, собираем все файлы, включая файлы из папок, для создания прогресс-баров
            let all_files: Vec<String> = match CopyManager::collect_all_files_from_paths(source_paths) {
                Ok(files) => files.into_iter().map(|(_, display_name)| display_name).collect(),
                Err(e) => {
                    println!("Ошибка сбора файлов: {}", e);
                    Self::show_error_dialog(parent_window, "Ошибка", &format!("Не удалось собрать список файлов: {}", e));
                    return;
                }
            };

            // Создаём многофайловый прогресс-диалог с расширенным списком файлов
            let multi_progress_dialog = MultiFileProgressDialog::new(
                parent_window,
                "Копирование файлов",
                &all_files,
            );

            // Получаем reporter из диалога и показываем диалог
            let multi_progress_reporter = multi_progress_dialog.get_reporter();
            multi_progress_dialog.show();

            let source_paths_clone = source_paths.to_vec();
            let target_dir_clone = target_dir.to_path_buf();

            // Клонируем reporter для использования в callback
            let multi_progress_reporter_for_callback = multi_progress_reporter.clone();

            // Запускаем копирование с расширенным прогрессом (включая файлы из папок)
            CopyManager::copy_multiple_with_expanded_progress_async(
                multi_progress_reporter,
                source_paths_clone.clone(),
                target_dir_clone.clone(),
                move |result| {
                    match result {
                        Ok(()) => {
                            println!("✓ Все файлы успешно скопированы ({})", source_paths_clone.len());

                            // Если нужно проверить контрольные суммы
                            Self::handle_checksum_verification_if_needed(
                                source_paths_clone.clone(),
                                target_dir_clone.clone(),
                                verify_checksums,
                                multi_progress_reporter_for_callback.clone(),
                            );
                        }
                        Err(error) => {
                            if error.kind() != std::io::ErrorKind::Interrupted {
                                println!("✗ Ошибка копирования файлов: {}", error);
                            }
                        }
                    }
                }
            );
        } else {
            // Если только файлы, используем старую логику
            let file_names: Vec<String> = source_paths.iter()
                .map(|path| path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string())
                .collect();

            let multi_progress_dialog = MultiFileProgressDialog::new(
                parent_window,
                "Копирование файлов",
                &file_names,
            );

            // Получаем reporter из диалога и показываем диалог
            let multi_progress_reporter = multi_progress_dialog.get_reporter();
            multi_progress_dialog.show();

            let source_paths_clone = source_paths.to_vec();
            let target_dir_clone = target_dir.to_path_buf();

            // Клонируем reporter для использования в callback
            let multi_progress_reporter_for_callback = multi_progress_reporter.clone();

            // Запускаем копирование с индивидуальным прогрессом для каждого файла
            CopyManager::copy_multiple_with_individual_progress_async(
                multi_progress_reporter,
                source_paths_clone.clone(),
                target_dir_clone.clone(),
                move |result| {
                    match result {
                        Ok(()) => {
                            println!("✓ Все файлы успешно скопированы ({})", source_paths_clone.len());

                            // Если нужно проверить контрольные суммы
                            Self::handle_checksum_verification_if_needed(
                                source_paths_clone.clone(),
                                target_dir_clone.clone(),
                                verify_checksums,
                                multi_progress_reporter_for_callback.clone(),
                            );
                        }
                        Err(error) => {
                            if error.kind() != std::io::ErrorKind::Interrupted {
                                println!("✗ Ошибка копирования файлов: {}", error);
                            }
                        }
                    }
                }
            );
        }

        // Обновляем целевую панель после запуска операции
        glib::timeout_add_seconds_local(1, {
            let target_panel_refresh = target_panel.clone();
            move || {
                target_panel_refresh.refresh();
                glib::ControlFlow::Break
            }
        });
    }

    // Копирование нескольких файлов с опциональной проверкой контрольных сумм
    pub(crate) fn copy_files_multiple_with_checksum(source_paths: &[std::path::PathBuf], target_dir: &Path, _source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>, verify_checksums: bool, parent_window: &ApplicationWindow) {
        let mut all_checksum_results = Vec::new();
        let mut _has_errors = false;

        for source_path in source_paths {
            // Создаем окно для отображения ошибок - получаем его из target_panel
            let parent_window_for_errors = target_panel.widget()
                .root()
                .and_then(|root| root.downcast::<gtk::Window>().ok())
                .or_else(|| {
                    // Резервный способ получения родительского окна
                    target_panel.widget()
                        .ancestor(gtk::Window::static_type())
                        .and_then(|w| w.downcast::<gtk::Window>().ok())
                });

            if !source_path.exists() {
                let message = format!("Файл или директория не существует:\n{}", source_path.display());
                if let Some(window) = parent_window_for_errors.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                    Self::show_error_dialog(&window, "Ошибка копирования", &message);
                }
                _has_errors = true;
                continue;
            }

            let file_name = source_path.file_name().unwrap();
            let target_path = target_dir.join(file_name);

            if target_path.exists() {
                let message = format!(
                    "Файл или директория с таким именем уже существует в целевой директории:\n{}",
                    target_path.display()
                );
                if let Some(window) = parent_window_for_errors.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                    Self::show_error_dialog(&window, "Ошибка копирования", &message);
                }
                _has_errors = true;
                continue;
            }

            if source_path.is_dir() {
                // Копирование директории рекурсивно с опциональной проверкой контрольных сумм
                match Self::copy_directory_recursive_with_checksum(source_path, &target_path, verify_checksums) {
                    Ok(mut checksum_results) => {
                        println!("Директория скопирована: {:?} -> {:?}", source_path, target_path);
                        all_checksum_results.append(&mut checksum_results);
                    }
                    Err(err) => {
                        let message = format!(
                            "Не удалось скопировать директорию:\n{}\n\nОшибка: {}",
                            source_path.display(),
                            err
                        );
                        if let Some(window) = parent_window_for_errors.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                            Self::show_error_dialog(&window, "Ошибка копирования", &message);
                        }
                        _has_errors = true;
                        continue;
                    }
                }
            } else {
                // Копирование файла
                let source_checksum = if verify_checksums {
                    match Self::calculate_md5_checksum(source_path) {
                        Ok(checksum) => Some(checksum),
                        Err(err) => {
                            all_checksum_results.push(ChecksumResult {
                                source_path: source_path.clone(),
                                target_path: target_path.clone(),
                                source_checksum: None,
                                target_checksum: None,
                                checksums_match: false,
                                error_message: Some(format!("Ошибка вычисления контрольной суммы исходного файла: {}", err)),
                            });
                            continue;
                        }
                    }
                } else {
                    None
                };

                match std::fs::copy(source_path, &target_path) {
                    Ok(bytes_copied) => {
                        println!("Скопировано {} байт: {:?} -> {:?}", bytes_copied, source_path, target_path);

                        if let Some(source_checksum) = source_checksum {
                            // Проверяем контрольную сумму скопированного файла
                            match Self::calculate_md5_checksum(&target_path) {
                                Ok(target_checksum) => {
                                    let checksums_match = source_checksum == target_checksum;
                                    all_checksum_results.push(ChecksumResult {
                                        source_path: source_path.clone(),
                                        target_path: target_path.clone(),
                                        source_checksum: Some(source_checksum),
                                        target_checksum: Some(target_checksum),
                                        checksums_match,
                                        error_message: None,
                                    });
                                }
                                Err(err) => {
                                    all_checksum_results.push(ChecksumResult {
                                        source_path: source_path.clone(),
                                        target_path: target_path.clone(),
                                        source_checksum: Some(source_checksum),
                                        target_checksum: None,
                                        checksums_match: false,
                                        error_message: Some(format!("Ошибка вычисления контрольной суммы скопированного файла: {}", err)),
                                    });
                                }
                            }
                        }
                    }
                    Err(err) => {
                        let message = format!(
                            "Не удалось скопировать файл:\n{}\n\nОшибка: {}",
                            source_path.display(),
                            err
                        );
                        if let Some(window) = parent_window_for_errors.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                            Self::show_error_dialog(&window, "Ошибка копирования", &message);
                        }
                        // Не используем переменную has_errors
                        println!("Ошибка копирования: {}", message);
                        continue;
                    }
                }
            }
        }

        // Показываем единый диалог результатов проверки контрольных сумм для всех файлов
        if verify_checksums && !all_checksum_results.is_empty() {
            Self::show_multiple_files_checksum_verification_dialog(
                parent_window,
                source_paths,
                target_dir,
                all_checksum_results,
            );
        }

        // Обновляем целевую панель
        target_panel.refresh();
    }
}
