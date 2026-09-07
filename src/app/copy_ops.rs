use gtk::prelude::*;
use gtk::{ApplicationWindow, Window, Switch};
use gtk::glib;
use std::rc::Rc;
use std::path::{Path, PathBuf};
use tracing::{info, debug, error, warn};
use crate::errors::FmResult;
use crate::file_panel::FilePanel;
use crate::progress_dialog::MultiFileProgressDialog;
use crate::copy_manager::{CopyManager, SymlinkMode};

use super::AppWindow;
use super::replace_dialog::ReplaceDecision;

/// Набор файлов, одобренных к копированию, и режим разрешения конфликтов.
///
/// Выделено из UI, чтобы правила отбора можно было проверить без GTK: диалоги
/// асинхронные, и логика легко разъезжается с намерением пользователя.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ConflictResolution {
    approved: Vec<PathBuf>,
    replace_all: bool,
    cancelled: bool,
}

impl ConflictResolution {
    /// Берёт файл в набор без вопросов (конфликта нет либо выбрано «Заменить все»).
    pub(crate) fn accept(&mut self, path: PathBuf) {
        self.approved.push(path);
    }

    /// Применяет ответ пользователя на конфликт по файлу `path`.
    pub(crate) fn apply(&mut self, path: PathBuf, decision: ReplaceDecision) {
        match decision {
            ReplaceDecision::Replace => self.approved.push(path),
            ReplaceDecision::ReplaceAll => {
                self.replace_all = true;
                self.approved.push(path);
            }
            ReplaceDecision::Skip => {}
            ReplaceDecision::Cancel => {
                self.cancelled = true;
                self.approved.clear();
            }
        }
    }

