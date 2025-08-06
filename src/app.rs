use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, HeaderBar, MenuButton, Paned, Separator,
    Orientation, Application, EventControllerKey, gdk
};
use std::rc::Rc;
use crate::file_panel::FilePanel;

pub struct AppWindow {
    pub window: ApplicationWindow,
    pub left_panel: Rc<FilePanel>,
    pub right_panel: Rc<FilePanel>,
}

impl AppWindow {
    pub fn new(app: &Application) -> Self {
        let window = ApplicationWindow::builder()
            .application(app)
            .title("TotalRustFM")
            .default_width(1200)
            .default_height(800)
            .build();

        // Создание заголовка
        let header = HeaderBar::new();
        header.set_title_widget(Some(&gtk::Label::new(Some("TotalRustFM"))));
        
        // Кнопка меню
        let menu_button = MenuButton::new();
        menu_button.set_icon_name("open-menu-symbolic");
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
        
        let status_left = gtk::Label::new(Some("F3 Просмотр  F4 Редактировать  F5 Копировать  F6 Переместить  F8 Удалить  Ctrl+H Скрытые файлы"));
        status_left.set_hexpand(true);
        status_left.set_halign(gtk::Align::Start);
        status_bar.append(&status_left);

        main_box.append(&status_separator);
        main_box.append(&status_bar);

        window.set_child(Some(&main_box));

        let app_window = Self {
            window,
            left_panel,
            right_panel,
        };

        // Добавление обработчика горячих клавиш
        let key_controller = EventControllerKey::new();
        let left_panel_clone = app_window.left_panel.clone();
        let right_panel_clone = app_window.right_panel.clone();
        
        key_controller.connect_key_pressed(move |_controller, key, _code, state| {
            // Проверяем, что нажаты Ctrl+H
            if state.contains(gdk::ModifierType::CONTROL_MASK) && key == gdk::Key::h {
                left_panel_clone.toggle_hidden_files();
                right_panel_clone.toggle_hidden_files();
                return gtk::glib::Propagation::Stop;
            }
            gtk::glib::Propagation::Proceed
        });

        app_window.window.add_controller(key_controller);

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