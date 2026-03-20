pub(crate) mod helpers;
pub(crate) mod dialogs;
pub(crate) mod file_view_edit;
pub(crate) mod replace_dialog;
pub(crate) mod checksum;
pub(crate) mod create_rename;
pub(crate) mod delete_ops;
pub(crate) mod move_ops;
pub(crate) mod copy_ops;
pub(crate) mod preferences;

use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, HeaderBar, MenuButton, Paned,
    Orientation, Application, EventControllerKey, gdk,
    gio,
};
use libadwaita::{ToastOverlay, Toast};
use std::rc::Rc;
use std::cell::Cell;
use crate::file_panel::FilePanel;

pub struct AppWindow {
    pub window: ApplicationWindow,
    pub left_panel: Rc<FilePanel>,
    pub right_panel: Rc<FilePanel>,
    pub active_panel: Cell<PanelSide>,
    pub view_button: gtk::Button,
    pub edit_button: gtk::Button,
    pub toast_overlay: ToastOverlay,
    pub settings: gio::Settings,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PanelSide {
    Left,
    Right,
}

impl AppWindow {
    pub fn new(app: &Application) -> Rc<Self> {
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
        menu_model.append(Some("Настройки"), Some("app.preferences"));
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

        // Настройки приложения
        let settings = gio::Settings::new("com.github.grustyfm");
        let show_hidden = settings.boolean("show-hidden-files");

        // Создание файловых панелей
        let home = std::env::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/"));
        let left_panel = FilePanel::new("", home.clone(), show_hidden);
        let right_panel = FilePanel::new("", home, show_hidden);

        paned.set_start_child(Some(left_panel.widget()));
        paned.set_end_child(Some(right_panel.widget()));

        main_box.append(&paned);

        // Добавляем main_box в ToastOverlay
        toast_overlay.set_child(Some(&main_box));

        // Устанавливаем ToastOverlay как дочерний элемент окна
        window.set_child(Some(&toast_overlay));

        let active_panel = Cell::new(PanelSide::Left);

        let app_window = Rc::new(Self {
            window: window.clone(),
            left_panel,
            right_panel,
            active_panel,
            view_button: view_button.clone(),
            edit_button: edit_button.clone(),
            toast_overlay: toast_overlay.clone(),
            settings: settings.clone(),
        });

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

        let window_for_prefs = window.clone();
        let settings_for_prefs = settings.clone();
        let preferences_action = gio::ActionEntry::builder("preferences")
            .activate(move |_app: &Application, _, _| {
                Self::show_preferences_dialog(&window_for_prefs, &settings_for_prefs);
            })
            .build();

        app.add_action_entries([about_action, shortcuts_action, preferences_action]);

        // Обработчики для кнопок в заголовке
        let aw = app_window.clone();
        view_button.connect_clicked(move |_| aw.handle_view());
        let aw = app_window.clone();
        edit_button.connect_clicked(move |_| aw.handle_edit());
        let aw = app_window.clone();
        copy_button.connect_clicked(move |_| aw.handle_copy());
        let aw = app_window.clone();
        move_button.connect_clicked(move |_| aw.handle_move());
        let aw = app_window.clone();
        rename_button.connect_clicked(move |_| aw.handle_rename());
        let aw = app_window.clone();
        new_folder_button.connect_clicked(move |_| aw.handle_create_dir());
        let aw = app_window.clone();
        delete_button.connect_clicked(move |_| aw.handle_delete());

        // Добавление обработчика горячих клавиш
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        let aw = app_window.clone();
        key_controller.connect_key_pressed(move |_controller, key, _code, state| {
            match key {
                gdk::Key::h if state.contains(gdk::ModifierType::CONTROL_MASK) => {
                    aw.toggle_hidden_files();
                }
                gdk::Key::F2 => aw.handle_rename(),
                gdk::Key::F3 => aw.handle_view(),
                gdk::Key::F4 => aw.handle_edit(),
                gdk::Key::F5 => aw.handle_copy(),
                gdk::Key::F6 => aw.handle_move(),
                gdk::Key::F7 => aw.handle_create_dir(),
                gdk::Key::F8 => aw.handle_delete(),
                gdk::Key::Tab => aw.handle_tab(),
                _ => return gtk::glib::Propagation::Proceed,
            }
            gtk::glib::Propagation::Stop
        });
        app_window.window.add_controller(key_controller);

        // Установка коллбэков для переключения активной панели
        let aw = app_window.clone();
        app_window.left_panel.set_on_activate_callback(move || {
            aw.activate_panel(PanelSide::Left);
        });
        let aw = app_window.clone();
        app_window.right_panel.set_on_activate_callback(move || {
            aw.activate_panel(PanelSide::Right);
        });

        // Устанавливаем начальный фокус на левую панель
        app_window.left_panel.grab_focus();
        Self::update_button_states(&app_window.view_button, &app_window.edit_button, &app_window.left_panel);

        // Коллбэки для обновления состояния кнопок при изменении выделения
        let aw = app_window.clone();
        app_window.left_panel.set_on_selection_changed_callback(move || {
            if aw.active_panel.get() == PanelSide::Left {
                Self::update_button_states(&aw.view_button, &aw.edit_button, &aw.left_panel);
            }
        });
        let aw = app_window.clone();
        app_window.right_panel.set_on_selection_changed_callback(move || {
            if aw.active_panel.get() == PanelSide::Right {
                Self::update_button_states(&aw.view_button, &aw.edit_button, &aw.right_panel);
            }
        });

        // Обработчик изменения настройки скрытых файлов из Preferences
        let aw = app_window.clone();
        settings.connect_changed(Some("show-hidden-files"), move |settings, _key| {
            let show = settings.boolean("show-hidden-files");
            aw.left_panel.set_hidden_files_state(show);
            aw.right_panel.set_hidden_files_state(show);
        });

        app_window
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn toggle_hidden_files(&self) {
        self.active_panel_ref().toggle_hidden_files();
    }

    /// Возвращает ссылку на активную панель
    fn active_panel_ref(&self) -> &Rc<FilePanel> {
        match self.active_panel.get() {
            PanelSide::Left => &self.left_panel,
            PanelSide::Right => &self.right_panel,
        }
    }

    /// Возвращает (активную, целевую) панели
    fn panels(&self) -> (&Rc<FilePanel>, &Rc<FilePanel>) {
        match self.active_panel.get() {
            PanelSide::Left => (&self.left_panel, &self.right_panel),
            PanelSide::Right => (&self.right_panel, &self.left_panel),
        }
    }

    /// Показать toast-уведомление
    fn show_toast(&self, message: &str) {
        self.toast_overlay.add_toast(Toast::new(message));
    }

    fn handle_view(&self) {
        let panel = self.active_panel_ref();
        if let Some(selected_file) = panel.get_selected_file() {
            if selected_file.is_file() {
                Self::view_file(&self.window, &selected_file);
            } else if selected_file.is_dir() {
                self.show_toast("Невозможно просмотреть папку");
            }
        }
    }

    fn handle_edit(&self) {
        let panel = self.active_panel_ref();
        if let Some(selected_file) = panel.get_selected_file() {
            if selected_file.is_file() {
                Self::edit_file(&selected_file);
            } else if selected_file.is_dir() {
                self.show_toast("Невозможно редактировать папку");
            }
        }
    }

    fn handle_copy(&self) {
        let (active, target) = self.panels();
        let selected_files = active.get_selected_files();
        if !selected_files.is_empty() {
            let target_path = target.current_path();
            Self::show_copy_dialog_multiple(&self.window, &selected_files, &target_path, active, target);
        }
    }

    fn handle_move(&self) {
        let (active, target) = self.panels();
        let selected_files = active.get_selected_files();
        if !selected_files.is_empty() {
            let target_path = target.current_path();
            Self::move_files_multiple(&selected_files, &target_path, active, target);
        }
    }

    fn handle_rename(&self) {
        let panel = self.active_panel_ref();
        if let Some(selected_file) = panel.get_selected_file() {
            Self::rename_file(&self.window, &selected_file, panel);
        }
    }

    fn handle_create_dir(&self) {
        let panel = self.active_panel_ref();
        let current_dir = panel.current_path();
        Self::create_directory(&self.window, &current_dir, panel);
    }

    fn handle_delete(&self) {
        let panel = self.active_panel_ref();
        let selected_files = panel.get_selected_files();
        if !selected_files.is_empty() {
            Self::delete_files_multiple(&self.window, &selected_files, panel);
        }
    }

    fn handle_tab(&self) {
        let current_side = self.active_panel.get();
        let (new_side, from, to) = match current_side {
            PanelSide::Left => (PanelSide::Right, &self.left_panel, &self.right_panel),
            PanelSide::Right => (PanelSide::Left, &self.right_panel, &self.left_panel),
        };
        self.active_panel.set(new_side);
        from.clear_selection();
        to.select_first_item();
        to.grab_focus();
        Self::update_button_states(&self.view_button, &self.edit_button, to);
    }

    fn activate_panel(&self, side: PanelSide) {
        self.active_panel.set(side);
        let (active, other) = match side {
            PanelSide::Left => (&self.left_panel, &self.right_panel),
            PanelSide::Right => (&self.right_panel, &self.left_panel),
        };
        other.clear_selection();
        Self::update_button_states(&self.view_button, &self.edit_button, active);
    }
}
