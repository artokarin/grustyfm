use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, Button, Label, Orientation,
    ProgressBar, Window, ScrolledWindow, Frame
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::collections::HashMap;

pub struct ProgressDialog {
    window: Window,
    progress_bar: ProgressBar,
    status_label: Label,
    cancel_button: Button,
    cancelled: Arc<AtomicBool>,
    total_bytes: Arc<AtomicU64>,
    copied_bytes: Arc<AtomicU64>,
    /// Размер операции уже посчитан.
    ///
    /// Без этого признака `total == 0` означает сразу и «ещё не посчитали», и
    /// «копировать нечего» — на пустом файле диалог навсегда застревал в
    /// «Подготовка...», а кнопка так и не превращалась в «Закрыть».
    total_known: Arc<AtomicBool>,
}

impl ProgressDialog {
    pub fn new(parent_window: &ApplicationWindow, title: &str, file_name: &str) -> Self {
        let window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(title)
            .default_width(500)
            .default_height(150)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = Box::new(Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Заголовок
        let title_label = Label::new(Some(&format!("Копирование: {}", file_name)));
        title_label.add_css_class("heading");
        title_label.set_halign(gtk::Align::Start);
        main_box.append(&title_label);

        // Прогресс-бар
        let progress_bar = ProgressBar::new();
        progress_bar.set_hexpand(true);
        progress_bar.set_show_text(true);
        main_box.append(&progress_bar);

        // Статус
        let status_label = Label::new(Some("Подготовка..."));
        status_label.set_halign(gtk::Align::Start);
        status_label.add_css_class("caption");
        main_box.append(&status_label);

        // Кнопка отмены
        let button_box = Box::new(Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);
        
        let cancel_button = Button::with_label("Отменить");
        cancel_button.add_css_class("destructive-action");
        cancel_button.set_size_request(120, -1);
        button_box.append(&cancel_button);
        main_box.append(&button_box);

        window.set_child(Some(&main_box));

        let cancelled = Arc::new(AtomicBool::new(false));
        let total_bytes = Arc::new(AtomicU64::new(0));
        let copied_bytes = Arc::new(AtomicU64::new(0));
        let total_known = Arc::new(AtomicBool::new(false));

        // Обработчик кнопки отмены
        let cancelled_for_button = cancelled.clone();
        cancel_button.connect_clicked(move |_| {
            cancelled_for_button.store(true, Ordering::Relaxed);
        });

        Self {
            window,
            progress_bar,
            status_label,
            cancel_button,
            cancelled,
            total_bytes,
            copied_bytes,
            total_known,
        }
    }

    pub fn show(&self) {
        self.window.present();
        self.start_progress_updates();
    }

    // Запускает периодические обновления прогресса
    fn start_progress_updates(&self) {
        let progress_bar = self.progress_bar.clone();
        let status_label = self.status_label.clone();
        let total_bytes = self.total_bytes.clone();
        let copied_bytes = self.copied_bytes.clone();
        let total_known = self.total_known.clone();
        let cancel_button = self.cancel_button.clone();
        let window = self.window.clone();

        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            // Размер ещё не посчитан — только он отличает «нечего копировать»
            // от «не начали»
            if !total_known.load(Ordering::Relaxed) {
                status_label.set_text("Подготовка...");
                return glib::ControlFlow::Continue;
            }

            let total = total_bytes.load(Ordering::Relaxed);
            let copied = copied_bytes.load(Ordering::Relaxed);

            // Пустой файл: делить не на что, но операция всё равно выполнена
            let fraction = if total > 0 { (copied as f64) / (total as f64) } else { 1.0 };
            progress_bar.set_fraction(fraction);
            progress_bar.set_text(Some(&format!("{}%", (fraction * 100.0) as u32)));

            let copied_formatted = crate::utils::format_file_size(copied);
            let total_formatted = crate::utils::format_file_size(total);
            status_label.set_text(&format!("Скопировано: {} из {}", copied_formatted, total_formatted));

            if copied >= total {
                progress_bar.set_fraction(1.0);
                progress_bar.set_text(Some("100%"));
                status_label.set_text("Копирование завершено");
                cancel_button.set_label("Закрыть");
                cancel_button.remove_css_class("destructive-action");
                cancel_button.add_css_class("suggested-action");

                // Автоматически закрываем диалог через 1.5 секунды
                let window_to_close = window.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                    window_to_close.close();
                });

                return glib::ControlFlow::Break;
            }

