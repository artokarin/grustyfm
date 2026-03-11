pub(crate) mod helpers;
pub(crate) mod dialogs;
pub(crate) mod file_view_edit;
pub(crate) mod replace_dialog;
pub(crate) mod checksum;
pub(crate) mod create_rename;
pub(crate) mod delete_ops;
pub(crate) mod move_ops;
pub(crate) mod copy_ops;

use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, HeaderBar, MenuButton, Paned,
    Orientation, Application, EventControllerKey, gdk,
    gio,
};
use libadwaita::{ToastOverlay, Toast};
use std::rc::Rc;
use std::cell::RefCell;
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
}