    /// Нужно ли спрашивать пользователя об очередном конфликте.
    pub(crate) fn needs_prompt(&self) -> bool {
        !self.replace_all
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub(crate) fn into_approved(self) -> Vec<PathBuf> {
        self.approved
    }
}

impl AppWindow {
    pub(crate) fn show_copy_dialog_multiple(parent_window: &ApplicationWindow, source_paths: &[PathBuf], target_dir: &Path, target_panel: &Rc<FilePanel>) {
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

    // Разрешение конфликтов имён перед копированием.
    //
    // Копирование батчевое: на весь набор создаётся один прогресс-диалог. Поэтому
    // сначала последовательно опрашиваем пользователя по каждому конфликту и лишь
    // затем запускаем копирование — один раз, для одобренного набора.
    fn check_file_conflicts_and_copy(
        source_paths: &[PathBuf],
        target_dir: &Path,
        target_panel: &Rc<FilePanel>,
        verify_checksums: bool,
        symlink_mode: SymlinkMode,
        parent_window: &ApplicationWindow,
    ) {
        Self::resolve_copy_conflicts(
            source_paths.to_vec(),
            target_dir.to_path_buf(),
            target_panel.clone(),
            verify_checksums,
            symlink_mode,
            parent_window.clone(),
            0,
            ConflictResolution::default(),
        );
    }

    // Обрабатывает файл под номером `index`, затем рекурсивно переходит к следующему.
    // Рекурсия, а не цикл, потому что диалог замены асинхронный: продолжать обход
    // можно только из его коллбэка.
    #[allow(clippy::too_many_arguments)]
    fn resolve_copy_conflicts(
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        target_panel: Rc<FilePanel>,
        verify_checksums: bool,
        symlink_mode: SymlinkMode,
        parent_window: ApplicationWindow,
        index: usize,
        resolution: ConflictResolution,
    ) {
        // Весь список пройден — запускаем копирование одобренного набора
        if index >= source_paths.len() {
            let approved = resolution.into_approved();
            if approved.is_empty() {
                debug!("Копирование отменено: не осталось файлов");
                return;
            }
            Self::start_actual_copy_operation(
                &approved,
                &target_dir,
                &target_panel,
                verify_checksums,
                symlink_mode,
                &parent_window,
            );
            return;
        }

        let source_path = source_paths[index].clone();

        // Продолжение обхода со следующего файла с обновлённым состоянием
        let advance = |resolution: ConflictResolution| {
            Self::resolve_copy_conflicts(
                source_paths.clone(),
                target_dir.clone(),
                target_panel.clone(),
                verify_checksums,
                symlink_mode,
                parent_window.clone(),
                index + 1,
                resolution,
            );
        };

        if !crate::utils::path_exists(&source_path) {
            let message = format!("Файл или директория не существует:\n{}", source_path.display());
            Self::show_error_dialog(&parent_window, "Ошибка копирования", &message);
            advance(resolution);
            return;
        }

        // file_name() пуст только у корня и путей, оканчивающихся на "..";
        // копировать такое некуда, поэтому пропускаем
        let Some(file_name) = source_path.file_name() else {
            warn!(path = %source_path.display(), "Пропуск: не удалось определить имя файла");
            advance(resolution);
            return;
        };
        let target_path = target_dir.join(file_name);

        // Нет конфликта либо пользователь уже выбрал «Заменить все» — берём без вопросов
        if !crate::utils::path_exists(&target_path) || !resolution.needs_prompt() {
            let mut resolution = resolution;
            resolution.accept(source_path);
            advance(resolution);
            return;
        }

        // Кнопку «Заменить все» показываем, только если впереди ещё есть файлы
        let has_more_files = index + 1 < source_paths.len();

        let source_paths_for_dialog = source_paths.clone();
        let target_dir_for_dialog = target_dir.clone();
        let target_panel_for_dialog = target_panel.clone();
        let parent_window_for_dialog = parent_window.clone();
        let source_path_for_dialog = source_path.clone();

        Self::show_replace_dialog(
            &parent_window,
            &source_path,
            &target_path,
            "копирования",
            has_more_files,
            move |decision| {
                // Коллбэк типа Fn, поэтому состояние клонируется на каждый вызов
                let mut resolution = resolution.clone();
                resolution.apply(source_path_for_dialog.clone(), decision);

                if resolution.is_cancelled() {
                    debug!("Копирование отменено пользователем");
                    return;
                }

                Self::resolve_copy_conflicts(
                    source_paths_for_dialog.clone(),
                    target_dir_for_dialog.clone(),
                    target_panel_for_dialog.clone(),
                    verify_checksums,
                    symlink_mode,
                    parent_window_for_dialog.clone(),
                    index + 1,
                    resolution,
                );
            },
        );
    }

    // Запуск фактической операции копирования после разрешения конфликтов
    fn start_actual_copy_operation(
        source_paths: &[PathBuf],
        target_dir: &Path,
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

        // Коллбэк завершения обязан быть Send (он уходит в пул потоков), а Rc<FilePanel>
        // не Send. ThreadGuard закрывает это: он Send при любом T, а доступ к значению
        // разрешает только с потока-создателя. Здесь это главный поток — коллбэк
        // приходит через glib::idle_add_once (см. run_in_thread в copy_manager.rs).
        let panel_guard = glib::thread_guard::ThreadGuard::new(target_panel.clone());
        let window_guard = glib::thread_guard::ThreadGuard::new(multi_progress_dialog.window());

        // Выбираем метод копирования в зависимости от наличия папок
        if has_directories {
            CopyManager::copy_multiple_with_expanded_progress_async(
                multi_progress_reporter,
                source_paths_clone.clone(),
                target_dir_clone.clone(),
                symlink_mode,
                Self::make_copy_completion_callback(source_paths_clone, target_dir_clone, verify_checksums, reporter_for_callback, panel_guard, window_guard),
            );
        } else {
            CopyManager::copy_multiple_with_individual_progress_async(
                multi_progress_reporter,
                source_paths_clone.clone(),
                target_dir_clone.clone(),
                symlink_mode,
                Self::make_copy_completion_callback(source_paths_clone, target_dir_clone, verify_checksums, reporter_for_callback, panel_guard, window_guard),
            );
        }
    }

    /// Создаёт callback завершения копирования (общий для обоих путей — с папками и без).
    fn make_copy_completion_callback(
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        verify_checksums: bool,
        reporter: crate::progress_dialog::MultiFileProgressReporter,
        target_panel: glib::thread_guard::ThreadGuard<Rc<FilePanel>>,
        progress_window: glib::thread_guard::ThreadGuard<gtk::Window>,
    ) -> impl Fn(FmResult<()>) + Send + 'static {
        move |result| {
            // Обновляем панель при любом исходе: после отмены или ошибки часть
            // файлов уже могла оказаться на диске
            target_panel.get_ref().refresh();

            match result {
                Ok(()) => {
                    info!(count = source_paths.len(), "All files copied successfully");
                    // Замыкание вызывается как Fn, поэтому охранник не отдаём, а
                    // заводим новый вокруг клона окна — мы на главном потоке.
                    Self::handle_checksum_verification_if_needed(
                        source_paths.clone(),
                        target_dir.clone(),
                        verify_checksums,
                        reporter.clone(),
                        glib::thread_guard::ThreadGuard::new(progress_window.get_ref().clone()),
                    );
                }
                Err(ref error) if error.is_cancelled() => {
                    debug!("Copy cancelled by user");
                    // Иначе диалог остаётся висеть с неработающей кнопкой
                    progress_window.get_ref().close();
                }
                Err(error) => {
                    error!(error = %error, "File copy failed");
                    progress_window.get_ref().close();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> PathBuf {
        PathBuf::from(name)
    }

    #[test]
    fn resolution_starts_empty() {
        let resolution = ConflictResolution::default();
        assert!(resolution.needs_prompt());
        assert!(!resolution.is_cancelled());
        assert!(resolution.into_approved().is_empty());
    }

    #[test]
    fn accept_adds_file() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"));
        assert_eq!(resolution.into_approved(), vec![path("a.txt")]);
    }

    #[test]
    fn replace_adds_only_current_file() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::Replace);
        // Следующий конфликт всё ещё требует вопроса — это и был баг:
        // согласие заменить один файл перезаписывало все остальные
        assert!(resolution.needs_prompt());
        assert_eq!(resolution.into_approved(), vec![path("a.txt")]);
    }

    #[test]
    fn replace_all_stops_further_prompts() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::ReplaceAll);
        assert!(!resolution.needs_prompt());
        assert_eq!(resolution.into_approved(), vec![path("a.txt")]);
    }