            glib::ControlFlow::Continue
        });
    }

    // Создает ProgressReporter, связанный с этим диалогом
    pub fn get_reporter(&self) -> ProgressReporter {
        ProgressReporter {
            cancelled: self.cancelled.clone(),
            total_bytes: self.total_bytes.clone(),
            copied_bytes: self.copied_bytes.clone(),
            total_known: self.total_known.clone(),
        }
    }
}

// Структура для передачи прогресса между потоками
#[derive(Clone)]
pub struct ProgressReporter {
    pub cancelled: Arc<AtomicBool>,
    pub total_bytes: Arc<AtomicU64>,
    pub copied_bytes: Arc<AtomicU64>,
    pub total_known: Arc<AtomicBool>,
}

impl ProgressReporter {
    pub fn set_total(&self, total: u64) {
        self.total_bytes.store(total, Ordering::Relaxed);
        self.total_known.store(true, Ordering::Relaxed);
    }

    pub fn add_copied(&self, bytes: u64) {
        self.copied_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn get_copied(&self) -> u64 {
        self.copied_bytes.load(Ordering::Relaxed)
    }
}

// Новый диалог для множественного копирования файлов с индивидуальными прогресс-барами
pub struct MultiFileProgressDialog {
    window: Window,
    overall_progress_bar: ProgressBar,
    overall_status_label: Label,
    cancel_button: Button,
    cancelled: Arc<AtomicBool>,
    total_bytes: Arc<AtomicU64>,
    copied_bytes: Arc<AtomicU64>,
    file_progress_bars: HashMap<String, (ProgressBar, Label, Arc<AtomicU64>, Arc<AtomicU64>)>,
    current_file: Arc<std::sync::Mutex<Option<String>>>,
    completed_files: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    // Состояние фазы контрольных сумм хранится здесь, а не создаётся в
    // get_reporter: иначе у каждого reporter'а оно было своё, и то, что
    // выставлял поток проверки, до диалога вообще не доходило.
    checksum_phase: Arc<AtomicBool>,
    checksum_current_file: Arc<std::sync::Mutex<Option<String>>>,
    /// Операция закончилась — кнопка «Отменить» стала «Закрыть».
    finished: Arc<AtomicBool>,
    /// Общий размер уже посчитан (см. одноимённое поле у ProgressDialog).
    total_known: Arc<AtomicBool>,
}

impl MultiFileProgressDialog {
    pub fn new(parent_window: &ApplicationWindow, title: &str, file_names: &[String]) -> Self {
        let window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(title)
            .default_width(600)
            .default_height(std::cmp::min(400 + file_names.len() * 60, 700) as i32)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = Box::new(Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Заголовок
        let title_label = Label::new(Some(&format!("Копирование файлов ({} файлов)", file_names.len())));
        title_label.add_css_class("heading");
        title_label.set_halign(gtk::Align::Start);
        main_box.append(&title_label);

        // Общий прогресс-бар
        let overall_frame = Frame::new(Some("Общий прогресс"));
        let overall_box = Box::new(Orientation::Vertical, 8);
        overall_box.set_margin_top(12);
        overall_box.set_margin_bottom(12);
        overall_box.set_margin_start(16);
        overall_box.set_margin_end(16);

        let overall_progress_bar = ProgressBar::new();
        overall_progress_bar.set_hexpand(true);
        overall_progress_bar.set_show_text(true);
        overall_box.append(&overall_progress_bar);

        let overall_status_label = Label::new(Some("Подготовка..."));
        overall_status_label.set_halign(gtk::Align::Start);
        overall_status_label.add_css_class("caption");
        overall_box.append(&overall_status_label);

        overall_frame.set_child(Some(&overall_box));
        main_box.append(&overall_frame);

        // Контейнер для индивидуальных файлов
        let files_frame = Frame::new(Some("Прогресс по файлам"));
        let scrolled = ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_max_content_height(200);
        scrolled.set_vexpand(true);

        let files_container = Box::new(Orientation::Vertical, 8);
        files_container.set_margin_top(12);
        files_container.set_margin_bottom(12);
        files_container.set_margin_start(16);
        files_container.set_margin_end(16);

        let mut file_progress_bars = HashMap::new();

        // Создаем прогресс-бары для каждого файла
        for file_name in file_names {
            let file_box = Box::new(Orientation::Vertical, 4);
            
            let file_label = Label::new(Some(file_name));
            file_label.add_css_class("heading");
            file_label.set_halign(gtk::Align::Start);
            file_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            file_box.append(&file_label);

            let file_progress = ProgressBar::new();
            file_progress.set_hexpand(true);
            file_progress.set_show_text(true);
            file_progress.set_fraction(0.0);
            file_progress.set_text(Some("0%"));
            file_box.append(&file_progress);

            let file_status = Label::new(Some("Ожидание..."));
            file_status.set_halign(gtk::Align::Start);
            file_status.add_css_class("caption");
            file_box.append(&file_status);

            files_container.append(&file_box);

            // Сохраняем прогресс-бар и связанные атомики для этого файла
            let file_copied = Arc::new(AtomicU64::new(0));
            let file_total = Arc::new(AtomicU64::new(0));
            file_progress_bars.insert(
                file_name.clone(),
                (file_progress, file_status, file_copied, file_total),
            );
        }

        scrolled.set_child(Some(&files_container));
        files_frame.set_child(Some(&scrolled));
        main_box.append(&files_frame);

        // Кнопка отмены
        let button_box = Box::new(Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);
        
        let cancel_button = Button::with_label("Отменить");
        cancel_button.add_css_class("destructive-action");
        cancel_button.set_size_request(120, -1);
        button_box.append(&cancel_button);
        main_box.append(&button_box);

        window.set_child(Some(&main_box));

        let cancelled = Arc::new(AtomicBool::new(false));
        let total_bytes = Arc::new(AtomicU64::new(0));
        let copied_bytes = Arc::new(AtomicU64::new(0));
        let current_file = Arc::new(std::sync::Mutex::new(None));
        let completed_files = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));

