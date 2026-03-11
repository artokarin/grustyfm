use gtk::prelude::*;
use gtk::{ApplicationWindow, Window};
use std::path::Path;
use std::io::Read;
use md5::Context;
use gtk::glib;

use super::AppWindow;

#[derive(Debug, Clone)]
pub(crate) struct ChecksumResult {
    pub source_path: std::path::PathBuf,
    pub target_path: std::path::PathBuf,
    pub source_checksum: Option<String>,
    pub target_checksum: Option<String>,
    pub checksums_match: bool,
    pub error_message: Option<String>,
}

impl AppWindow {
    // Вычисление MD5 контрольной суммы файла
    pub(crate) fn calculate_md5_checksum(file_path: &Path) -> std::io::Result<String> {
        let mut file = std::fs::File::open(file_path)?;
        let mut context = Context::new();
        let mut buffer = [0; 8192]; // Буфер 8KB для чтения по частям

        loop {
            let bytes_read = file.read(&mut buffer)?;
            if bytes_read == 0 {
                break;
            }
            context.consume(&buffer[..bytes_read]);
        }

        let digest = context.compute();
        Ok(format!("{:x}", digest))
    }

    // Вспомогательная функция для обработки проверки контрольных сумм
    pub(crate) fn handle_checksum_verification_if_needed(
        source_paths_clone: Vec<std::path::PathBuf>,
        target_dir_clone: std::path::PathBuf,
        verify_checksums: bool,
        progress_reporter: crate::progress_dialog::MultiFileProgressReporter,
    ) {
        if verify_checksums {
            std::thread::spawn(move || {
                // Переходим в фазу проверки контрольных сумм
                progress_reporter.start_checksum_phase();

                let mut checksum_results = Vec::new();

                for source_path in &source_paths_clone {
                    if source_path.is_file() {
                        let file_name = source_path.file_name().unwrap().to_string_lossy().to_string();
                        let target_path = target_dir_clone.join(source_path.file_name().unwrap());

                        // Устанавливаем текущий файл для проверки
                        progress_reporter.set_checksum_current_file(&file_name);

                        let source_checksum = Self::calculate_md5_checksum(source_path);
                        let target_checksum = Self::calculate_md5_checksum(&target_path);

                        match (source_checksum, target_checksum) {
                            (Ok(source), Ok(target)) => {
                                let checksums_match = source == target;
                                checksum_results.push(ChecksumResult {
                                    source_path: source_path.clone(),
                                    target_path: target_path.clone(),
                                    source_checksum: Some(source),
                                    target_checksum: Some(target),
                                    checksums_match,
                                    error_message: None,
                                });

                                if checksums_match {
                                    println!("✓ Контрольные суммы совпадают для: {:?}", source_path);
                                } else {
                                    println!("✗ Контрольные суммы НЕ совпадают для: {:?}", source_path);
                                }
                            }
                            (Err(e), _) | (_, Err(e)) => {
                                checksum_results.push(ChecksumResult {
                                    source_path: source_path.clone(),
                                    target_path: target_path.clone(),
                                    source_checksum: None,
                                    target_checksum: None,
                                    checksums_match: false,
                                    error_message: Some(format!("Ошибка проверки контрольной суммы: {}", e)),
                                });
                                println!("Ошибка проверки контрольной суммы для {:?}: {}", source_path, e);
                            }
                        }

                        // Завершаем проверку текущего файла
                        progress_reporter.complete_checksum_file();
                    }
                }

                // Выводим результаты в консоль
                println!("Проверка контрольных сумм завершена для {} файлов", checksum_results.len());
                let successful = checksum_results.iter().filter(|r| r.checksums_match).count();
                let failed = checksum_results.iter().filter(|r| !r.checksums_match).count();
                println!("✓ Успешно: {}, ✗ Ошибки: {}", successful, failed);

                // Показываем диалог с результатами в основном потоке GTK
                if !checksum_results.is_empty() {
                    glib::idle_add_once(move || {
                        Self::show_checksum_results_dialog(
                            &source_paths_clone,
                            &target_dir_clone,
                            checksum_results,
                        );
                    });
                }
            });
        }
    }

