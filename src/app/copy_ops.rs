use gtk::prelude::*;
use gtk::{ApplicationWindow, Window, Switch};
use gtk::glib;
use std::rc::Rc;
use std::path::Path;
use tracing::{info, debug, error};
use crate::errors::FmResult;
use crate::file_panel::FilePanel;
use crate::progress_dialog::MultiFileProgressDialog;
use crate::copy_manager::{CopyManager, SymlinkMode};

use super::AppWindow;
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

        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title("Копировать файлы")
            .default_width(500)
            .default_height(300)
            .resizable(false)
            .build();

        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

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

        // Режим обработки символических ссылок
        let symlink_frame = gtk::Frame::new(Some("Символические ссылки"));
        let symlink_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        symlink_box.set_margin_top(8);
        symlink_box.set_margin_bottom(8);
        symlink_box.set_margin_start(12);
        symlink_box.set_margin_end(12);

        let radio_preserve = gtk::CheckButton::with_label("Копировать как ссылки");
        let radio_skip = gtk::CheckButton::with_label("Пропустить");
        let radio_follow = gtk::CheckButton::with_label("Следовать (файлы), пропустить (директории)");

        radio_skip.set_group(Some(&radio_preserve));
        radio_follow.set_group(Some(&radio_preserve));
        radio_preserve.set_active(true);

        symlink_box.append(&radio_preserve);
        symlink_box.append(&radio_skip);
        symlink_box.append(&radio_follow);
        symlink_frame.set_child(Some(&symlink_box));
        main_box.append(&symlink_frame);

        // Кнопки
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

        copy_button.connect_clicked(move |_| {
            let verify_checksums = checksum_switch_clone.is_active();
            let symlink_mode = if radio_skip.is_active() {
                SymlinkMode::Skip
            } else if radio_follow.is_active() {
                SymlinkMode::FollowFiles
            } else {
                SymlinkMode::Preserve
            };
            Self::check_file_conflicts_and_copy(
                &source_paths_clone,
                &target_dir_clone,
                &source_panel_clone,
                &target_panel_clone,
                verify_checksums,
                symlink_mode,
                &parent_window_clone,
            );
            dialog_window_clone.close();
        });

        let dialog_window_for_cancel = dialog_window.clone();
        cancel_button.connect_clicked(move |_| {
            dialog_window_for_cancel.close();
        });

        dialog_window.present();
        copy_button.grab_focus();
    }

    // Проверка конфликтов файлов и запуск копирования после разрешения
    fn check_file_conflicts_and_copy(
        source_paths: &[std::path::PathBuf],
        target_dir: &Path,
        source_panel: &Rc<FilePanel>,
        target_panel: &Rc<FilePanel>,
        verify_checksums: bool,
        symlink_mode: SymlinkMode,
        parent_window: &ApplicationWindow,
    ) {
        for (index, source_path) in source_paths.iter().enumerate() {
            if !source_path.exists() {
                let message = format!("Файл или директория не существует:\n{}", source_path.display());
                Self::show_error_dialog(parent_window, "Ошибка копирования", &message);
                continue;
            }

            let file_name = source_path.file_name().unwrap();
            let target_path = target_dir.join(file_name);

            if target_path.exists() {
                let target_dir_clone = target_dir.to_path_buf();
                let source_panel_clone = source_panel.clone();
                let target_panel_clone = target_panel.clone();
                let source_paths_clone = source_paths.to_vec();
                let parent_window_clone = parent_window.clone();
                let has_more_files = index + 1 < source_paths.len();

                Self::show_replace_dialog(
                    parent_window,
                    source_path,
                    &target_path,
                    "копирования",
                    has_more_files,
                    move |replace_decision| {
                        match replace_decision {
                            ReplaceDecision::Replace | ReplaceDecision::ReplaceAll => {
                                Self::start_actual_copy_operation(
                                    &source_paths_clone,
                                    &target_dir_clone,
                                    &source_panel_clone,
                                    &target_panel_clone,
                                    verify_checksums,
                                    symlink_mode,
                                    &parent_window_clone,
                                );
                            },
                            ReplaceDecision::Skip | ReplaceDecision::Cancel => {
                                return;
                            }
                        }
                    }
                );
                return;
            }
        }

        // Конфликтов нет — запускаем копирование
        Self::start_actual_copy_operation(
            source_paths,
            target_dir,
            source_panel,
            target_panel,
            verify_checksums,
            symlink_mode,
            parent_window,
        );
    }

    // Запуск фактической операции копирования после разрешения конфликтов
    fn start_actual_copy_operation(
        source_paths: &[std::path::PathBuf],
        target_dir: &Path,
        _source_panel: &Rc<FilePanel>,
        target_panel: &Rc<FilePanel>,
        verify_checksums: bool,
        symlink_mode: SymlinkMode,
        parent_window: &ApplicationWindow,
    ) {
        let has_directories = source_paths.iter().any(|path| path.is_dir());

        // Собираем имена файлов для прогресс-диалога
        let file_names: Vec<String> = if has_directories {
            // Если есть папки — раскрываем их до файлов
            match CopyManager::collect_all_files_from_paths(source_paths, symlink_mode) {
                Ok(files) => files.into_iter().map(|(_, display_name)| display_name).collect(),
                Err(e) => {
                    error!(error = %e, "Failed to collect files for copying");
                    Self::show_error_dialog(parent_window, "Ошибка", &format!("Не удалось собрать список файлов: {}", e));
                    return;
                }
            }
        } else {
            source_paths.iter()
                .map(|path| path.file_name().unwrap_or_default().to_string_lossy().to_string())
                .collect()
        };

        let multi_progress_dialog = MultiFileProgressDialog::new(
            parent_window,
            "Копирование файлов",
            &file_names,
        );

        let multi_progress_reporter = multi_progress_dialog.get_reporter();
        multi_progress_dialog.show();

        let source_paths_clone = source_paths.to_vec();
        let target_dir_clone = target_dir.to_path_buf();
        let reporter_for_callback = multi_progress_reporter.clone();

        // Выбираем метод копирования в зависимости от наличия папок
        if has_directories {
            CopyManager::copy_multiple_with_expanded_progress_async(
                multi_progress_reporter,
                source_paths_clone.clone(),
                target_dir_clone.clone(),
                symlink_mode,
                Self::make_copy_completion_callback(source_paths_clone, target_dir_clone, verify_checksums, reporter_for_callback),
            );
        } else {
            CopyManager::copy_multiple_with_individual_progress_async(
                multi_progress_reporter,
                source_paths_clone.clone(),
                target_dir_clone.clone(),
                symlink_mode,
                Self::make_copy_completion_callback(source_paths_clone, target_dir_clone, verify_checksums, reporter_for_callback),
            );
        }

        // Обновляем целевую панель с задержкой
        glib::timeout_add_seconds_local(1, {
            let target_panel_refresh = target_panel.clone();
            move || {
                target_panel_refresh.refresh();
                glib::ControlFlow::Break
            }
        });
    }

    /// Создаёт callback завершения копирования (общий для обоих путей — с папками и без).
    fn make_copy_completion_callback(
        source_paths: Vec<std::path::PathBuf>,
        target_dir: std::path::PathBuf,
        verify_checksums: bool,
        reporter: crate::progress_dialog::MultiFileProgressReporter,
    ) -> impl Fn(FmResult<()>) + Send + 'static {
        move |result| {
            match result {
                Ok(()) => {
                    info!(count = source_paths.len(), "All files copied successfully");
                    Self::handle_checksum_verification_if_needed(
                        source_paths.clone(),
                        target_dir.clone(),
                        verify_checksums,
                        reporter.clone(),
                    );
                }
                Err(ref error) if error.is_cancelled() => {
                    debug!("Copy cancelled by user");
                }
                Err(error) => {
                    error!(error = %error, "File copy failed");
                }
            }
        }
    }
}