        let checksum_phase = Arc::new(AtomicBool::new(false));
        let checksum_current_file = Arc::new(std::sync::Mutex::new(None));
        let finished = Arc::new(AtomicBool::new(false));
        let total_known = Arc::new(AtomicBool::new(false));

        // Обработчик кнопки. После завершения та же кнопка называется
        // «Закрыть» — раньше она в любом случае лишь выставляла флаг отмены,
        // поэтому окно не закрывалось.
        let cancelled_for_button = cancelled.clone();
        let finished_for_button = finished.clone();
        let window_for_button = window.clone();
        cancel_button.connect_clicked(move |_| {
            if finished_for_button.load(Ordering::Relaxed) {
                window_for_button.close();
            } else {
                cancelled_for_button.store(true, Ordering::Relaxed);
            }
        });

        Self {
            window,
            overall_progress_bar,
            overall_status_label,
            cancel_button,
            cancelled,
            total_bytes,
            copied_bytes,
            file_progress_bars,
            current_file,
            completed_files,
            checksum_phase,
            checksum_current_file,
            finished,
            total_known,
        }
    }

    /// Окно диалога — чтобы вызывающий код мог закрыть его по завершении.
    pub fn window(&self) -> Window {
        self.window.clone()
    }

    pub fn show(&self) {
        self.window.present();
        self.start_progress_updates();
    }

