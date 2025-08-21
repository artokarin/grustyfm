use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, HeaderBar, MenuButton, Paned,
    Orientation, Application, EventControllerKey, gdk, Window, ScrolledWindow,
    TextView, AboutDialog, AlertDialog, gio
};
use libadwaita::{ToastOverlay, Toast};
use std::rc::Rc;
use std::cell::RefCell;
use std::path::Path;
use crate::file_panel::FilePanel;

pub struct AppWindow {
    pub window: ApplicationWindow,
    pub left_panel: Rc<FilePanel>,
    pub right_panel: Rc<FilePanel>,
    pub active_panel: Rc<RefCell<PanelSide>>,
    pub view_button: gtk::Button,
    pub edit_button: gtk::Button,
    pub toast_overlay: ToastOverlay,
}

#[derive(Clone, Copy, PartialEq, Debug)]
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
        let rename_button = gtk::Button::with_label("F2 Переименовать");
        rename_button.set_tooltip_text(Some("Переименовать файл или папку (F2)"));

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
        header.pack_start(&rename_button);
        header.pack_start(&view_button);
        header.pack_start(&edit_button);
        header.pack_start(&copy_button);
        header.pack_start(&move_button);
        header.pack_start(&new_folder_button);
        header.pack_start(&delete_button);
        
        // Создание меню
        let menu_model = gio::Menu::new();
        menu_model.append(Some("Горячие клавиши"), Some("app.shortcuts"));
        menu_model.append(Some("О приложении"), Some("app.about"));
        
        // Кнопка меню
        let menu_button = MenuButton::new();
        menu_button.set_icon_name("open-menu-symbolic");
        menu_button.set_menu_model(Some(&menu_model));
        header.pack_end(&menu_button);

        window.set_titlebar(Some(&header));

        // Создаем ToastOverlay как основной контейнер
        let toast_overlay = ToastOverlay::new();
        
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
        let left_panel = Rc::new(FilePanel::new("", std::env::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/"))));
        let right_panel = Rc::new(FilePanel::new("", std::env::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/"))));

        paned.set_start_child(Some(left_panel.widget()));
        paned.set_end_child(Some(right_panel.widget()));

        main_box.append(&paned);
        
        // Добавляем main_box в ToastOverlay
        toast_overlay.set_child(Some(&main_box));

        // Устанавливаем ToastOverlay как дочерний элемент окна
        window.set_child(Some(&toast_overlay));

        let active_panel = Rc::new(RefCell::new(PanelSide::Left));

        let app_window = Self {
            window: window.clone(),
            left_panel,
            right_panel,
            active_panel,
            view_button: view_button.clone(),
            edit_button: edit_button.clone(),
            toast_overlay: toast_overlay.clone(),
        };

        // Добавление действий для меню
        let window_for_about = window.clone();
        let about_action = gio::ActionEntry::builder("about")
            .activate(move |_app: &Application, _, _| {
                Self::show_about_dialog(&window_for_about);
            })
            .build();

        let window_for_shortcuts = window.clone();
        let shortcuts_action = gio::ActionEntry::builder("shortcuts")
            .activate(move |_app: &Application, _, _| {
                Self::show_shortcuts_window(&window_for_shortcuts);
            })
            .build();
        
        app.add_action_entries([about_action, shortcuts_action]);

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
        let toast_overlay_for_f3 = toast_overlay.clone();
        view_button.connect_clicked(move |_| {
            let active_side = *active_panel_f3.borrow();
            let active_panel_ref = match active_side {
                PanelSide::Left => &left_panel_f3,
                PanelSide::Right => &right_panel_f3,
            };
            
            if let Some(selected_file) = active_panel_ref.get_selected_file() {
                if selected_file.is_file() {
                    Self::view_file(&window_f3, &selected_file);
                } else if selected_file.is_dir() {
                    let toast = Toast::new("Невозможно просмотреть папку");
                    toast_overlay_for_f3.add_toast(toast);
                }
            }
        });

        // F4 - Редактирование
        let active_panel_f4 = active_panel_for_buttons.clone();
        let left_panel_f4 = left_panel_for_buttons.clone();
        let right_panel_f4 = right_panel_for_buttons.clone();
        let toast_overlay_for_f4 = toast_overlay.clone();
        edit_button.connect_clicked(move |_| {
            let active_side = *active_panel_f4.borrow();
            let active_panel_ref = match active_side {
                PanelSide::Left => &left_panel_f4,
                PanelSide::Right => &right_panel_f4,
            };
            
            if let Some(selected_file) = active_panel_ref.get_selected_file() {
                if selected_file.is_file() {
                    Self::edit_file(&selected_file);
                } else if selected_file.is_dir() {
                    let toast = Toast::new("Невозможно редактировать папку");
                    toast_overlay_for_f4.add_toast(toast);
                }
            }
        });

        // F5 - Копирование
        let active_panel_f5 = active_panel_for_buttons.clone();
        let left_panel_f5 = left_panel_for_buttons.clone();
        let right_panel_f5 = right_panel_for_buttons.clone();
        let window_f5 = window_for_buttons.clone();
        copy_button.connect_clicked(move |_| {
            let active_side = *active_panel_f5.borrow();
            let (active_panel_ref, target_panel_ref) = match active_side {
                PanelSide::Left => (&left_panel_f5, &right_panel_f5),
                PanelSide::Right => (&right_panel_f5, &left_panel_f5),
            };
            
            let selected_files = active_panel_ref.get_selected_files();
            if !selected_files.is_empty() {
                let target_path = target_panel_ref.current_path();
                Self::show_copy_dialog_multiple(&window_f5, &selected_files, &target_path, active_panel_ref, target_panel_ref);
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
            
            let selected_files = active_panel_ref.get_selected_files();
            if !selected_files.is_empty() {
                let target_path = target_panel_ref.current_path();
                Self::move_files_multiple(&selected_files, &target_path, active_panel_ref, target_panel_ref);
            }
        });

        // F2 - Переименование
        let active_panel_f2 = active_panel_for_buttons.clone();
        let left_panel_f2 = left_panel_for_buttons.clone();
        let right_panel_f2 = right_panel_for_buttons.clone();
        let window_f2 = window_for_buttons.clone();
        rename_button.connect_clicked(move |_| {
            let active_side = *active_panel_f2.borrow();
            let active_panel_ref = match active_side {
                PanelSide::Left => &left_panel_f2,
                PanelSide::Right => &right_panel_f2,
            };
            
            if let Some(selected_file) = active_panel_ref.get_selected_file() {
                Self::rename_file(&window_f2, &selected_file, active_panel_ref);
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
            
            let selected_files = active_panel_ref.get_selected_files();
            if !selected_files.is_empty() {
                Self::delete_files_multiple(&window_f8, &selected_files, active_panel_ref);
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
                        } else if selected_file.is_dir() {
                            let toast = Toast::new("Невозможно просмотреть папку");
                            if let Some(app_window) = window_clone.downcast_ref::<ApplicationWindow>() {
                                if let Some(toast_overlay) = app_window.child().and_then(|w| w.downcast::<ToastOverlay>().ok()) {
                                    toast_overlay.add_toast(toast);
                                }
                            }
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
                        } else if selected_file.is_dir() {
                            let toast = Toast::new("Невозможно редактировать папку");
                            if let Some(app_window) = window_clone.downcast_ref::<ApplicationWindow>() {
                                if let Some(toast_overlay) = app_window.child().and_then(|w| w.downcast::<ToastOverlay>().ok()) {
                                    toast_overlay.add_toast(toast);
                                }
                            }
                        }
                    }
                    return gtk::glib::Propagation::Stop;
                }
                // F2 - переименование файла/папки
                gdk::Key::F2 => {
                    let active_side = *active_panel_clone.borrow();
                    let active_panel_ref = match active_side {
                        PanelSide::Left => &left_panel_clone,
                        PanelSide::Right => &right_panel_clone,
                    };
                    
                    if let Some(selected_file) = active_panel_ref.get_selected_file() {
                        Self::rename_file(&window_clone, &selected_file, active_panel_ref);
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
                    
                    let selected_files = active_panel_ref.get_selected_files();
                    if !selected_files.is_empty() {
                        let target_path = target_panel_ref.current_path();
                        Self::show_copy_dialog_multiple(&window_clone, &selected_files, &target_path, active_panel_ref, target_panel_ref);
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
                    
                    let selected_files = active_panel_ref.get_selected_files();
                    if !selected_files.is_empty() {
                        let target_path = target_panel_ref.current_path();
                        Self::move_files_multiple(&selected_files, &target_path, active_panel_ref, target_panel_ref);
                    } else {
                        println!("Нет выбранных файлов для перемещения");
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
                    
                    let selected_files = active_panel_ref.get_selected_files();
                    if !selected_files.is_empty() {
                        Self::delete_files_multiple(&window_clone, &selected_files, active_panel_ref);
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
                    let current_side = *active_panel_clone.borrow();
                    // Получаем ссылки на кнопки из окна
                    if let Some(app_window) = window_clone.downcast_ref::<ApplicationWindow>() {
                        if let Some(header_bar) = app_window.titlebar().and_then(|tb| tb.downcast::<HeaderBar>().ok()) {
                            let view_button = Self::find_button_by_label(&header_bar, "F3 Просмотр");
                            let edit_button = Self::find_button_by_label(&header_bar, "F4 Править");
                            
                            match current_side {
                                PanelSide::Left => {
                                    // Переключаемся на правую панель
                                    *active_panel_clone.borrow_mut() = PanelSide::Right;
                                    left_panel_clone.clear_selection();
                                    right_panel_clone.select_first_item();
                                    right_panel_clone.grab_focus();
                                    
                                    // Обновляем состояние кнопок
                                    if let (Some(view_btn), Some(edit_btn)) = (view_button, edit_button) {
                                        Self::update_button_states(&view_btn, &edit_btn, &right_panel_clone);
                                    }
                                },
                                PanelSide::Right => {
                                    // Переключаемся на левую панель
                                    *active_panel_clone.borrow_mut() = PanelSide::Left;
                                    right_panel_clone.clear_selection();
                                    left_panel_clone.select_first_item();
                                    left_panel_clone.grab_focus();
                                    
                                    // Обновляем состояние кнопок
                                    if let (Some(view_btn), Some(edit_btn)) = (view_button, edit_button) {
                                        Self::update_button_states(&view_btn, &edit_btn, &left_panel_clone);
                                    }
                                },
                            }
                        }
                    }
                    return gtk::glib::Propagation::Stop;
                }
                _ => {}
            }
            gtk::glib::Propagation::Proceed
        });

        app_window.window.add_controller(key_controller);

        // Установка коллбэков для переключения активной панели
        let active_panel_for_left = app_window.active_panel.clone();
        let right_panel_for_left = app_window.right_panel.clone();
        let view_button_for_left = app_window.view_button.clone();
        let edit_button_for_left = app_window.edit_button.clone();
        let left_panel_for_update = app_window.left_panel.clone();
        
        app_window.left_panel.set_on_activate_callback(move || {
            *active_panel_for_left.borrow_mut() = PanelSide::Left;
            // Очищаем выделение в правой панели когда активируем левую
            right_panel_for_left.clear_selection();
            
            // Обновляем состояние кнопок для левой панели
            Self::update_button_states(&view_button_for_left, &edit_button_for_left, &left_panel_for_update);
        });

        let active_panel_for_right = app_window.active_panel.clone();
        let left_panel_for_right = app_window.left_panel.clone();
        let view_button_for_right = app_window.view_button.clone();
        let edit_button_for_right = app_window.edit_button.clone();
        let right_panel_for_update = app_window.right_panel.clone();
        
        app_window.right_panel.set_on_activate_callback(move || {
            *active_panel_for_right.borrow_mut() = PanelSide::Right;
            // Очищаем выделение в левой панели когда активируем правую
            left_panel_for_right.clear_selection();
            
            // Обновляем состояние кнопок для правой панели
            Self::update_button_states(&view_button_for_right, &edit_button_for_right, &right_panel_for_update);
        });

        // Устанавливаем начальный фокус на левую панель
        app_window.left_panel.grab_focus();
        
        // Устанавливаем начальное состояние кнопок
        Self::update_button_states(&app_window.view_button, &app_window.edit_button, &app_window.left_panel);

        // Устанавливаем коллбэки для обновления состояния кнопок при изменении выделения
        let view_button_for_left_selection = app_window.view_button.clone();
        let edit_button_for_left_selection = app_window.edit_button.clone();
        let left_panel_for_selection = app_window.left_panel.clone();
        let active_panel_for_left_selection = app_window.active_panel.clone();
        
        app_window.left_panel.set_on_selection_changed_callback(move || {
            // Обновляем состояние кнопок только если левая панель активна
            if *active_panel_for_left_selection.borrow() == PanelSide::Left {
                Self::update_button_states(&view_button_for_left_selection, &edit_button_for_left_selection, &left_panel_for_selection);
            }
        });

        let view_button_for_right_selection = app_window.view_button.clone();
        let edit_button_for_right_selection = app_window.edit_button.clone();
        let right_panel_for_selection = app_window.right_panel.clone();
        let active_panel_for_right_selection = app_window.active_panel.clone();
        
        app_window.right_panel.set_on_selection_changed_callback(move || {
            // Обновляем состояние кнопок только если правая панель активна
            if *active_panel_for_right_selection.borrow() == PanelSide::Right {
                Self::update_button_states(&view_button_for_right_selection, &edit_button_for_right_selection, &right_panel_for_selection);
            }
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
            .program_name("GRustyFM")
            .version("0.1.0")
            .comments("Двухпанельный файловый менеджер в стиле Total Commander")
            .copyright("© 2025")
            .license_type(gtk::License::MitX11)
            .website("https://github.com/example/grustyfm")
            .website_label("GitHub")
            .logo_icon_name("folder-manager")
            .build();

        let authors = vec!["Oleg Lomakin <art.okarin@yandex.ru>"];
        about.set_authors(&authors);

        let artists = vec!["Claude Sonnet"];
        about.set_artists(&artists);

        about.present();
    }

    fn show_shortcuts_window(parent_window: &ApplicationWindow) {
        // Создаем стабильное окно горячих клавиш в стиле системного
        let shortcuts_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title("Горячие клавиши")
            .default_width(600)
            .default_height(500)
            .resizable(false)
            .build();

        // Создаем заголовок
        let header_bar = HeaderBar::new();
        header_bar.set_title_widget(Some(&gtk::Label::new(Some("Горячие клавиши"))));
        shortcuts_window.set_titlebar(Some(&header_bar));

        // Основной контейнер
        let main_box = Box::new(Orientation::Vertical, 20);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(30);
        main_box.set_margin_end(30);

        // Создаем скролируемую область
        let scrolled = ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_vexpand(true);

        let content_box = Box::new(Orientation::Vertical, 24);
        scrolled.set_child(Some(&content_box));

        // Группа операций с файлами
        let file_ops_frame = gtk::Frame::new(Some("Операции с файлами"));
        let file_ops_box = Box::new(Orientation::Vertical, 8);
        file_ops_box.set_margin_top(12);
        file_ops_box.set_margin_bottom(12);
        file_ops_box.set_margin_start(16);
        file_ops_box.set_margin_end(16);

        let file_shortcuts = [
            ("F2", "Переименование", "Переименовать файл или папку"),
            ("F3", "Просмотр", "Открыть файл в режиме просмотра"),
            ("F4", "Редактирование", "Открыть файл в редакторе"),
            ("F5", "Копирование", "Копировать в противоположную панель"),
            ("F6", "Перемещение", "Переместить в противоположную панель"),
            ("F7", "Новая папка", "Создать новую папку"),
            ("F8", "Удаление", "Переместить в корзину"),
        ];

        for (key, title, description) in file_shortcuts.iter() {
            let shortcut_row = Box::new(Orientation::Horizontal, 16);
            
            // Клавиша
            let key_box = Box::new(Orientation::Horizontal, 0);
            key_box.add_css_class("card");
            key_box.set_margin_top(4);
            key_box.set_margin_bottom(4);
            key_box.set_margin_start(8);
            key_box.set_margin_end(8);
            
            let key_label = gtk::Label::new(Some(key));
            key_label.add_css_class("monospace");
            key_label.set_size_request(60, 30);
            key_label.set_halign(gtk::Align::Center);
            key_label.set_valign(gtk::Align::Center);
            key_box.append(&key_label);
            
            // Информация
            let info_box = Box::new(Orientation::Vertical, 2);
            let title_label = gtk::Label::new(Some(title));
            title_label.add_css_class("heading");
            title_label.set_halign(gtk::Align::Start);
            
            let desc_label = gtk::Label::new(Some(description));
            desc_label.add_css_class("dim-label");
            desc_label.set_halign(gtk::Align::Start);
            desc_label.set_wrap(true);
            
            info_box.append(&title_label);
            info_box.append(&desc_label);
            
            shortcut_row.append(&key_box);
            shortcut_row.append(&info_box);
            file_ops_box.append(&shortcut_row);
        }

        file_ops_frame.set_child(Some(&file_ops_box));
        content_box.append(&file_ops_frame);

        // Группа навигации
        let nav_frame = gtk::Frame::new(Some("Навигация"));
        let nav_box = Box::new(Orientation::Vertical, 8);
        nav_box.set_margin_top(12);
        nav_box.set_margin_bottom(12);
        nav_box.set_margin_start(16);
        nav_box.set_margin_end(16);

        let nav_shortcuts = [
            ("Tab", "Переключение панели", "Переключиться между левой и правой панелями"),
            ("Ctrl+H", "Скрытые файлы", "Показать/скрыть скрытые файлы"),
            ("Alt+←", "Назад по истории", "Перейти к предыдущей папке в истории навигации"),
            ("Alt+→", "Вперед по истории", "Перейти к следующей папке в истории навигации"),
        ];

        for (key, title, description) in nav_shortcuts.iter() {
            let shortcut_row = Box::new(Orientation::Horizontal, 16);
            
            // Клавиша
            let key_box = Box::new(Orientation::Horizontal, 0);
            key_box.add_css_class("card");
            key_box.set_margin_top(4);
            key_box.set_margin_bottom(4);
            key_box.set_margin_start(8);
            key_box.set_margin_end(8);
            
            let key_label = gtk::Label::new(Some(key));
            key_label.add_css_class("monospace");
            key_label.set_size_request(80, 30);
            key_label.set_halign(gtk::Align::Center);
            key_label.set_valign(gtk::Align::Center);
            key_box.append(&key_label);
            
            // Информация
            let info_box = Box::new(Orientation::Vertical, 2);
            let title_label = gtk::Label::new(Some(title));
            title_label.add_css_class("heading");
            title_label.set_halign(gtk::Align::Start);
            
            let desc_label = gtk::Label::new(Some(description));
            desc_label.add_css_class("dim-label");
            desc_label.set_halign(gtk::Align::Start);
            desc_label.set_wrap(true);
            
            info_box.append(&title_label);
            info_box.append(&desc_label);
            
            shortcut_row.append(&key_box);
            shortcut_row.append(&info_box);
            nav_box.append(&shortcut_row);
        }

        nav_frame.set_child(Some(&nav_box));
        content_box.append(&nav_frame);

        main_box.append(&scrolled);

        // Кнопка закрытия
        let button_box = Box::new(Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);
        
        let close_button = gtk::Button::with_label("Закрыть");
        close_button.add_css_class("suggested-action");
        close_button.set_size_request(120, -1);
        
        let window_clone = shortcuts_window.clone();
        close_button.connect_clicked(move |_| {
            window_clone.close();
        });
        
        button_box.append(&close_button);
        main_box.append(&button_box);

        shortcuts_window.set_child(Some(&main_box));
        shortcuts_window.present();
    }

    fn show_error_dialog<W: IsA<gtk::Window>>(parent_window: &W, title: &str, message: &str) {
        let dialog = AlertDialog::builder()
            .modal(true)
            .message(title)
            .detail(message)
            .buttons(vec!["ОК"])
            .default_button(0)
            .build();

        dialog.choose(Some(parent_window), Some(&gio::Cancellable::new()), |_result| {
            // Диалог закрывается автоматически
        });
    }

    fn view_file(parent_window: &ApplicationWindow, file_path: &Path) {
        // Проверяем расширение файла для определения типа
        let extension = file_path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_lowercase();

        // Список бинарных расширений, которые нельзя отображать как текст
        let binary_extensions = [
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
            "zip", "rar", "7z", "tar", "gz", "bz2",
            "jpg", "jpeg", "png", "gif", "bmp", "tiff", "webp",
            "mp3", "wav", "flac", "ogg", "mp4", "avi", "mkv", "mov",
            "exe", "dll", "so", "dmg", "deb", "rpm",
            "iso", "img", "bin", "db", "sqlite"
        ];

        // Если это известный бинарный файл, предлагаем открыть во внешнем приложении
        if binary_extensions.contains(&extension.as_str()) {
            let content = format!(
                "Файл '{}' является бинарным файлом типа '.{}'.\n\n\
                Встроенный просмотрщик не может отобразить содержимое этого файла.\n\n\
                Используйте F4 для открытия во внешнем приложении или \
                дважды щелкните по файлу для открытия в системном приложении по умолчанию.",
                file_path.file_name().unwrap_or_default().to_string_lossy(),
                extension
            );

            Self::show_content_viewer(parent_window, file_path, &content);
            return;
        }

        // Для остальных файлов пробуем читать как текст
        let content = match std::fs::read_to_string(file_path) {
            Ok(content) => {
                if content.len() > 1024 * 1024 {  // Ограничиваем размер файла 1MB
                    format!("Файл слишком большой для просмотра (размер: {} байт)", content.len())
                } else {
                    content
                }
            }
            Err(_) => {
                // Попробуем прочитать как бинарный файл и проверить, является ли он текстовым
                match std::fs::read(file_path) {
                    Ok(bytes) => {
                        if bytes.len() > 1024 * 1024 {
                            format!("Файл слишком большой для просмотра (размер: {} байт)", bytes.len())
                        } else if bytes.is_empty() {
                            "Файл пуст".to_string()
                        } else {
                            // Проверяем первые 1024 байта на наличие нулевых байтов (признак бинарного файла)
                            let sample_size = std::cmp::min(1024, bytes.len());
                            let sample = &bytes[..sample_size];
                            
                            if sample.contains(&0) {
                                format!(
                                    "Бинарный файл (размер: {} байт)\n\n\
                                    Используйте F4 для открытия во внешнем приложении.",
                                    bytes.len()
                                )
                            } else {
                                // Пытаемся интерпретировать как UTF-8
                                String::from_utf8_lossy(&bytes).to_string()
                            }
                        }
                    }
                    Err(err) => format!("Ошибка чтения файла: {}", err)
                }
            }
        };

        Self::show_content_viewer(parent_window, file_path, &content);
    }

    fn show_content_viewer(parent_window: &ApplicationWindow, file_path: &Path, content: &str) {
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
        text_buffer.set_text(content);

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

    fn show_copy_dialog_multiple(parent_window: &ApplicationWindow, source_paths: &[std::path::PathBuf], target_dir: &std::path::Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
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

        // Обработчик кнопки "Копировать"
        copy_button.connect_clicked(move |_| {
            for source_path in &source_paths_clone {
                Self::copy_file(source_path, &target_dir_clone, &source_panel_clone, &target_panel_clone);
            }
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

    fn show_copy_dialog(parent_window: &ApplicationWindow, source_path: &Path, target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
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

        // Обработчик кнопки "Копировать"
        copy_button.connect_clicked(move |_| {
            Self::copy_file(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone);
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

    fn copy_file(source_path: &Path, target_dir: &Path, _source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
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

    fn move_files_multiple(source_paths: &[std::path::PathBuf], target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
        for source_path in source_paths {
            Self::move_file(source_path, target_dir, source_panel, target_panel);
        }
    }

    fn move_file(source_path: &Path, target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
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
            let message = format!(
                "Файл или директория с таким именем уже существует в целевой директории:\n{}",
                target_path.display()
            );
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                Self::show_error_dialog(&window, "Ошибка перемещения", &message);
            }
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
                            let message = format!(
                                "Директория скопирована, но не удалось удалить исходную:\n{}\n\nОшибка: {}",
                                source_path.display(),
                                err
                            );
                            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                                Self::show_error_dialog(&window, "Предупреждение", &message);
                            }
                            // Пытаемся удалить скопированную директорию чтобы не было дублирования
                            let _ = std::fs::remove_dir_all(&target_path);
                        }
                    }
                }
                Err(err) => {
                    let message = format!(
                        "Не удалось переместить директорию:\n{}\n\nОшибка: {}",
                        source_path.display(),
                        err
                    );
                    if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                        Self::show_error_dialog(&window, "Ошибка перемещения", &message);
                    }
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
                            let message = format!(
                                "Файл скопирован, но не удалось удалить исходный:\n{}\n\nОшибка: {}",
                                source_path.display(),
                                err
                            );
                            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                                Self::show_error_dialog(&window, "Предупреждение", &message);
                            }
                            // Пытаемся удалить скопированный файл чтобы не было дублирования
                            let _ = std::fs::remove_file(&target_path);
                        }
                    }
                }
                Err(err) => {
                    let message = format!(
                        "Не удалось переместить файл:\n{}\n\nОшибка: {}",
                        source_path.display(),
                        err
                    );
                    if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                        Self::show_error_dialog(&window, "Ошибка перемещения", &message);
                    }
                }
            }
        }
    }

    fn delete_files_multiple(parent_window: &ApplicationWindow, file_paths: &[std::path::PathBuf], source_panel: &Rc<FilePanel>) {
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
                                println!("Файл перемещен в корзину: {:?}", file_path);
                            }
                            Ok(_) => {
                                // Если gio не сработал, пробуем trash-put
                                match std::process::Command::new("trash-put")
                                    .arg(file_path)
                                    .status()
                                {
                                    Ok(status) if status.success() => {
                                        println!("Файл перемещен в корзину через trash-put: {:?}", file_path);
                                    }
                                    Ok(_) | Err(_) => {
                                        println!("Не удалось переместить файл в корзину: {:?}", file_path);
                                        println!("Убедитесь, что установлена команда 'gio' или 'trash-put'");
                                    }
                                }
                            }
                            Err(err) => {
                                println!("Ошибка запуска команды удаления: {}", err);
                            }
                        }
                    }
                    source_panel_clone.refresh();
                }
                _ => {
                    // Отмена или ошибка
                    println!("Удаление отменено");
                }
            }
        });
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
                Self::show_error_dialog(&dialog_window_for_create, "Ошибка", "Имя папки не может быть пустым");
                return;
            }
            
            // Проверяем на недопустимые символы в имени
            if folder_name.contains('/') || folder_name.contains('\0') {
                let message = format!("Недопустимые символы в имени папки: {}\n\nИмя папки не может содержать символы / и \\0", folder_name);
                Self::show_error_dialog(&dialog_window_for_create, "Ошибка", &message);
                return;
            }
            
            let new_dir_path = current_dir_clone.join(&folder_name);
            
            if new_dir_path.exists() {
                let message = format!("Папка с именем '{}' уже существует в данной директории", folder_name);
                Self::show_error_dialog(&dialog_window_for_create, "Ошибка", &message);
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
                    let message = format!("Не удалось создать папку '{}':\n\nОшибка: {}", folder_name, err);
                    Self::show_error_dialog(&dialog_window_for_create, "Ошибка создания папки", &message);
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

    fn rename_file(parent_window: &ApplicationWindow, file_path: &Path, active_panel: &Rc<FilePanel>) {
        if !file_path.exists() {
            println!("Файл/директория не существует: {:?}", file_path);
            return;
        }

        let current_name = file_path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new(""))
            .to_string_lossy()
            .to_string();
        
        let file_type = if file_path.is_dir() { "папку" } else { "файл" };
        
        // Создаем диалоговое окно для переименования
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(&format!("Переименовать {}", file_type))
            .default_width(450)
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
        let label = gtk::Label::new(Some(&format!("Введите новое имя для {}:", file_type)));
        label.set_halign(gtk::Align::Start);
        main_box.append(&label);

        // Поле ввода с текущим именем
        let entry = gtk::Entry::new();
        entry.set_text(&current_name);
        entry.set_hexpand(true);
        main_box.append(&entry);

        // Контейнер для кнопок
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        button_box.set_halign(gtk::Align::End);

        let cancel_button = gtk::Button::with_label("Отмена");
        let rename_button = gtk::Button::with_label("Переименовать");
        rename_button.add_css_class("suggested-action");

        button_box.append(&cancel_button);
        button_box.append(&rename_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));

        let file_path_clone = file_path.to_path_buf();
        let active_panel_clone = active_panel.clone();
        let dialog_window_clone = dialog_window.clone();

        // Обработчик кнопки "Переименовать"
        let entry_clone = entry.clone();
        let dialog_window_for_rename = dialog_window.clone();
        rename_button.connect_clicked(move |_| {
            let new_name = entry_clone.text().trim().to_string();
            
            if new_name.is_empty() {
                println!("Новое имя не может быть пустым");
                return;
            }
            
            if new_name == current_name {
                // Имя не изменилось, просто закрываем диалог
                dialog_window_for_rename.close();
                return;
            }
            
            // Проверяем на недопустимые символы в имени
            if new_name.contains('/') || new_name.contains('\0') {
                println!("Недопустимые символы в имени: {}", new_name);
                return;
            }
            
            let parent_dir = file_path_clone.parent().unwrap_or_else(|| Path::new("/"));
            let new_path = parent_dir.join(&new_name);
            
            if new_path.exists() {
                println!("Файл или папка с именем '{}' уже существует", new_name);
                return;
            }
            
            // Выполняем переименование
            match std::fs::rename(&file_path_clone, &new_path) {
                Ok(()) => {
                    println!("Переименовано: {:?} -> {:?}", file_path_clone, new_path);
                    active_panel_clone.refresh();
                    dialog_window_for_rename.close();
                }
                Err(err) => {
                    println!("Ошибка переименования '{}' -> '{}': {}",
                           file_path_clone.display(), new_name, err);
                }
            }
        });

        // Обработчик кнопки "Отмена"
        cancel_button.connect_clicked(move |_| {
            dialog_window_clone.close();
        });

        // Обработчик Enter в поле ввода
        let rename_button_clone = rename_button.clone();
        entry.connect_activate(move |_| {
            rename_button_clone.emit_clicked();
        });

        // Показываем окно и устанавливаем фокус
        dialog_window.present();
        entry.grab_focus();
        entry.select_region(0, -1);
    }

    // Обновляет состояние кнопок просмотра и редактирования в зависимости от выделенного элемента
    fn update_button_states(view_button: &gtk::Button, edit_button: &gtk::Button, panel: &Rc<FilePanel>) {
        if let Some(selected_file) = panel.get_selected_file() {
            let is_file = selected_file.is_file();
            view_button.set_sensitive(is_file);
            edit_button.set_sensitive(is_file);
        } else {
            // Если ничего не выбрано, делаем кнопки неактивными
            view_button.set_sensitive(false);
            edit_button.set_sensitive(false);
        }
    }

    // Находит кнопку по тексту в HeaderBar
    fn find_button_by_label(header_bar: &HeaderBar, label_text: &str) -> Option<gtk::Button> {
        Self::find_button_in_widget(header_bar.upcast_ref::<gtk::Widget>(), label_text)
    }

    // Рекурсивно ищет кнопку с заданным текстом в виджете и его детях
    fn find_button_in_widget(widget: &gtk::Widget, label_text: &str) -> Option<gtk::Button> {
        // Проверяем, является ли виджет кнопкой с нужным текстом
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            if let Some(button_text) = button.label() {
                if button_text == label_text {
                    return Some(button.clone());
                }
            }
        }
        
        // Рекурсивно проверяем дочерние виджеты
        let mut child = widget.first_child();
        while let Some(current_child) = child {
            if let Some(found_button) = Self::find_button_in_widget(&current_child, label_text) {
                return Some(found_button);
            }
            child = current_child.next_sibling();
        }
        
        None
    }
}