    #[test]
    fn skip_omits_file_but_continues() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::Skip);
        // Пропуск одного файла не отменяет операцию целиком
        assert!(!resolution.is_cancelled());
        assert!(resolution.needs_prompt());
        assert!(resolution.into_approved().is_empty());
    }

    #[test]
    fn skip_keeps_previously_approved_files() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"));
        resolution.apply(path("b.txt"), ReplaceDecision::Skip);
        assert_eq!(resolution.into_approved(), vec![path("a.txt")]);
    }

    #[test]
    fn cancel_discards_everything() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"));
        resolution.apply(path("b.txt"), ReplaceDecision::Cancel);
        assert!(resolution.is_cancelled());
        assert!(resolution.into_approved().is_empty());
    }

    #[test]
    fn replace_then_skip_keeps_only_replaced() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::Replace);
        resolution.apply(path("b.txt"), ReplaceDecision::Skip);
        resolution.apply(path("c.txt"), ReplaceDecision::Replace);
        assert_eq!(resolution.into_approved(), vec![path("a.txt"), path("c.txt")]);
    }

    #[test]
    fn replace_all_then_accepts_rest_without_prompting() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::ReplaceAll);
        // Дальнейшие конфликтующие файлы проходят через accept, минуя диалог
        assert!(!resolution.needs_prompt());
        resolution.accept(path("b.txt"));
        resolution.accept(path("c.txt"));
        assert_eq!(
            resolution.into_approved(),
            vec![path("a.txt"), path("b.txt"), path("c.txt")]
        );
    }

    #[test]
    fn non_conflicting_files_pass_through() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"));
        resolution.accept(path("b.txt"));
        assert!(resolution.needs_prompt());
        assert_eq!(resolution.into_approved(), vec![path("a.txt"), path("b.txt")]);
    }
}
