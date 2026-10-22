// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;
use gtk::{gio, glib, ApplicationWindow};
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

        let breadcrumbs_row = adw::SwitchRow::builder()
            .title(tr!("Show the path as buttons"))
            .subtitle(tr!("One button per folder; Ctrl+L switches to typing a path"))
            .build();
        settings
            .bind(crate::file_panel::BREADCRUMBS_KEY, &breadcrumbs_row, "active")
            .build();
        group.add(&breadcrumbs_row);

        page.add(&group);

        // The "Viewing" group
        let viewing_group = adw::PreferencesGroup::builder()
            .title(tr!("preferences group" => "Viewing"))
            .build();

        let previewer_row = adw::SwitchRow::builder()
            .title(tr!("External previewer"))
            .subtitle(tr!("Use GNOME Sushi to preview images, PDFs, video and fonts"))
            .build();

        settings
            .bind("use-external-previewer", &previewer_row, "active")
            .build();

        viewing_group.add(&previewer_row);
        page.add(&viewing_group);

        // The "History" group
        let history_group = adw::PreferencesGroup::builder()
            .title(tr!("preferences group" => "History"))
            .build();
        let history_row = adw::SwitchRow::builder()
            .title(tr!("Keep a history"))
            .subtitle(tr!(
                "The path entry suggests the folders visited; turning it off erases the history"
            ))
            .build();
        settings
            .bind(crate::places::SAVE_KEY, &history_row, "active")
            .build();
        history_group.add(&history_row);
        page.add(&history_group);

        page.add(&terminal_group(settings));

        prefs_window.add(&page);
        prefs_window.add(&super::column_chooser::page(settings, &prefs_window));
        prefs_window.present();

        // Whether the previewer exists is answered by the bus, so the dialog goes up
        // first and the row is corrected when the answer arrives. Leaving the switch
        // usable while the setting does nothing would be a lie, hence set_sensitive.
        match parent.application().and_then(|app| app.dbus_connection()) {
            Some(connection) => crate::previewer::is_available(
                &connection,
                glib::clone!(
                    #[weak]
                    viewing_group,
                    #[weak]
                    previewer_row,
                    move |available| {
                        if !available {
                            mark_previewer_missing(&viewing_group, &previewer_row);
                        }
                    }
                ),
            ),
            // Without a session bus the previewer cannot be reached either.
            None => mark_previewer_missing(&viewing_group, &previewer_row),
        }
    }
}

/// The terminal F9 opens: a command of the user's, or the one found.
///
/// Bound to the setting as it is typed — it is read when a terminal is opened, not before —
/// and the group says which terminal an empty line stands for.
fn terminal_group(settings: &gio::Settings) -> adw::PreferencesGroup {
    let found = match crate::terminal::detected() {
        Some(name) => tr!("Started in the panel's folder. Leave it empty for the one found: {}", name),
        None => tr!("Started in the panel's folder. No terminal was found, so name one here."),
    };
    let group = adw::PreferencesGroup::builder()
        .title(tr!("preferences group" => "Terminal"))
        .description(found)
        .build();
    let row = adw::EntryRow::builder()
        .title(tr!("Terminal command"))
        .build();
    settings
        .bind(crate::terminal::TERMINAL_KEY, &row, "text")
        .build();
    group.add(&row);
    group
}

/// Disables the switch and says why.
fn mark_previewer_missing(group: &adw::PreferencesGroup, row: &adw::SwitchRow) {
    row.set_sensitive(false);

    let hint = adw::ActionRow::builder()
        .title(tr!("GNOME Sushi is not installed"))
        .subtitle(tr!(
            "Install the gnome-sushi package to preview files without leaving the panel."
        ))
        // The sentence is longer than a row is wide, and a truncated instruction is
        // worse than none.
        .subtitle_lines(0)
        .build();
    hint.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));

    group.add(&hint);
}