    fn start_progress_updates(&self) {
        let overall_progress_bar = self.overall_progress_bar.clone();
        let overall_status_label = self.overall_status_label.clone();
        let total_bytes = self.total_bytes.clone();
        let copied_bytes = self.copied_bytes.clone();
        let cancel_button = self.cancel_button.clone();
        let current_file = self.current_file.clone();
        let completed_files = self.completed_files.clone();
        
        // Клонируем HashMap для использования в замыкании
        let mut file_progress_data = HashMap::new();
        for (file_name, (progress_bar, status_label, file_copied, file_total)) in &self.file_progress_bars {
            file_progress_data.insert(
                file_name.clone(),
                (progress_bar.clone(), status_label.clone(), file_copied.clone(), file_total.clone()),
            );
        }
        
        let reporter = self.get_reporter();
        let finished = self.finished.clone();
        let total_known = self.total_known.clone();
        let window = self.window.clone();

        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            // Окно закрыли — обновлять больше нечего, иначе таймер живёт вечно
            if !window.is_visible() {
                return glib::ControlFlow::Break;
            }

            let total = total_bytes.load(Ordering::Relaxed);
            let copied = copied_bytes.load(Ordering::Relaxed);

            // Обновляем общий прогресс. Пока размер не посчитан, ноль означает
            // «неизвестно», а не «копировать нечего»
            if !total_known.load(Ordering::Relaxed) {
                overall_status_label.set_text("Подготовка...");
            } else {
                // Пустой набор: делить не на что, но операция уже выполнена
                let fraction = if total > 0 { (copied as f64) / (total as f64) } else { 1.0 };
                overall_progress_bar.set_fraction(fraction);

                let percentage = (fraction * 100.0) as u32;
                overall_progress_bar.set_text(Some(&format!("{}%", percentage)));

                let copied_formatted = crate::utils::format_file_size(copied);
                let total_formatted = crate::utils::format_file_size(total);
                overall_status_label.set_text(&format!("Скопировано: {} из {}", copied_formatted, total_formatted));

                // Если копирование завершено
                if copied >= total {
                    overall_progress_bar.set_fraction(1.0);
                    overall_progress_bar.set_text(Some("100%"));
                    
                    // Проверяем, находимся ли мы в фазе проверки контрольных сумм
                    if reporter.is_in_checksum_phase() {
                        // Проверку сумм прервать нельзя, а закрывать ещё рано
                        overall_status_label.set_text("Проверка контрольных сумм...");
                        finished.store(false, Ordering::Relaxed);
                        cancel_button.set_sensitive(false);
                    } else {
                        overall_status_label.set_text("Копирование завершено");
                        finished.store(true, Ordering::Relaxed);
                        cancel_button.set_sensitive(true);
                        cancel_button.set_label("Закрыть");
                        cancel_button.remove_css_class("destructive-action");
                        cancel_button.add_css_class("suggested-action");
                    }
                }
            }
            
            // Получаем текущий файл и завершенные файлы из диалога
            let current_file = if let Ok(current) = current_file.lock() {
                current.clone()
            } else {
                None
            };
            
            let completed_files = if let Ok(completed) = completed_files.lock() {
                completed.clone()
            } else {
                std::collections::HashSet::new()
            };
            
            // Получаем текущий файл для проверки контрольных сумм
            let checksum_current_file = if let Ok(current) = reporter.checksum_current_file.lock() {
                current.clone()
            } else {
                None
            };
            
            // Обновляем индивидуальные прогресс-бары
            for (file_name, (progress_bar, status_label, file_copied, file_total)) in &file_progress_data {
                let file_total_bytes = file_total.load(Ordering::Relaxed);
                let file_copied_bytes = file_copied.load(Ordering::Relaxed);
                
                let is_completed = completed_files.contains(file_name);
                let is_current = current_file.as_ref() == Some(file_name);
                let is_checksum_current = checksum_current_file.as_ref() == Some(file_name);
                
                if is_checksum_current && reporter.is_in_checksum_phase() {
                    // Текущий файл для проверки контрольных сумм
                    progress_bar.set_visible(false);
                    status_label.set_text("🔍 Проверка контрольной суммы...");
                } else if is_completed {
                    // Файл завершен - скрываем прогресс-бар
                    progress_bar.set_visible(false);
                    status_label.set_text("✓ Завершено");
                } else if is_current {
                    // Текущий копируемый файл - показываем прогресс-бар
                    progress_bar.set_visible(true);
                    
                    if file_total_bytes > 0 {
                        let fraction = (file_copied_bytes as f64) / (file_total_bytes as f64);
                        progress_bar.set_fraction(fraction);
                        
                        let percentage = (fraction * 100.0) as u32;
                        progress_bar.set_text(Some(&format!("{}%", percentage)));
                        
                        if file_copied_bytes > 0 {
                            let copied_formatted = crate::utils::format_file_size(file_copied_bytes);
                            let total_formatted = crate::utils::format_file_size(file_total_bytes);
                            status_label.set_text(&format!("Копирование... {} из {}", copied_formatted, total_formatted));
                        } else {
                            status_label.set_text("Начинается копирование...");
                        }
                    } else {
                        status_label.set_text("Копируется...");
                    }
                } else {
                    // Файл еще не начат - скрываем прогресс-бар
                    progress_bar.set_visible(false);
                    status_label.set_text("Ожидание...");
                }
            }
            
            glib::ControlFlow::Continue
        });
    }


    pub fn get_reporter(&self) -> MultiFileProgressReporter {
        MultiFileProgressReporter {
            cancelled: self.cancelled.clone(),
            total_bytes: self.total_bytes.clone(),
            copied_bytes: self.copied_bytes.clone(),
            file_progress: self.file_progress_bars.iter().map(|(name, (_, _, copied, total))| {
                (name.clone(), (copied.clone(), total.clone()))
            }).collect(),
            current_file: self.current_file.clone(),
            completed_files: self.completed_files.clone(),
            checksum_phase: self.checksum_phase.clone(),
            checksum_current_file: self.checksum_current_file.clone(),
            total_known: self.total_known.clone(),
        }
    }
}