    // Показ диалога с результатом проверки контрольных сумм
    pub(crate) fn show_checksum_verification_dialog(
        parent_window: &ApplicationWindow,
        source_path: &Path,
        target_path: &Path,
        source_checksum: &str,
        target_checksum: &str,
        checksums_match: bool,
    ) {
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title("Результат проверки контрольных сумм")
            .default_width(600)
            .default_height(400)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Заголовок с результатом
        let result_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);

        let status_icon = gtk::Image::new();
        if checksums_match {
            status_icon.set_icon_name(Some("emblem-ok-symbolic"));
            status_icon.add_css_class("success");
        } else {
            status_icon.set_icon_name(Some("dialog-error-symbolic"));
            status_icon.add_css_class("error");
        }
        status_icon.set_pixel_size(32);

        let result_label = gtk::Label::new(Some(if checksums_match {
            "Проверка контрольных сумм прошла успешно!"
        } else {
            "ОШИБКА: Контрольные суммы не совпадают!"
        }));
        result_label.add_css_class("heading");
        if checksums_match {
            result_label.add_css_class("success");
        } else {
            result_label.add_css_class("error");
        }

        result_box.append(&status_icon);
        result_box.append(&result_label);
        main_box.append(&result_box);

        // Информация о файлах
        let files_frame = gtk::Frame::new(Some("Информация о файлах"));
        let files_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        files_box.set_margin_top(12);
        files_box.set_margin_bottom(12);
        files_box.set_margin_start(16);
        files_box.set_margin_end(16);

        // Исходный файл
        let source_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let source_title = gtk::Label::new(Some("Исходный файл:"));
        source_title.add_css_class("heading");
        source_title.set_halign(gtk::Align::Start);

        let source_path_label = gtk::Label::new(Some(&source_path.display().to_string()));
        source_path_label.add_css_class("monospace");
        source_path_label.set_halign(gtk::Align::Start);
        source_path_label.set_wrap(true);
        source_path_label.set_selectable(true);

        source_box.append(&source_title);
        source_box.append(&source_path_label);
        files_box.append(&source_box);

        // Целевой файл
        let target_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let target_title = gtk::Label::new(Some("Скопированный файл:"));
        target_title.add_css_class("heading");
        target_title.set_halign(gtk::Align::Start);

        let target_path_label = gtk::Label::new(Some(&target_path.display().to_string()));
        target_path_label.add_css_class("monospace");
        target_path_label.set_halign(gtk::Align::Start);
        target_path_label.set_wrap(true);
        target_path_label.set_selectable(true);

        target_box.append(&target_title);
        target_box.append(&target_path_label);
        files_box.append(&target_box);

        files_frame.set_child(Some(&files_box));
        main_box.append(&files_frame);

        // Контрольные суммы
        let checksums_frame = gtk::Frame::new(Some("Контрольные суммы MD5"));
        let checksums_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        checksums_box.set_margin_top(12);
        checksums_box.set_margin_bottom(12);
        checksums_box.set_margin_start(16);
        checksums_box.set_margin_end(16);

        // Контрольная сумма исходного файла
        let source_checksum_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let source_checksum_title = gtk::Label::new(Some("Исходный файл:"));
        source_checksum_title.set_halign(gtk::Align::Start);

        let source_checksum_label = gtk::Label::new(Some(source_checksum));
        source_checksum_label.add_css_class("monospace");
        source_checksum_label.set_halign(gtk::Align::Start);
        source_checksum_label.set_selectable(true);

        source_checksum_box.append(&source_checksum_title);
        source_checksum_box.append(&source_checksum_label);
        checksums_box.append(&source_checksum_box);

        // Контрольная сумма целевого файла
        let target_checksum_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let target_checksum_title = gtk::Label::new(Some("Скопированный файл:"));
        target_checksum_title.set_halign(gtk::Align::Start);

