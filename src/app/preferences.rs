// SPDX-License-Identifier: GPL-3.0-or-later

use adw::prelude::*;
use gtk::prelude::*;
use gtk::{ApplicationWindow, gio, glib};
use libadwaita as adw;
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

        page.add(&file_manager_group());

        // The "Display" group
        let group =
            adw::PreferencesGroup::builder().title(tr!("preferences group" => "Display")).build();

        // The hidden-files switch
        let hidden_row = adw::SwitchRow::builder()
            .title(tr!("Show hidden files"))
            .subtitle(tr!("Files and folders whose name begins with a dot"))
            .build();

        // A two-way binding to GSettings
        settings.bind("show-hidden-files", &hidden_row, "active").build();

        group.add(&hidden_row);

        let breadcrumbs_row = adw::SwitchRow::builder()
            .title(tr!("Show the path as buttons"))
            .subtitle(tr!("One button per folder; Ctrl+L switches to typing a path"))
            .build();
        settings.bind(crate::file_panel::BREADCRUMBS_KEY, &breadcrumbs_row, "active").build();
        group.add(&breadcrumbs_row);

        let split_row = adw::SwitchRow::builder()
            .title(tr!("Remember where the panels are divided"))
            .subtitle(tr!("If off, the panels are of equal width at every start"))
            .build();
        settings.bind(super::window_state::REMEMBER_SPLIT_KEY, &split_row, "active").build();
        group.add(&split_row);

        page.add(&group);

        // The "Viewing" group
        let viewing_group =
            adw::PreferencesGroup::builder().title(tr!("preferences group" => "Viewing")).build();

        let previewer_row = adw::SwitchRow::builder()
            .title(tr!("External previewer"))
            .subtitle(tr!("Use GNOME Sushi to preview images, PDFs, video and fonts"))
            .build();

        settings.bind("use-external-previewer", &previewer_row, "active").build();

        viewing_group.add(&previewer_row);
        page.add(&viewing_group);

        // The "History" group
        let history_group =
            adw::PreferencesGroup::builder().title(tr!("preferences group" => "History")).build();
        let history_row = adw::SwitchRow::builder()
            .title(tr!("Keep a history"))
            .subtitle(tr!(
                "The path entry suggests the folders visited; turning it off erases the history"
            ))
            .build();
        settings.bind(crate::places::SAVE_KEY, &history_row, "active").build();
        history_group.add(&history_row);
        page.add(&history_group);

        page.add(&copying_group(settings));
        page.add(&deletion_group(settings));
        page.add(&drop_group(settings));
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

/// Whether this is the desktop's file manager. Not a setting of ours: the default
/// application for folders, read as the window opens — see [`crate::file_manager`].
fn file_manager_group() -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let row = adw::SwitchRow::builder()
        // The error of a change that failed is shown here, and it is no markup.
        .use_markup(false)
        .title(tr!("Default file manager"))
        .active(crate::file_manager::is_default())
        .build();
    let say_what_it_does = |row: &adw::SwitchRow| {
        let others = crate::file_manager::others_service().filter(|_| row.is_active());
        row.set_subtitle(&match others {
            Some(file) => tr!(
                "Folders open in GrustyFM. \"Show in folder\" in other programs starts what the file {} says: it is not GrustyFM's, and was left as it is",
                crate::utils::format_path_for_display(&file)
            ),
            None => tr!(
                "Folders open in GrustyFM, from other programs too, as a browser's \"Show in folder\""
            ),
        });
    };
    say_what_it_does(&row);
    if !crate::file_manager::installed() {
        row.set_sensitive(false);
        row.set_subtitle(&tr!("GrustyFM has to be installed first: sudo make install"));
    }
    row.connect_active_notify(move |row| {
        let on = row.is_active();
        if on == crate::file_manager::is_default() {
            return;
        }
        if let Err(error) = crate::file_manager::set_default(on) {
            tracing::warn!(%error, "The default file manager could not be changed");
            row.set_subtitle(&tr!("Could not change it: {}", error));
            row.set_active(!on);
            return;
        }
        say_what_it_does(row);
    });
    group.add(&row);
    group
}