// Новый reporter для множественных файлов
#[derive(Clone)]
pub struct MultiFileProgressReporter {
    pub cancelled: Arc<AtomicBool>,
    pub total_bytes: Arc<AtomicU64>,
    pub copied_bytes: Arc<AtomicU64>,
    pub file_progress: HashMap<String, (Arc<AtomicU64>, Arc<AtomicU64>)>, // (copied, total) для каждого файла
    pub current_file: Arc<std::sync::Mutex<Option<String>>>, // текущий копируемый файл
    pub completed_files: Arc<std::sync::Mutex<std::collections::HashSet<String>>>, // завершенные файлы
    pub checksum_phase: Arc<AtomicBool>, // флаг фазы проверки контрольных сумм
    pub checksum_current_file: Arc<std::sync::Mutex<Option<String>>>, // текущий файл для проверки контрольных сумм
    pub total_known: Arc<AtomicBool>, // общий размер посчитан
}

impl MultiFileProgressReporter {
    pub fn set_total(&self, total: u64) {
        self.total_bytes.store(total, Ordering::Relaxed);
        self.total_known.store(true, Ordering::Relaxed);
    }

    pub fn set_file_total(&self, file_name: &str, total: u64) {
        if let Some((_, file_total)) = self.file_progress.get(file_name) {
            file_total.store(total, Ordering::Relaxed);
        }
    }

    pub fn add_file_copied(&self, file_name: &str, bytes: u64) {
        if let Some((file_copied, _)) = self.file_progress.get(file_name) {
            file_copied.fetch_add(bytes, Ordering::Relaxed);
        }
        self.copied_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn get_copied(&self) -> u64 {
        self.copied_bytes.load(Ordering::Relaxed)
    }

    pub fn set_current_file(&self, file_name: &str) {
        if let Ok(mut current) = self.current_file.lock() {
            *current = Some(file_name.to_string());
        }
        // Сбрасываем прогресс файла при начале копирования
        if let Some((file_copied, _)) = self.file_progress.get(file_name) {
            file_copied.store(0, Ordering::Relaxed);
        }
    }

    pub fn complete_current_file(&self) {
        if let Ok(mut current) = self.current_file.lock() {
            if let Some(file_name) = current.take() {
                if let Ok(mut completed) = self.completed_files.lock() {
                    completed.insert(file_name);
                }
            }
        }
    }

    // Методы для работы с фазой проверки контрольных сумм
    pub fn start_checksum_phase(&self) {
        self.checksum_phase.store(true, Ordering::Relaxed);
    }

    /// Проверка сумм закончена — диалог снова показывает «Копирование завершено».
    pub fn finish_checksum_phase(&self) {
        self.checksum_phase.store(false, Ordering::Relaxed);
    }

    pub fn set_checksum_current_file(&self, file_name: &str) {
        if let Ok(mut current) = self.checksum_current_file.lock() {
            *current = Some(file_name.to_string());
        }
    }

    pub fn complete_checksum_file(&self) {
        if let Ok(mut current) = self.checksum_current_file.lock() {
            *current = None;
        }
    }

    pub fn is_in_checksum_phase(&self) -> bool {
        self.checksum_phase.load(Ordering::Relaxed)
    }
}