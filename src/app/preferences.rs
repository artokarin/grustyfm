use gtk::prelude::*;
use gtk::{gio, ApplicationWindow};
use libadwaita as adw;
use adw::prelude::*;
use tr::tr;

use super::AppWindow;

impl AppWindow {
    pub(crate) fn show_preferences_dialog(parent: &ApplicationWindow, settings: &gio::Settings) {
        let prefs_window = adw::PreferencesWindow::builder()
            .transient_for(parent)
            .modal(true)
            .title(tr!("Preferences"))
            .build();

        // The "General" page
        let page = adw::PreferencesPage::builder()
            .title(tr!("preferences page" => "General"))
            .icon_name("preferences-other-symbolic")
            .build();

        // The "Display" group
        let group = adw::PreferencesGroup::builder()
            .title(tr!("preferences group" => "Display"))
            .build();

        // The hidden-files switch
        let hidden_row = adw::SwitchRow::builder()
            .title(tr!("Show hidden files"))
            .subtitle(tr!("Files and folders whose name begins with a dot"))
            .build();

        // A two-way binding to GSettings
        settings
            .bind("show-hidden-files", &hidden_row, "active")
            .build();

        group.add(&hidden_row);
        page.add(&group);
        prefs_window.add(&page);

        prefs_window.present();
    }
}
