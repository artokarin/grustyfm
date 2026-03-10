use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, HeaderBar, MenuButton, Paned,
    Orientation, Application, EventControllerKey, gdk, Window, ScrolledWindow,
    TextView, AboutDialog, AlertDialog, gio, Switch
};
use gtk::glib;
use libadwaita::{ToastOverlay, Toast};
use std::rc::Rc;
use std::cell::RefCell;
use std::path::Path;
use crate::file_panel::FilePanel;
use crate::progress_dialog::{ProgressDialog, MultiFileProgressDialog};
use crate::copy_manager::CopyManager;
use md5::Context;
use std::io::Read;
use chrono::{DateTime, Local};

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

#[derive(Debug, Clone)]
struct ChecksumResult {
    source_path: std::path::PathBuf,
    target_path: std::path::PathBuf,
    source_checksum: Option<String>,
    target_checksum: Option<String>,
    checksums_match: bool,
    error_message: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum ReplaceDecision {
    Replace,
    Skip,
    Cancel,
    ReplaceAll,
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

    // Создание текстуры из SVG строки
    fn create_texture_from_svg_string(svg_content: &str) -> Result<gtk::gdk::Texture, std::boxed::Box<dyn std::error::Error>> {
        // Преобразуем SVG строку в байты
        let svg_bytes = svg_content.as_bytes();
        
        // Создаем glib::Bytes из байтов
        let bytes = glib::Bytes::from(svg_bytes);
        
        // Создаем текстуру напрямую из байтов
        let texture = gtk::gdk::Texture::from_bytes(&bytes)?;
        
        Ok(texture)
    }

    fn show_about_dialog(parent_window: &ApplicationWindow) {
        // Встраиваем SVG иконку как строку во время компиляции
        const LOGO_SVG: &str = include_str!("../assets/icons/org.github.grustyfm.svg");
        
        // Создаем текстуру из встроенной SVG строки
        let logo_texture = match Self::create_texture_from_svg_string(LOGO_SVG) {
            Ok(texture) => Some(texture),
            Err(e) => {
                eprintln!("Не удалось создать текстуру из встроенного SVG: {:?}", e);
                None
            }
        };

        let mut about_builder = AboutDialog::builder()
            .transient_for(parent_window)
            .modal(true)
            .program_name("GRustyFM")
            .version("0.1.0")
            .comments("Двухпанельный файловый менеджер в стиле Total Commander")
            .copyright("© 2025")
            .license_type(gtk::License::MitX11)
            .website("https://github.com/artokarin/grustyfm")
            .website_label("GitHub");

        // Устанавливаем кастомную иконку если удалось создать
        if let Some(texture) = logo_texture {
            about_builder = about_builder.logo(&texture);
        } else {
            // Резервная иконка если не удалось создать текстуру из SVG
            about_builder = about_builder.logo_icon_name("folder-manager");
        }

        let about = about_builder.build();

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

    fn copy_directory_recursive_with_checksum(source: &Path, target: &Path, verify_checksums: bool) -> std::io::Result<Vec<ChecksumResult>> {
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

    fn move_files_multiple(source_paths: &[std::path::PathBuf], target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>) {
        Self::process_move_files_sequentially(source_paths.to_vec(), target_dir.to_path_buf(), source_panel.clone(), target_panel.clone(), 0, false);
    }

    fn copy_files_multiple_sequential(source_paths: &[std::path::PathBuf], target_dir: &Path, source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>, verify_checksums: bool, parent_window: &ApplicationWindow) {
        // Новая реализация с единым прогресс-диалогом
        Self::perform_multiple_copy_operation(source_paths, target_dir, source_panel, target_panel, verify_checksums, parent_window);
    }

    fn process_copy_files_sequentially(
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

    fn process_move_files_sequentially(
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

    // Копирование файла с опциональной проверкой контрольных сумм
    fn copy_file_with_checksum(source_path: &Path, target_dir: &Path, _source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>, verify_checksums: bool, parent_window: &ApplicationWindow) {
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

    // Показ диалога замены файла
    fn show_replace_dialog<F>(
        parent_window: &ApplicationWindow,
        source_path: &Path,
        target_path: &Path,
        operation_name: &str,
        show_replace_all: bool,
        callback: F,
    ) where
        F: Fn(ReplaceDecision) + 'static,
    {
        let _source_name = source_path.file_name().unwrap_or_default().to_string_lossy();
        let target_name = target_path.file_name().unwrap_or_default().to_string_lossy();
        
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(&format!("Конфликт при {}", operation_name))
            .default_width(600)
            .default_height(350)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = Box::new(Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Заголовок с иконкой предупреждения
        let header_box = Box::new(Orientation::Horizontal, 12);
        
        let warning_icon = gtk::Image::new();
        warning_icon.set_icon_name(Some("dialog-warning-symbolic"));
        warning_icon.set_pixel_size(32);
        
        // Определяем тип объекта (файл или папка)
        let is_directory = source_path.is_dir();
        let _object_type = if is_directory { "папка" } else { "файл" };
        let object_type_capitalized = if is_directory { "Папка" } else { "Файл" };
        
        let title_label = gtk::Label::new(Some(&format!("{} уже существует", object_type_capitalized)));
        title_label.add_css_class("heading");
        title_label.set_halign(gtk::Align::Start);
        
        header_box.append(&warning_icon);
        header_box.append(&title_label);
        main_box.append(&header_box);
        
        // Описание конфликта
        let description = format!(
            "{} с именем \"{}\" уже существует в целевой папке.\n\nЧто вы хотите сделать?",
            object_type_capitalized, target_name
        );
        let desc_label = gtk::Label::new(Some(&description));
        desc_label.set_halign(gtk::Align::Start);
        desc_label.set_wrap(true);
        main_box.append(&desc_label);

        // Информация о файлах/папках
        let info_frame_title = if is_directory { "Информация о папках" } else { "Информация о файлах" };
        let files_frame = gtk::Frame::new(Some(info_frame_title));
        let files_box = Box::new(Orientation::Vertical, 12);
        files_box.set_margin_top(12);
        files_box.set_margin_bottom(12);
        files_box.set_margin_start(16);
        files_box.set_margin_end(16);

        // Исходный объект
        let source_box = Box::new(Orientation::Vertical, 4);
        let source_title_text = if is_directory { "Исходная папка:" } else { "Исходный файл:" };
        let source_title = gtk::Label::new(Some(source_title_text));
        source_title.add_css_class("heading");
        source_title.set_halign(gtk::Align::Start);
        
        let source_path_label = gtk::Label::new(Some(&source_path.display().to_string()));
        source_path_label.add_css_class("monospace");
        source_path_label.set_halign(gtk::Align::Start);
        source_path_label.set_wrap(true);
        source_path_label.set_selectable(true);

        // Дополнительная информация о исходном объекте
        let source_info = Self::get_file_info(source_path);
        let source_info_label = gtk::Label::new(Some(&source_info));
        source_info_label.add_css_class("caption");
        source_info_label.set_halign(gtk::Align::Start);

        source_box.append(&source_title);
        source_box.append(&source_path_label);
        source_box.append(&source_info_label);
        files_box.append(&source_box);

        // Существующий объект
        let target_box = Box::new(Orientation::Vertical, 4);
        let target_title_text = if is_directory { "Существующая папка:" } else { "Существующий файл:" };
        let target_title = gtk::Label::new(Some(target_title_text));
        target_title.add_css_class("heading");
        target_title.set_halign(gtk::Align::Start);
        
        let target_path_label = gtk::Label::new(Some(&target_path.display().to_string()));
        target_path_label.add_css_class("monospace");
        target_path_label.set_halign(gtk::Align::Start);
        target_path_label.set_wrap(true);
        target_path_label.set_selectable(true);

        // Дополнительная информация о существующем объекте
        let target_info = Self::get_file_info(target_path);
        let target_info_label = gtk::Label::new(Some(&target_info));
        target_info_label.add_css_class("caption");
        target_info_label.set_halign(gtk::Align::Start);

        target_box.append(&target_title);
        target_box.append(&target_path_label);
        target_box.append(&target_info_label);
        files_box.append(&target_box);

        files_frame.set_child(Some(&files_box));
        main_box.append(&files_frame);

        // Кнопки
        let button_box = Box::new(Orientation::Horizontal, 6);
        button_box.set_halign(gtk::Align::End);

        let cancel_button = gtk::Button::with_label("Отмена");
        let skip_button = gtk::Button::with_label("Пропустить");
        let replace_button = gtk::Button::with_label("Заменить");
        replace_button.add_css_class("destructive-action");

        button_box.append(&cancel_button);
        button_box.append(&skip_button);
        button_box.append(&replace_button);

        // Добавляем кнопку "Заменить все" только если нужно (ДО установки содержимого диалога)
        let replace_all_button = if show_replace_all {
            let button = gtk::Button::with_label("Заменить все");
            button.add_css_class("destructive-action");
            button_box.append(&button);
            Some(button)
        } else {
            None
        };

        main_box.append(&button_box);
        dialog_window.set_child(Some(&main_box));

        // Обработчики кнопок
        let dialog_clone = dialog_window.clone();
        let callback_clone = Rc::new(callback);
        
        // Подключаем обработчик для кнопки "Заменить все", если она есть
        if let Some(replace_all_btn) = replace_all_button {
            let callback_for_replace_all = callback_clone.clone();
            let dialog_for_replace_all = dialog_clone.clone();
            replace_all_btn.connect_clicked(move |_| {
                callback_for_replace_all(ReplaceDecision::ReplaceAll);
                dialog_for_replace_all.close();
            });
        }
        
        let callback_for_cancel = callback_clone.clone();
        let dialog_for_cancel = dialog_clone.clone();
        cancel_button.connect_clicked(move |_| {
            callback_for_cancel(ReplaceDecision::Cancel);
            dialog_for_cancel.close();
        });

        let callback_for_skip = callback_clone.clone();
        let dialog_for_skip = dialog_clone.clone();
        skip_button.connect_clicked(move |_| {
            callback_for_skip(ReplaceDecision::Skip);
            dialog_for_skip.close();
        });

        let callback_for_replace = callback_clone.clone();
        let dialog_for_replace = dialog_clone.clone();
        replace_button.connect_clicked(move |_| {
            callback_for_replace(ReplaceDecision::Replace);
            dialog_for_replace.close();
        });

        dialog_window.present();
        cancel_button.grab_focus();
    }

    // Получение информации о файле (размер, дата изменения)
    fn get_file_info(file_path: &Path) -> String {
        if let Ok(metadata) = file_path.metadata() {
            let size = if metadata.is_dir() {
                "Папка".to_string()
            } else {
                let size_bytes = metadata.len();
                Self::format_file_size(size_bytes)
            };

            if let Ok(modified) = metadata.modified() {
                let datetime: DateTime<Local> = modified.into();
                format!("{}, {}", size, datetime.format("%d.%m.%Y %H:%M"))
            } else {
                size
            }
        } else {
            "Недоступно".to_string()
        }
    }

    // Форматирование размера файла
    fn format_file_size(size: u64) -> String {
        const UNITS: &[&str] = &["Б", "КБ", "МБ", "ГБ", "ТБ"];
        let mut size = size as f64;
        let mut unit_index = 0;

        while size >= 1024.0 && unit_index < UNITS.len() - 1 {
            size /= 1024.0;
            unit_index += 1;
        }

        if unit_index == 0 {
            format!("{} {}", size as u64, UNITS[unit_index])
        } else {
            format!("{:.1} {}", size, UNITS[unit_index])
        }
    }

    // Выполнение операции копирования с возвратом результатов проверки контрольных сумм
    fn perform_copy_operation_with_results(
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
    fn perform_copy_operation(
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
    fn perform_multiple_copy_operation(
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
    fn check_file_conflicts_and_copy(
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

    // Вспомогательная функция для обработки проверки контрольных сумм
    fn handle_checksum_verification_if_needed(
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
                // Используем простой подход через создание нового окна, так как ApplicationWindow не Send
                if !checksum_results.is_empty() {
                    glib::idle_add_once(move || {
                        // Создаём простое диалоговое окно без привязки к родительскому окну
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

    // Запуск фактической операции копирования после разрешения конфликтов
    fn start_actual_copy_operation(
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
    fn copy_files_multiple_with_checksum(source_paths: &[std::path::PathBuf], target_dir: &Path, _source_panel: &Rc<FilePanel>, target_panel: &Rc<FilePanel>, verify_checksums: bool, parent_window: &ApplicationWindow) {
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

    // Вычисление MD5 контрольной суммы файла
    fn calculate_md5_checksum(file_path: &Path) -> std::io::Result<String> {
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

    // Показ диалога с результатом проверки контрольных сумм
    fn show_checksum_verification_dialog(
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
    fn show_directory_checksum_verification_dialog(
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

        // Основной контейнер
        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Подсчет статистики
        let total_files = checksum_results.len();
        let successful_matches = checksum_results.iter().filter(|r| r.checksums_match).count();
        let failed_matches = checksum_results.iter().filter(|r| !r.checksums_match).count();
        let errors = checksum_results.iter().filter(|r| r.error_message.is_some()).count();

        // Заголовок с общим результатом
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
            
            // Выделяем цветом проблемные статистики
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

        // Список файлов с результатами (только если есть ошибки или не все файлы прошли проверку)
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

            // Показываем только файлы с проблемами
            for result in checksum_results.iter().filter(|r| !r.checksums_match || r.error_message.is_some()) {
                let file_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
                file_box.add_css_class("card");
                file_box.set_margin_top(8);
                file_box.set_margin_bottom(8);
                file_box.set_margin_start(12);
                file_box.set_margin_end(12);

                // Имя файла с иконкой статуса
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

                // Показываем сообщение об ошибке, если есть
                if let Some(error_message) = &result.error_message {
                    let error_label = gtk::Label::new(Some(error_message));
                    error_label.add_css_class("error");
                    error_label.set_halign(gtk::Align::Start);
                    error_label.set_wrap(true);
                    file_box.append(&error_label);
                }

                // Показываем контрольные суммы, если есть
                if let (Some(source_checksum), Some(target_checksum)) = (&result.source_checksum, &result.target_checksum) {
                    let checksum_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    
                    let source_checksum_label = gtk::Label::new(Some(&format!("Исходный: {}", source_checksum)));
                    source_checksum_label.add_css_class("monospace");
                    source_checksum_label.add_css_class("caption");
                    source_checksum_label.set_halign(gtk::Align::Start);
                    
                    let target_checksum_label = gtk::Label::new(Some(&format!("Целевой:  {}", target_checksum)));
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
    fn show_multiple_files_checksum_verification_dialog(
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

        // Основной контейнер
        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Подсчет статистики
        let total_files = checksum_results.len();
        let successful_matches = checksum_results.iter().filter(|r| r.checksums_match).count();
        let failed_matches = checksum_results.iter().filter(|r| !r.checksums_match).count();
        let errors = checksum_results.iter().filter(|r| r.error_message.is_some()).count();

        // Заголовок с общим результатом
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
            
            // Выделяем цветом проблемные статистики
            if i == 2 && failed_matches > 0 {
                stat_label.add_css_class("error");
            } else if i == 3 && errors > 0 {
                stat_label.add_css_class("error");
            }
            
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

            // Показываем файлы с проблемами в начале, затем успешные
            let mut sorted_results = checksum_results.clone();
            sorted_results.sort_by(|a, b| {
                // Сначала ошибки и несовпадения, потом успешные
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

                // Имя файла с иконкой статуса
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

                // Показываем сообщение об ошибке, если есть
                if let Some(error_message) = &result.error_message {
                    let error_label = gtk::Label::new(Some(error_message));
                    error_label.add_css_class("error");
                    error_label.set_halign(gtk::Align::Start);
                    error_label.set_wrap(true);
                    file_box.append(&error_label);
                } else if result.checksums_match {
                    // Для успешных файлов показываем краткую информацию
                    let success_label = gtk::Label::new(Some("✓ Контрольная сумма совпадает"));
                    success_label.add_css_class("success");
                    success_label.add_css_class("caption");
                    success_label.set_halign(gtk::Align::Start);
                    file_box.append(&success_label);
                }

                // Показываем контрольные суммы для всех файлов, если они есть
                if let (Some(source_checksum), Some(target_checksum)) = (&result.source_checksum, &result.target_checksum) {
                    let checksum_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    
                    let source_checksum_label = gtk::Label::new(Some(&format!("Исходный: {}", source_checksum)));
                    source_checksum_label.add_css_class("monospace");
                    source_checksum_label.add_css_class("caption");
                    source_checksum_label.set_halign(gtk::Align::Start);
                    
                    let target_checksum_label = gtk::Label::new(Some(&format!("Целевой:  {}", target_checksum)));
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
    fn show_checksum_results_dialog(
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

        // Основной контейнер
        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Подсчет статистики
        let total_files = checksum_results.len();
        let successful_matches = checksum_results.iter().filter(|r| r.checksums_match).count();
        let failed_matches = checksum_results.iter().filter(|r| !r.checksums_match).count();
        let errors = checksum_results.iter().filter(|r| r.error_message.is_some()).count();

        // Заголовок с общим результатом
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
            
            // Выделяем цветом проблемные статистики
            if i == 2 && failed_matches > 0 {
                stat_label.add_css_class("error");
            } else if i == 3 && errors > 0 {
                stat_label.add_css_class("error");
            }
            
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

    // Выполнение операции перемещения (выделено в отдельную функцию)
    fn perform_move_operation(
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
                println!("Не удалось получить родительское окно для операции перемещения");
                return;
            }
        };

        let file_name = source_path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        
        // Создаём прогресс-диалог для перемещения
        let progress_dialog = ProgressDialog::new(
            &parent_window,
            "Перемещение файла",
            &file_name,
        );
        
        // Получаем reporter из диалога и показываем диалог
        let progress_reporter = progress_dialog.get_reporter();
        progress_dialog.show();
        
        // Создаём менеджер копирования с reporter
        let copy_manager = CopyManager::new(progress_reporter);
        
        let target_path = target_dir.join(source_path.file_name().unwrap());
        let source_path_clone = source_path.to_path_buf();
        let _target_panel_clone = target_panel.clone();
        let _source_panel_clone = source_panel.clone();
        
        if source_path.is_dir() {
            // Перемещение директории - сначала копируем асинхронно, потом удаляем
            copy_manager.copy_directory_async(
                source_path_clone.clone(),
                target_path.clone(),
                move |result| {
                    match result {
                        Ok(()) => {
                            // После успешного копирования удаляем исходную директорию
                            match std::fs::remove_dir_all(&source_path_clone) {
                                Ok(()) => {
                                    println!("✓ Директория перемещена: {:?} -> {:?}", source_path_clone, target_path);
                                }
                                Err(err) => {
                                    let message = format!(
                                        "Директория скопирована, но не удалось удалить исходную: {}",
                                        err
                                    );
                                    println!("⚠ Предупреждение: {}", message);
                                    // Пытаемся удалить скопированную директорию чтобы не было дублирования
                                    let _ = std::fs::remove_dir_all(&target_path);
                                }
                            }
                        }
                        Err(error) => {
                            if error.kind() != std::io::ErrorKind::Interrupted {
                                println!("✗ Ошибка перемещения директории: {}", error);
                            }
                        }
                    }
                }
            );
        } else {
            // Перемещение файла - сначала копируем асинхронно, потом удаляем
            copy_manager.copy_file_async(
                source_path_clone.clone(),
                target_path.clone(),
                move |result| {
                    match result {
                        Ok(()) => {
                            // После успешного копирования удаляем исходный файл
                            match std::fs::remove_file(&source_path_clone) {
                                Ok(()) => {
                                    println!("✓ Файл перемещен: {:?} -> {:?}", source_path_clone, target_path);
                                }
                                Err(err) => {
                                    let message = format!(
                                        "Файл скопирован, но не удалось удалить исходный: {}",
                                        err
                                    );
                                    println!("⚠ Предупреждение: {}", message);
                                    // Пытаемся удалить скопированный файл чтобы не было дублирования
                                    let _ = std::fs::remove_file(&target_path);
                                }
                            }
                        }
                        Err(error) => {
                            if error.kind() != std::io::ErrorKind::Interrupted {
                                println!("✗ Ошибка перемещения файла: {}", error);
                            }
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