/// Whether F5 and F6 act at once, or open their dialogs first.
fn copying_group(settings: &gio::Settings) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(tr!("preferences group" => "Copying and moving"))
        .build();
    let copy_row = adw::SwitchRow::builder()
        .title(tr!("Copy with F5 at once, without the dialog"))
        .subtitle(tr!("With the dialog's defaults. Shift+F5, and a click on the F5 button with \
             Shift or Ctrl, open the dialog"))
        .build();
    settings.bind(super::copy_ops::COPY_AT_ONCE_KEY, &copy_row, "active").build();
    group.add(&copy_row);
    let move_row = adw::SwitchRow::builder()
        .title(tr!("Move with F6 at once, without the dialog"))
        .subtitle(tr!("With the dialog's defaults. Shift+F6, and a click on the F6 button with \
             Shift or Ctrl, open the dialog"))
        .build();
    settings.bind(super::move_ops::MOVE_AT_ONCE_KEY, &move_row, "active").build();
    group.add(&move_row);
    let copy_background_row = adw::SwitchRow::builder()
        .title(tr!("Copy in the background"))
        .subtitle(tr!("Start copying in the background right away. The progress window can be \
             opened from the background operations menu"))
        .build();
    settings.bind(super::copy_ops::COPY_IN_BACKGROUND_KEY, &copy_background_row, "active").build();
    group.add(&copy_background_row);
    let move_background_row = adw::SwitchRow::builder()
        .title(tr!("Move in the background"))
        .subtitle(tr!("Start moving in the background right away. The progress window can be \
             opened from the background operations menu"))
        .build();
    settings.bind(super::move_ops::MOVE_IN_BACKGROUND_KEY, &move_background_row, "active").build();
    group.add(&move_background_row);
    group
}

/// Whether deleting past the wastebasket waits for a name, or a number, to be typed.
fn deletion_group(settings: &gio::Settings) -> adw::PreferencesGroup {
    let group =
        adw::PreferencesGroup::builder().title(tr!("preferences group" => "Deletion")).build();
    let row = adw::SwitchRow::builder()
        .title(tr!("Ask for confirmation before deleting permanently"))
        .subtitle(tr!("For one file or folder its name is typed, for several how many there are"))
        .build();
    settings.bind(super::delete_ops::CONFIRM_PERMANENT_KEY, &row, "active").build();
    group.add(&row);
    group
}

/// What dropping files does: the action with no key held, and whether a copy or a move
/// asks first.
fn drop_group(settings: &gio::Settings) -> adw::PreferencesGroup {
    use crate::file_panel::{DROP_ACTION_KEY, DROP_ASKS_KEY, DROP_MOVE_ASKS_KEY, DropMode};

    let group = adw::PreferencesGroup::builder()
        .title(tr!("preferences group" => "Drag and drop"))
        .description(tr!("Ctrl copies and Shift moves, whatever is chosen here"))
        .build();

    // In the order of DropMode::ALL.
    let choices =
        gtk::StringList::new(&[&tr!("Copy"), &tr!("Move within a disk, copy onto another")]);
    // The choice as the subtitle, under the title: beside it the second one was cut short.
    let action_row = adw::ComboRow::builder()
        .title(tr!("Dropping files"))
        // Before the list, or the first choice is not written there until another is made.
        .use_subtitle(true)
        .model(&choices)
        .build();
    settings
        .bind(DROP_ACTION_KEY, &action_row, "selected")
        .mapping(|variant, _| {
            let mode = DropMode::from_setting(&variant.get::<String>()?);
            let index = DropMode::ALL.iter().position(|&each| each == mode)?;
            Some((index as u32).to_value())
        })
        .set_mapping(|value, _| {
            let mode = DropMode::ALL.get(value.get::<u32>().ok()? as usize)?;
            Some(mode.setting().to_variant())
        })
        .build();
    group.add(&action_row);

    let asks_row = adw::SwitchRow::builder()
        .title(tr!("Ask before copying"))
        .subtitle(tr!(
            "When copying by dragging, first show the dialog to set the options and confirm"
        ))
        .build();
    settings.bind(DROP_ASKS_KEY, &asks_row, "active").build();
    group.add(&asks_row);

    let move_asks_row = adw::SwitchRow::builder()
        .title(tr!("Ask before moving"))
        .subtitle(tr!(
            "When moving by dragging, first show the dialog to set the options and confirm"
        ))
        .build();
    settings.bind(DROP_MOVE_ASKS_KEY, &move_asks_row, "active").build();
    group.add(&move_asks_row);

    group
}

/// The terminal F9 opens: a command of the user's, or the one found.
///
/// Bound to the setting as it is typed — it is read when a terminal is opened, not before —
/// and the group says which terminal an empty line stands for.
fn terminal_group(settings: &gio::Settings) -> adw::PreferencesGroup {
    let found = match crate::terminal::detected() {
        Some(name) => {
            tr!("Started in the panel's folder. Leave it empty for the one found: {}", name)
        }
        None => tr!("Started in the panel's folder. No terminal was found, so name one here."),
    };
    let group = adw::PreferencesGroup::builder()
        .title(tr!("preferences group" => "Terminal"))
        .description(found)
        .build();
    let row = adw::EntryRow::builder().title(tr!("Terminal command")).build();
    settings.bind(crate::terminal::TERMINAL_KEY, &row, "text").build();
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
