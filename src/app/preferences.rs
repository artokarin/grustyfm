use gtk::prelude::*;
use gtk::{gio, ApplicationWindow};
use libadwaita as adw;
use adw::prelude::*;

use super::AppWindow;

impl AppWindow {
    pub(crate) fn show_preferences_dialog(parent: &ApplicationWindow, settings: &gio::Settings) {
        let prefs_window = adw::PreferencesWindow::builder()
            .transient_for(parent)
            .modal(true)
            .title("Настройки")
            .build();

        // Страница «Общие»
        let page = adw::PreferencesPage::builder()
            .title("Общие")
            .icon_name("preferences-other-symbolic")
            .build();

        // Группа «Отображение»
        let group = adw::PreferencesGroup::builder()
            .title("Отображение")
            .build();

        // Переключатель скрытых файлов
        let hidden_row = adw::SwitchRow::builder()
            .title("Показывать скрытые файлы")
            .subtitle("Файлы и папки, начинающиеся с точки")
            .build();

        // Двусторонняя привязка к GSettings
        settings
            .bind("show-hidden-files", &hidden_row, "active")
            .build();

        group.add(&hidden_row);
        page.add(&group);
        prefs_window.add(&page);

        prefs_window.present();
    }
}
