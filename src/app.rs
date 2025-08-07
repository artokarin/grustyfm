use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, HeaderBar, MenuButton, Paned, Separator,
    Orientation, Application, EventControllerKey, gdk, Window, ScrolledWindow,
    TextView, AboutDialog, AlertDialog, gio
};
use std::rc::Rc;
use std::cell::RefCell;
use std::path::Path;
use crate::file_panel::FilePanel;

pub struct AppWindow {
    pub window: ApplicationWindow,
    pub left_panel: Rc<FilePanel>,
    pub right_panel: Rc<FilePanel>,
    pub active_panel: Rc<RefCell<PanelSide>>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum PanelSide {
    Left,
    Right,
}

impl AppWindow {
    pub fn new(app: &Application) -> Self {
        let window = ApplicationWindow::builder()
            .application(app)
            .title("")
            .default_width(1200)
            .default_height(800)
            .build();

        // Создание заголовка
        let header = HeaderBar::new();
        
        // Кнопки управления окном справа в порядке minimize,maximize,close
        header.set_decoration_layout(Some(":minimize,maximize,close"));
        
        // Создание кнопок операций с файлами
        let view_button = gtk::Button::with_label("F3 Просмотр");
        view_button.set_tooltip_text(Some("Просмотреть файл (F3)"));
        
        let edit_button = gtk::Button::with_label("F4 Править");
        edit_button.set_tooltip_text(Some("Редактировать файл (F4)"));
        
        let copy_button = gtk::Button::with_label("F5 Копия");
        copy_button.set_tooltip_text(Some("Копировать файл (F5)"));
        
        let move_button = gtk::Button::with_label("F6 Переместить");
        move_button.set_tooltip_text(Some("Переместить файл (F6)"));
        
        let new_folder_button = gtk::Button::with_label("F7 Папка");
        new_folder_button.set_tooltip_text(Some("Создать новую папку (F7)"));
        
        let delete_button = gtk::Button::with_label("F8 Удалить");
        delete_button.set_tooltip_text(Some("Удалить в корзину (F8)"));
        
        // Добавляем кнопки в заголовок слева
        header.pack_start(&view_button);
        header.pack_start(&edit_button);
        header.pack_start(&copy_button);
        header.pack_start(&move_button);
        header.pack_start(&new_folder_button);
        header.pack_start(&delete_button);
        
        // Создание меню
        let menu_model = gio::Menu::new();
        menu_model.append(Some("О приложении"), Some("app.about"));
        
        // Кнопка меню
        let menu_button = MenuButton::new();
        menu_button.set_icon_name("open-menu-symbolic");
        menu_button.set_menu_model(Some(&menu_model));
        header.pack_end(&menu_button);

        window.set_titlebar(Some(&header));

        // Основной контейнер
        let main_box = Box::new(Orientation::Vertical, 0);
        
        // Панель с двумя файловыми панелями
        let paned = Paned::new(Orientation::Horizontal);
        paned.set_hexpand(true);
        paned.set_vexpand(true);
        paned.set_position(600);
        paned.set_resize_start_child(true);
        paned.set_resize_end_child(true);
        paned.set_shrink_start_child(false);
        paned.set_shrink_end_child(false);

        // Создание файловых панелей
        let left_panel = Rc::new(FilePanel::new("Левая панель", std::env::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/"))));
        let right_panel = Rc::new(FilePanel::new("Правая панель", std::env::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/"))));

        paned.set_start_child(Some(left_panel.widget()));
        paned.set_end_child(Some(right_panel.widget()));

        main_box.append(&paned);

        // Статус-бар
        let status_separator = Separator::new(Orientation::Horizontal);
        let status_bar = Box::new(Orientation::Horizontal, 10);
        status_bar.set_margin_top(5);
        status_bar.set_margin_bottom(5);
        status_bar.set_margin_start(10);
        status_bar.set_margin_end(10);
        
        let status_left = gtk::Label::new(Some("F3 Просмотр  F4 Редактировать  F5 Копировать  F6 Переместить  F7 Новая папка  F8 Удалить  Ctrl+H Скрытые файлы"));
        status_left.set_hexpand(true);
        status_left.set_halign(gtk::Align::Start);
        status_bar.append(&status_left);

        main_box.append(&status_separator);
        main_box.append(&status_bar);

        window.set_child(Some(&main_box));

        let active_panel = Rc::new(RefCell::new(PanelSide::Left));

        let app_window = Self {
            window: window.clone(),
            left_panel,
            right_panel,
            active_panel,
        };

        // Добавление действий для меню
        let window_for_about = window.clone();
        let about_action = gio::ActionEntry::builder("about")
            .activate(move |_app: &Application, _, _| {
                Self::show_about_dialog(&window_for_about);
            })
            .build();
        
        app.add_action_entries([about_action]);

        // Обработчики для кнопок в заголовке
        let left_panel_for_buttons = app_window.left_panel.clone();
        let right_panel_for_buttons = app_window.right_panel.clone();
        let active_panel_for_buttons = app_window.active_panel.clone();
        let window_for_buttons = app_window.window.clone();

        // F3 - Просмотр
        let active_panel_f3 = active_panel_for_buttons.clone();
        let left_panel_f3 = left_panel_for_buttons.clone();
        let right_panel_f3 = right_panel_for_buttons.clone();
        let window_f3 = window_for_buttons.clone();
        view_button.connect_clicked(move |_| {
            let active_side = *active_panel_f3.borrow();
            let active_panel_ref = match active_side {
                PanelSide::Left => &left_panel_f3,
                PanelSide::Right => &right_panel_f3,
            };
            
            if let Some(selected_file) = active_panel_ref.get_selected_file() {
                if selected_file.is_file() {
                    Self::view_file(&window_f3, &selected_file);
                }
            }
        });

        // F4 - Редактирование
        let active_panel_f4 = active_panel_for_buttons.clone();
        let left_panel_f4 = left_panel_for_buttons.clone();
        let right_panel_f4 = right_panel_for_buttons.clone();
        edit_button.connect_clicked(move |_| {
            let active_side = *active_panel_f4.borrow();
            let active_panel_ref = match active_side {
                PanelSide::Left => &left_panel_f4,
                PanelSide::Right => &right_panel_f4,
            };
            
            if let Some(selected_file) = active_panel_ref.get_selected_file() {
                if selected_file.is_file() {
                    Self::edit_file(&selected_file);
                }
            }
        });

        // F5 - Копирование
        let active_panel_f5 = active_panel_for_buttons.clone();
        let left_panel_f5 = left_panel_for_buttons.clone();
        let right_panel_f5 = right_panel_for_buttons.clone();
        copy_button.connect_clicked(move |_| {
            let active_side = *active_panel_f5.borrow();
            let (active_panel_ref, target_panel_ref) = match active_side {
                PanelSide::Left => (&left_panel_f5, &right_panel_f5),
                PanelSide::Right => (&right_panel_f5, &left_panel_f5),
            };
            
            if let Some(selected_file) = active_panel_ref.get_selected_file() {
                let target_path = target_panel_ref.current_path();
                Self::copy_file(&selected_file, &target_path, active_panel_ref, target_panel_ref);
            }
        });

        // F6 - Перемещение
        let active_panel_f6 = active_panel_for_buttons.clone();
        let left_panel_f6 = left_panel_for_buttons.clone();
        let right_panel_f6 = right_panel_for_buttons.clone();
        move_button.connect_clicked(move |_| {
            let active_side = *active_panel_f6.borrow();
            let (active_panel_ref, target_panel_ref) = match active_side {
                PanelSide::Left => (&left_panel_f6, &right_panel_f6),
                PanelSide::Right => (&right_panel_f6, &left_panel_f6),
            };
            
            if let Some(selected_file) = active_panel_ref.get_selected_file() {
                let target_path = target_panel_ref.current_path();
                Self::move_file(&selected_file, &target_path, active_panel_ref, target_panel_ref);
            }
        });

        // F7 - Новая папка
        let active_panel_f7 = active_panel_for_buttons.clone();
        let left_panel_f7 = left_panel_for_buttons.clone();
        let right_panel_f7 = right_panel_for_buttons.clone();
        let window_f7 = window_for_buttons.clone();
        new_folder_button.connect_clicked(move |_| {
            let active_side = *active_panel_f7.borrow();
            let active_panel_ref = match active_side {
                PanelSide::Left => &left_panel_f7,
                PanelSide::Right => &right_panel_f7,
            };
            
            let current_dir = active_panel_ref.current_path();
            Self::create_directory(&window_f7, &current_dir, active_panel_ref);
        });

        // F8 - Удаление
        let active_panel_f8 = active_panel_for_buttons.clone();
        let left_panel_f8 = left_panel_for_buttons.clone();
        let right_panel_f8 = right_panel_for_buttons.clone();
        let window_f8 = window_for_buttons.clone();
        delete_button.connect_clicked(move |_| {
            let active_side = *active_panel_f8.borrow();
            let active_panel_ref = match active_side {
                PanelSide::Left => &left_panel_f8,
                PanelSide::Right => &right_panel_f8,
            };
            
            if let Some(selected_file) = active_panel_ref.get_selected_file() {
                Self::delete_file(&window_f8, &selected_file, active_panel_ref);
            }
        });

        // Добавление обработчика горячих клавиш
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        let left_panel_clone = app_window.left_panel.clone();
        let right_panel_clone = app_window.right_panel.clone();
        let active_panel_clone = app_window.active_panel.clone();
        let window_clone = app_window.window.clone();
        
        key_controller.connect_key_pressed(move |_controller, key, _code, state| {
            match key {
                // Ctrl+H - переключение скрытых файлов
                gdk::Key::h if state.contains(gdk::ModifierType::CONTROL_MASK) => {
                    left_panel_clone.toggle_hidden_files();
                    right_panel_clone.toggle_hidden_files();
                    return gtk::glib::Propagation::Stop;
                }
                // F3 - просмотр файла
                gdk::Key::F3 => {
                    let active_side = *active_panel_clone.borrow();
                    let active_panel_ref = match active_side {
                        PanelSide::Left => &left_panel_clone,
                        PanelSide::Right => &right_panel_clone,
                    };
                    
                    if let Some(selected_file) = active_panel_ref.get_selected_file() {
                        if selected_file.is_file() {
                            Self::view_file(&window_clone, &selected_file);
                        }
                    }
                    return gtk::glib::Propagation::Stop;
                }
                // F4 - редактирование файла
                gdk::Key::F4 => {
                    let active_side = *active_panel_clone.borrow();
                    let active_panel_ref = match active_side {
                        PanelSide::Left => &left_panel_clone,
                        PanelSide::Right => &right_panel_clone,
                    };
                    
                    if let Some(selected_file) = active_panel_ref.get_selected_file() {
                        if selected_file.is_file() {
                            Self::edit_file(&selected_file);
                        }
                    }
                    return gtk::glib::Propagation::Stop;
                }
                // F5 - копирование файла
                gdk::Key::F5 => {
                    let active_side = *active_panel_clone.borrow();
                    let (active_panel_ref, target_panel_ref) = match active_side {
                        PanelSide::Left => (&left_panel_clone, &right_panel_clone),
                        PanelSide::Right => (&right_panel_clone, &left_panel_clone),
                    };
                    
                    if let Some(selected_file) = active_panel_ref.get_selected_file() {
                        let target_path = target_panel_ref.current_path();
                        Self::copy_file(&selected_file, &target_path, active_panel_ref, target_panel_ref);
                    }
                    return gtk::glib::Propagation::Stop;
                }
                // F6 - перемещение файла
                gdk::Key::F6 => {
                    println!("F6 нажата - начинаем перемещение файла");
                    let active_side = *active_panel_clone.borrow();
                    let (active_panel_ref, target_panel_ref) = match active_side {
                        PanelSide::Left => (&left_panel_clone, &right_panel_clone),
                        PanelSide::Right => (&right_panel_clone, &left_panel_clone),
                    };
                    
                    if let Some(selected_file) = active_panel_ref.get_selected_file() {
                        let target_path = target_panel_ref.current_path();
                        Self::move_file(&selected_file, &target_path, active_panel_ref, target_panel_ref);
                    } else {
                        println!("Нет выбранного файла для перемещения");
                    }
                    return gtk::glib::Propagation::Stop;
                }
                // F8 - удаление файла
                gdk::Key::F8 => {
                    let active_side = *active_panel_clone.borrow();
                    let active_panel_ref = match active_side {
                        PanelSide::Left => &left_panel_clone,
                        PanelSide::Right => &right_panel_clone,
                    };
                    
                    if let Some(selected_file) = active_panel_ref.get_selected_file() {
                        Self::delete_file(&window_clone, &selected_file, active_panel_ref);
                    }
                    return gtk::glib::Propagation::Stop;
                }
                // F7 - создание новой директории
                gdk::Key::F7 => {
                    let active_side = *active_panel_clone.borrow();
                    let active_panel_ref = match active_side {
                        PanelSide::Left => &left_panel_clone,
                        PanelSide::Right => &right_panel_clone,
                    };
                    
                    let current_dir = active_panel_ref.current_path();
                    Self::create_directory(&window_clone, &current_dir, active_panel_ref);
                    return gtk::glib::Propagation::Stop;
                }
                // Tab - переключение между панелями
                gdk::Key::Tab => {
                    let mut active_side = active_panel_clone.borrow_mut();
                    *active_side = match *active_side {
                        PanelSide::Left => PanelSide::Right,
                        PanelSide::Right => PanelSide::Left,
                    };
                    return gtk::glib::Propagation::Stop;
                }
                _ => {}
            }
            gtk::glib::Propagation::Proceed
        });

        app_window.window.add_controller(key_controller);

        // Установка коллбэков для переключения активной панели
        let active_panel_for_left = app_window.active_panel.clone();
        app_window.left_panel.set_on_activate_callback(move || {
            *active_panel_for_left.borrow_mut() = PanelSide::Left;
        });

        let active_panel_for_right = app_window.active_panel.clone();
        app_window.right_panel.set_on_activate_callback(move || {
            *active_panel_for_right.borrow_mut() = PanelSide::Right;
        });

        app_window
    }

    pub fn present(&self) {
        self.window.present();
    }
    
    pub fn toggle_hidden_files(&self) {
        self.left_panel.toggle_hidden_files();
        self.right_panel.toggle_hidden_files();
    }

    fn show_about_dialog(parent_window: &ApplicationWindow) {
        let about = AboutDialog::builder()
            .transient_for(parent_window)
            .modal(true)
            .program_name("TotalRustFM")
            .version("1.0.0")
            .comments("Двухпанельный файловый менеджер в стиле Total Commander")
            .copyright("© 2025")
            .license_type(gtk::License::MitX11)
            .website("https://github.com/example/totalrustfm")
            .website_label("GitHub")
            .logo_icon_name("folder-manager")
            .build();

        let authors = vec!["Разработчик TotalRustFM"];
        about.set_authors(&authors);

        let artists = vec!["GTK Team"];
        about.set_artists(&artists);

        about.present();
    }

    fn view_file(parent_window: &ApplicationWindow, file_path: &Path) {
        // Читаем содержимое файла
        let content = match std::fs::read_to_string(file_path) {
            Ok(content) => {
                if content.len() > 1024 * 1024 {  // Ограничиваем размер файла 1MB
                    format!("Файл слишком большой для просмотра (размер: {} байт)", content.len())
                } else {
                    content
                }
            }
            Err(err) => {
                // Попробуем прочитать как бинарный файл
                match std::fs::read(file_path) {
                    Ok(bytes) => {
                        if bytes.len() > 1024 * 1024 {
                            format!("Файл слишком большой для просмотра (размер: {} байт)", bytes.len())
                        } else {
                            // Проверяем, является ли файл текстовым
                            let is_text = bytes.iter().all(|&b| b.is_ascii() || b.is_ascii_whitespace() || b > 127);
                            if is_text {
                                String::from_utf8_lossy(&bytes).to_string()
                            } else {
                                format!("Бинарный файл (размер: {} байт)\nИспользуйте F4 для редактирования во внешнем редакторе", bytes.len())
                            }
                        }
                    }
                    Err(_) => format!("Ошибка чтения файла: {}", err)
                }
            }
        };

        // Создаем окно просмотра
        let viewer_window = Window::builder()
            .title(&format!("Просмотр - {}", file_path.display()))
            .default_width(800)
            .default_height(600)
            .transient_for(parent_window)
            .modal(false)
            .build();

        let text_view = TextView::new();
        text_view.set_editable(false);
        text_view.set_cursor_visible(false);
        text_view.set_monospace(true);
        
        let text_buffer = text_view.buffer();
        text_buffer.set_text(&content);

        let scrolled = ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        scrolled.set_child(Some(&text_view));

        viewer_window.set_child(Some(&scrolled));
        viewer_window.present();
    }

    fn edit_file(file_path: &Path) {
        // Пробуем различные редакторы в порядке приоритета
        let editors = ["code", "gedit", "nano", "vim", "emacs"];
        
        for editor in &editors {
            if let Ok(mut child) = std::process::Command::new(editor)
                .arg(file_path)
                .spawn() 
            {
                println!("Открываем файл {:?} в {}", file_path, editor);
                // Запускаем в фоновом режиме
                let _ = std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return;
            }
        }
        
        // Если ни один редактор не найден, выводим сообщение
        println!("Не найден подходящий редактор для файла {:?}", file_path);
        println!("Попробуйте установить один из: {}", editors.join(", "));
    }

    fn copy_file(source_path: &Path, target_dir: &Path, _source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
        if !source_path.exists() {
            println!("Файл/директория не существует: {:?}", source_path);
            return;
        }

        let file_name = source_path.file_name().unwrap();
        let target_path = target_dir.join(file_name);

        if target_path.exists() {
            println!("Файл/директория уже существует в целевой директории: {:?}", target_path);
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
                    println!("Ошибка копирования директории {:?}: {}", source_path, err);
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
                    println!("Ошибка копирования файла {:?}: {}", source_path, err);
                }
            }
        }
    }

    fn copy_directory_recursive(source: &Path, target: &Path) -> std::io::Result<()> {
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

    fn move_file(source_path: &Path, target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
        if !source_path.exists() {
            println!("Файл/директория не существует: {:?}", source_path);
            return;
        }

        let file_name = source_path.file_name().unwrap();
        let target_path = target_dir.join(file_name);

        if target_path.exists() {
            println!("Файл/директория уже существует в целевой директории: {:?}", target_path);
            return;
        }

        // Сначала копируем, потом удаляем исходный файл
        if source_path.is_dir() {
            // Перемещение директории
            match Self::copy_directory_recursive(source_path, &target_path) {
                Ok(()) => {
                    // Удаляем исходную директорию после успешного копирования
                    match std::fs::remove_dir_all(source_path) {
                        Ok(()) => {
                            println!("Директория перемещена: {:?} -> {:?}", source_path, target_path);
                            // Обновляем обе панели
                            source_panel.refresh();
                            target_panel.refresh();
                        }
                        Err(err) => {
                            println!("Ошибка удаления исходной директории {:?}: {}", source_path, err);
                            // Пытаемся удалить скопированную директорию чтобы не было дублирования
                            let _ = std::fs::remove_dir_all(&target_path);
                        }
                    }
                }
                Err(err) => {
                    println!("Ошибка копирования директории при перемещении {:?}: {}", source_path, err);
                }
            }
        } else {
            // Перемещение файла
            match std::fs::copy(source_path, &target_path) {
                Ok(bytes_copied) => {
                    // Удаляем исходный файл после успешного копирования
                    match std::fs::remove_file(source_path) {
                        Ok(()) => {
                            println!("Перемещено {} байт: {:?} -> {:?}", bytes_copied, source_path, target_path);
                            // Обновляем обе панели
                            source_panel.refresh();
                            target_panel.refresh();
                        }
                        Err(err) => {
                            println!("Ошибка удаления исходного файла {:?}: {}", source_path, err);
                            // Пытаемся удалить скопированный файл чтобы не было дублирования
                            let _ = std::fs::remove_file(&target_path);
                        }
                    }
                }
                Err(err) => {
                    println!("Ошибка копирования файла при перемещении {:?}: {}", source_path, err);
                }
            }
        }
    }

    fn delete_file(parent_window: &ApplicationWindow, file_path: &Path, source_panel: &Rc<FilePanel>) {
        if !file_path.exists() {
            println!("Файл/директория не существует: {:?}", file_path);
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
                            println!("Файл перемещен в корзину: {:?}", file_path_clone);
                            source_panel_clone.refresh();
                        }
                        Ok(_) => {
                            // Если gio не сработал, пробуем trash-put
                            match std::process::Command::new("trash-put")
                                .arg(&file_path_clone)
                                .status()
                            {
                                Ok(status) if status.success() => {
                                    println!("Файл перемещен в корзину через trash-put: {:?}", file_path_clone);
                                    source_panel_clone.refresh();
                                }
                                Ok(_) | Err(_) => {
                                    println!("Не удалось переместить файл в корзину: {:?}", file_path_clone);
                                    println!("Убедитесь, что установлена команда 'gio' или 'trash-put'");
                                }
                            }
                        }
                        Err(err) => {
                            println!("Ошибка запуска команды удаления: {}", err);
                        }
                    }
                }
                _ => {
                    // Отмена или ошибка
                    println!("Удаление отменено");
                }
            }
        });
    }

    fn create_directory(parent_window: &ApplicationWindow, current_dir: &std::path::Path, active_panel: &Rc<FilePanel>) {
        // Создаем окно для ввода имени директории
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title("Создать новую папку")
            .default_width(400)
            .default_height(150)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Метка
        let label = gtk::Label::new(Some("Введите имя новой папки:"));
        label.set_halign(gtk::Align::Start);
        main_box.append(&label);

        // Поле ввода
        let entry = gtk::Entry::new();
        entry.set_text("Новая папка");
        entry.set_hexpand(true);
        main_box.append(&entry);

        // Контейнер для кнопок
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        button_box.set_halign(gtk::Align::End);

        let cancel_button = gtk::Button::with_label("Отмена");
        let create_button = gtk::Button::with_label("Создать");
        create_button.add_css_class("suggested-action");

        button_box.append(&cancel_button);
        button_box.append(&create_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));

        let current_dir_clone = current_dir.to_path_buf();
        let active_panel_clone = active_panel.clone();
        let dialog_window_clone = dialog_window.clone();

        // Обработчик кнопки "Создать"
        let entry_clone = entry.clone();
        let dialog_window_for_create = dialog_window.clone();
        create_button.connect_clicked(move |_| {
            let folder_name = entry_clone.text().trim().to_string();
            
            if folder_name.is_empty() {
                println!("Имя папки не может быть пустым");
                return;
            }
            
            // Проверяем на недопустимые символы в имени
            if folder_name.contains('/') || folder_name.contains('\0') {
                println!("Недопустимые символы в имени папки: {}", folder_name);
                return;
            }
            
            let new_dir_path = current_dir_clone.join(&folder_name);
            
            if new_dir_path.exists() {
                println!("Папка с именем '{}' уже существует", folder_name);
                return;
            }
            
            // Создаем директорию
            match std::fs::create_dir(&new_dir_path) {
                Ok(()) => {
                    println!("Создана папка: {:?}", new_dir_path);
                    active_panel_clone.refresh();
                    dialog_window_for_create.close();
                }
                Err(err) => {
                    println!("Ошибка создания папки '{}': {}", folder_name, err);
                }
            }
        });

        // Обработчик кнопки "Отмена"
        cancel_button.connect_clicked(move |_| {
            dialog_window_clone.close();
        });

        // Обработчик Enter в поле ввода
        let create_button_clone = create_button.clone();
        entry.connect_activate(move |_| {
            create_button_clone.emit_clicked();
        });

        // Показываем окно и устанавливаем фокус
        dialog_window.present();
        entry.grab_focus();
        entry.select_region(0, -1);
    }
}