        let target_checksum_label = gtk::Label::new(Some(target_checksum));
        target_checksum_label.add_css_class("monospace");
        target_checksum_label.set_halign(gtk::Align::Start);
        target_checksum_label.set_selectable(true);

        if checksums_match {
            target_checksum_label.add_css_class("success");
        } else {
            target_checksum_label.add_css_class("error");
        }

        target_checksum_box.append(&target_checksum_title);
        target_checksum_box.append(&target_checksum_label);
        checksums_box.append(&target_checksum_box);

        checksums_frame.set_child(Some(&checksums_box));
        main_box.append(&checksums_frame);

        // Кнопка закрытия
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);

        let close_button = gtk::Button::with_label("Закрыть");
        if checksums_match {
            close_button.add_css_class("suggested-action");
        } else {
            close_button.add_css_class("destructive-action");
        }
        close_button.set_size_request(120, -1);

        let dialog_window_clone = dialog_window.clone();
        close_button.connect_clicked(move |_| {
            dialog_window_clone.destroy();
        });

        button_box.append(&close_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));
        dialog_window.present();
    }

    // Показ диалога с результатами проверки контрольных сумм для директории
    pub(crate) fn show_directory_checksum_verification_dialog(
        parent_window: &ApplicationWindow,
        source_path: &Path,
        target_path: &Path,
        checksum_results: Vec<ChecksumResult>,
    ) {
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title("Результат проверки контрольных сумм директории")
            .default_width(800)
            .default_height(600)
            .resizable(true)
            .build();

        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        let total_files = checksum_results.len();
        let successful_matches = checksum_results.iter().filter(|r| r.checksums_match).count();
        let failed_matches = checksum_results.iter().filter(|r| !r.checksums_match).count();
        let errors = checksum_results.iter().filter(|r| r.error_message.is_some()).count();

        let result_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);

        let status_icon = gtk::Image::new();
        if failed_matches == 0 && errors == 0 {
            status_icon.set_icon_name(Some("emblem-ok-symbolic"));
            status_icon.add_css_class("success");
        } else {
            status_icon.set_icon_name(Some("dialog-error-symbolic"));
            status_icon.add_css_class("error");
        }
        status_icon.set_pixel_size(32);

        let result_label = gtk::Label::new(Some(&format!(
            "Проверка завершена: {} файлов скопировано",
            total_files
        )));
        result_label.add_css_class("heading");

        result_box.append(&status_icon);
        result_box.append(&result_label);
        main_box.append(&result_box);

        // Статистика
        let stats_frame = gtk::Frame::new(Some("Статистика"));
        let stats_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        stats_box.set_margin_top(12);
        stats_box.set_margin_bottom(12);
        stats_box.set_margin_start(16);
        stats_box.set_margin_end(16);

        let stats_labels = vec![
            format!("Всего файлов: {}", total_files),
            format!("Успешно проверено: {}", successful_matches),
            if failed_matches > 0 {
                format!("Ошибки проверки: {}", failed_matches)
            } else {
                "Ошибки проверки: отсутствуют".to_string()
            },
            if errors > 0 {
                format!("Технические ошибки: {}", errors)
            } else {
                "Технические ошибки: отсутствуют".to_string()
            },
        ];

        for (i, stat_text) in stats_labels.iter().enumerate() {
            let stat_label = gtk::Label::new(Some(stat_text));
            stat_label.set_halign(gtk::Align::Start);
            if i == 2 && failed_matches > 0 {
                stat_label.add_css_class("error");
            } else if i == 3 && errors > 0 {
                stat_label.add_css_class("error");
            }
            stats_box.append(&stat_label);
        }

        stats_frame.set_child(Some(&stats_box));
        main_box.append(&stats_frame);

        // Информация о директориях
        let dirs_frame = gtk::Frame::new(Some("Скопированные директории"));
        let dirs_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        dirs_box.set_margin_top(12);
        dirs_box.set_margin_bottom(12);
        dirs_box.set_margin_start(16);
        dirs_box.set_margin_end(16);

        let source_label = gtk::Label::new(Some(&format!("Из: {}", source_path.display())));
        source_label.add_css_class("monospace");
        source_label.set_halign(gtk::Align::Start);
        source_label.set_wrap(true);
        source_label.set_selectable(true);

        let target_label = gtk::Label::new(Some(&format!("В: {}", target_path.display())));
        target_label.add_css_class("monospace");
        target_label.set_halign(gtk::Align::Start);
        target_label.set_wrap(true);
        target_label.set_selectable(true);

        dirs_box.append(&source_label);
        dirs_box.append(&target_label);
        dirs_frame.set_child(Some(&dirs_box));
        main_box.append(&dirs_frame);

        // Список файлов с результатами (только если есть ошибки)
        if failed_matches > 0 || errors > 0 {
            let files_frame = gtk::Frame::new(Some("Детали проверки файлов"));
            let scrolled = gtk::ScrolledWindow::new();
            scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
            scrolled.set_vexpand(true);
            scrolled.set_min_content_height(200);

            let files_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
            files_box.set_margin_top(12);
            files_box.set_margin_bottom(12);
            files_box.set_margin_start(16);
            files_box.set_margin_end(16);

            for result in checksum_results.iter().filter(|r| !r.checksums_match || r.error_message.is_some()) {
                let file_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
                file_box.add_css_class("card");
                file_box.set_margin_top(8);
                file_box.set_margin_bottom(8);
                file_box.set_margin_start(12);
                file_box.set_margin_end(12);

                let file_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);

                let file_status_icon = gtk::Image::new();
                if result.checksums_match && result.error_message.is_none() {
                    file_status_icon.set_icon_name(Some("emblem-ok-symbolic"));
                } else {
                    file_status_icon.set_icon_name(Some("dialog-error-symbolic"));
                }
                file_status_icon.set_pixel_size(16);

                let file_name = result.source_path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                let file_name_label = gtk::Label::new(Some(&file_name));
                file_name_label.add_css_class("heading");
                file_name_label.set_halign(gtk::Align::Start);

                file_header.append(&file_status_icon);
                file_header.append(&file_name_label);
                file_box.append(&file_header);

                if let Some(error_message) = &result.error_message {
                    let error_label = gtk::Label::new(Some(error_message));
                    error_label.add_css_class("error");
                    error_label.set_halign(gtk::Align::Start);
                    error_label.set_wrap(true);
                    file_box.append(&error_label);
                }

                if let (Some(source_cs), Some(target_cs)) = (&result.source_checksum, &result.target_checksum) {
                    let checksum_box = gtk::Box::new(gtk::Orientation::Vertical, 4);

                    let source_checksum_label = gtk::Label::new(Some(&format!("Исходный: {}", source_cs)));
                    source_checksum_label.add_css_class("monospace");
                    source_checksum_label.add_css_class("caption");
                    source_checksum_label.set_halign(gtk::Align::Start);

                    let target_checksum_label = gtk::Label::new(Some(&format!("Целевой:  {}", target_cs)));
                    target_checksum_label.add_css_class("monospace");
                    target_checksum_label.add_css_class("caption");
                    target_checksum_label.set_halign(gtk::Align::Start);

                    if !result.checksums_match {
                        target_checksum_label.add_css_class("error");
                    }

                    checksum_box.append(&source_checksum_label);
                    checksum_box.append(&target_checksum_label);
                    file_box.append(&checksum_box);
                }

                files_box.append(&file_box);
            }

            scrolled.set_child(Some(&files_box));
            files_frame.set_child(Some(&scrolled));
            main_box.append(&files_frame);
        }

        // Кнопка закрытия
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);

        let close_button = gtk::Button::with_label("Закрыть");
        if failed_matches == 0 && errors == 0 {
            close_button.add_css_class("suggested-action");
        } else {
            close_button.add_css_class("destructive-action");
        }
        close_button.set_size_request(120, -1);

        let dialog_window_clone = dialog_window.clone();
        close_button.connect_clicked(move |_| {
            dialog_window_clone.destroy();
        });

        button_box.append(&close_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));
        dialog_window.present();
    }

    // Показ диалога с результатами проверки контрольных сумм для нескольких файлов
    pub(crate) fn show_multiple_files_checksum_verification_dialog(
        parent_window: &ApplicationWindow,
        source_paths: &[std::path::PathBuf],
        target_dir: &Path,
        checksum_results: Vec<ChecksumResult>,
    ) {
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title("Результат проверки контрольных сумм файлов")
            .default_width(800)
            .default_height(600)
            .resizable(true)
            .build();

        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        let total_files = checksum_results.len();
        let successful_matches = checksum_results.iter().filter(|r| r.checksums_match).count();
        let failed_matches = checksum_results.iter().filter(|r| !r.checksums_match).count();
        let errors = checksum_results.iter().filter(|r| r.error_message.is_some()).count();

        let result_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);

        let status_icon = gtk::Image::new();
        if failed_matches == 0 && errors == 0 {
            status_icon.set_icon_name(Some("emblem-ok-symbolic"));
            status_icon.add_css_class("success");
        } else {
            status_icon.set_icon_name(Some("dialog-error-symbolic"));
            status_icon.add_css_class("error");
        }
        status_icon.set_pixel_size(32);

        let result_label = gtk::Label::new(Some(&format!(
            "Проверка завершена: {} файлов скопировано",
            total_files
        )));
        result_label.add_css_class("heading");

        result_box.append(&status_icon);
        result_box.append(&result_label);
        main_box.append(&result_box);

        // Статистика
        let stats_frame = gtk::Frame::new(Some("Статистика"));
        let stats_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        stats_box.set_margin_top(12);
        stats_box.set_margin_bottom(12);
        stats_box.set_margin_start(16);
        stats_box.set_margin_end(16);

        let stats_labels = vec![
            format!("Всего файлов: {}", total_files),
            format!("Успешно проверено: {}", successful_matches),
            if failed_matches > 0 { format!("Ошибки проверки: {}", failed_matches) } else { "Ошибки проверки: отсутствуют".to_string() },
            if errors > 0 { format!("Технические ошибки: {}", errors) } else { "Технические ошибки: отсутствуют".to_string() },
        ];

        for (i, stat_text) in stats_labels.iter().enumerate() {
            let stat_label = gtk::Label::new(Some(stat_text));
            stat_label.set_halign(gtk::Align::Start);
            if i == 2 && failed_matches > 0 { stat_label.add_css_class("error"); }
            else if i == 3 && errors > 0 { stat_label.add_css_class("error"); }
            stats_box.append(&stat_label);
        }

        stats_frame.set_child(Some(&stats_box));
        main_box.append(&stats_frame);

        // Информация о копировании
        let copy_info_frame = gtk::Frame::new(Some("Информация о копировании"));
        let copy_info_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        copy_info_box.set_margin_top(12);
        copy_info_box.set_margin_bottom(12);
        copy_info_box.set_margin_start(16);
        copy_info_box.set_margin_end(16);

        let target_label = gtk::Label::new(Some(&format!("Целевая директория: {}", target_dir.display())));
        target_label.add_css_class("monospace");
        target_label.set_halign(gtk::Align::Start);
        target_label.set_wrap(true);
        target_label.set_selectable(true);

        let source_count_label = gtk::Label::new(Some(&format!("Скопировано элементов: {}", source_paths.len())));
        source_count_label.set_halign(gtk::Align::Start);

        copy_info_box.append(&target_label);
        copy_info_box.append(&source_count_label);
        copy_info_frame.set_child(Some(&copy_info_box));
        main_box.append(&copy_info_frame);

        // Список файлов с результатами
        if !checksum_results.is_empty() {
            let files_frame = gtk::Frame::new(Some("Детали проверки файлов"));
            let scrolled = gtk::ScrolledWindow::new();
            scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
            scrolled.set_vexpand(true);
            scrolled.set_min_content_height(200);

            let files_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
            files_box.set_margin_top(12);
            files_box.set_margin_bottom(12);
            files_box.set_margin_start(16);
            files_box.set_margin_end(16);

            let mut sorted_results = checksum_results.clone();
            sorted_results.sort_by(|a, b| {
                let a_priority = if !a.checksums_match || a.error_message.is_some() { 0 } else { 1 };
                let b_priority = if !b.checksums_match || b.error_message.is_some() { 0 } else { 1 };
                a_priority.cmp(&b_priority)
            });

            for result in sorted_results.iter() {
                let file_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
                file_box.add_css_class("card");
                file_box.set_margin_top(4);
                file_box.set_margin_bottom(4);
                file_box.set_margin_start(8);
                file_box.set_margin_end(8);

                let file_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);

                let file_status_icon = gtk::Image::new();
                if result.checksums_match && result.error_message.is_none() {
                    file_status_icon.set_icon_name(Some("emblem-ok-symbolic"));
                } else {
                    file_status_icon.set_icon_name(Some("dialog-error-symbolic"));
                }
                file_status_icon.set_pixel_size(16);

                let file_name = result.source_path.file_name().unwrap_or_default().to_string_lossy();
                let file_name_label = gtk::Label::new(Some(&file_name));
                file_name_label.add_css_class("heading");
                file_name_label.set_halign(gtk::Align::Start);

                file_header.append(&file_status_icon);
                file_header.append(&file_name_label);
                file_box.append(&file_header);

                if let Some(error_message) = &result.error_message {
                    let error_label = gtk::Label::new(Some(error_message));
                    error_label.add_css_class("error");
                    error_label.set_halign(gtk::Align::Start);
                    error_label.set_wrap(true);
                    file_box.append(&error_label);
                } else if result.checksums_match {
                    let success_label = gtk::Label::new(Some("✓ Контрольная сумма совпадает"));
                    success_label.add_css_class("success");
                    success_label.add_css_class("caption");
                    success_label.set_halign(gtk::Align::Start);
                    file_box.append(&success_label);
                }

                if let (Some(source_cs), Some(target_cs)) = (&result.source_checksum, &result.target_checksum) {
                    let checksum_box = gtk::Box::new(gtk::Orientation::Vertical, 4);

                    let source_checksum_label = gtk::Label::new(Some(&format!("Исходный: {}", source_cs)));
                    source_checksum_label.add_css_class("monospace");
                    source_checksum_label.add_css_class("caption");
                    source_checksum_label.set_halign(gtk::Align::Start);

                    let target_checksum_label = gtk::Label::new(Some(&format!("Целевой:  {}", target_cs)));
                    target_checksum_label.add_css_class("monospace");
                    target_checksum_label.add_css_class("caption");
                    target_checksum_label.set_halign(gtk::Align::Start);

                    if result.checksums_match {
                        target_checksum_label.add_css_class("success");
                    } else {
                        target_checksum_label.add_css_class("error");
                    }

                    checksum_box.append(&source_checksum_label);
                    checksum_box.append(&target_checksum_label);
                    file_box.append(&checksum_box);
                }

                files_box.append(&file_box);
            }

            scrolled.set_child(Some(&files_box));
            files_frame.set_child(Some(&scrolled));
            main_box.append(&files_frame);
        }

        // Кнопка закрытия
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);

        let close_button = gtk::Button::with_label("Закрыть");
        if failed_matches == 0 && errors == 0 {
            close_button.add_css_class("suggested-action");
        } else {
            close_button.add_css_class("destructive-action");
        }
        close_button.set_size_request(120, -1);

        let dialog_window_clone = dialog_window.clone();
        close_button.connect_clicked(move |_| {
            dialog_window_clone.destroy();
        });

        button_box.append(&close_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));
        dialog_window.present();
    }

    // Создание простого диалога результатов контрольных сумм без привязки к родительскому окну
    pub(crate) fn show_checksum_results_dialog(
        source_paths: &[std::path::PathBuf],
        target_dir: &std::path::Path,
        checksum_results: Vec<ChecksumResult>,
    ) {
        let dialog_window = Window::builder()
            .title("Результат проверки контрольных сумм")
            .default_width(800)
            .default_height(600)
            .resizable(true)
            .build();

        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        let total_files = checksum_results.len();
        let successful_matches = checksum_results.iter().filter(|r| r.checksums_match).count();
        let failed_matches = checksum_results.iter().filter(|r| !r.checksums_match).count();
        let errors = checksum_results.iter().filter(|r| r.error_message.is_some()).count();

        let result_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);

        let status_icon = gtk::Image::new();
        if failed_matches == 0 && errors == 0 {
            status_icon.set_icon_name(Some("emblem-ok-symbolic"));
            status_icon.add_css_class("success");
        } else {
            status_icon.set_icon_name(Some("dialog-error-symbolic"));
            status_icon.add_css_class("error");
        }
        status_icon.set_pixel_size(32);

        let result_label = gtk::Label::new(Some(&format!(
            "Проверка завершена: {} файлов скопировано",
            total_files
        )));
        result_label.add_css_class("heading");

        result_box.append(&status_icon);
        result_box.append(&result_label);
        main_box.append(&result_box);

        // Статистика
        let stats_frame = gtk::Frame::new(Some("Статистика"));
        let stats_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        stats_box.set_margin_top(12);
        stats_box.set_margin_bottom(12);
        stats_box.set_margin_start(16);
        stats_box.set_margin_end(16);

        let stats_labels = vec![
            format!("Всего файлов: {}", total_files),
            format!("Успешно проверено: {}", successful_matches),
            if failed_matches > 0 { format!("Ошибки проверки: {}", failed_matches) } else { "Ошибки проверки: отсутствуют".to_string() },
            if errors > 0 { format!("Технические ошибки: {}", errors) } else { "Технические ошибки: отсутствуют".to_string() },
        ];

        for (i, stat_text) in stats_labels.iter().enumerate() {
            let stat_label = gtk::Label::new(Some(stat_text));
            stat_label.set_halign(gtk::Align::Start);
            if i == 2 && failed_matches > 0 { stat_label.add_css_class("error"); }
            else if i == 3 && errors > 0 { stat_label.add_css_class("error"); }
            stats_box.append(&stat_label);
        }

        stats_frame.set_child(Some(&stats_box));
        main_box.append(&stats_frame);

        // Информация о копировании
        let copy_info_frame = gtk::Frame::new(Some("Информация о копировании"));
        let copy_info_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        copy_info_box.set_margin_top(12);
        copy_info_box.set_margin_bottom(12);
        copy_info_box.set_margin_start(16);
        copy_info_box.set_margin_end(16);

        let target_label = gtk::Label::new(Some(&format!("Целевая директория: {}", target_dir.display())));
        target_label.add_css_class("monospace");
        target_label.set_halign(gtk::Align::Start);
        target_label.set_wrap(true);
        target_label.set_selectable(true);

        let source_count_label = gtk::Label::new(Some(&format!("Скопировано элементов: {}", source_paths.len())));
        source_count_label.set_halign(gtk::Align::Start);

        copy_info_box.append(&target_label);
        copy_info_box.append(&source_count_label);
        copy_info_frame.set_child(Some(&copy_info_box));
        main_box.append(&copy_info_frame);

        // Кнопка закрытия
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);

        let close_button = gtk::Button::with_label("Закрыть");
        if failed_matches == 0 && errors == 0 {
            close_button.add_css_class("suggested-action");
        } else {
            close_button.add_css_class("destructive-action");
        }
        close_button.set_size_request(120, -1);

        let dialog_window_clone = dialog_window.clone();
        close_button.connect_clicked(move |_| {
            dialog_window_clone.close();
        });

        button_box.append(&close_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));
        dialog_window.present();
    }
}
