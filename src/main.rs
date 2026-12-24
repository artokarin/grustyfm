// SPDX-License-Identifier: GPL-3.0-or-later

mod admin;
mod app;
mod archive;
mod aside;
mod attributes;
mod checksum;
mod copy_manager;
mod copy_plan;
mod decoding;
mod deletion;
mod destination;
mod errors;
mod file_entry;
mod file_manager;
mod file_panel;
mod fingerprint;
mod folder_size;
mod gfile;
mod i18n;
mod in_turn;
mod journal;
mod links;
mod location;
mod merge;
mod modes;
mod mounts;
mod name_pattern;
mod open_with;
mod operations;
mod places;
mod previewer;
mod progress_dialog;
mod remote;
mod search;
mod search_history;
mod settings;
mod state_file;
mod terminal;
mod thread_pool;
mod transfer_look;
mod trash;
mod ui;
mod unreadable;
mod utils;
mod within;

use gtk::prelude::*;
use gtk::{Application, gio, glib};
use libadwaita as adw;
use tr::tr;
use tracing_subscriber::EnvFilter;

pub(crate) const APP_ID: &str = "io.github.artokarin.GrustyFM";

fn main() -> glib::ExitCode {
    // Logging
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("grustyfm=info")),
        )
        .init();

    // Translations come before everything else that can produce visible text — and in
    // particular before any widget is built, because a class template is translated
    // while it is being parsed, which happens on first instantiation.
    i18n::init();

    // libadwaita, and GTK under it: which sets the locale (see i18n.rs).
    if let Err(error) = adw::init() {
        eprintln!("{}", tr!("Failed to initialise libadwaita: {}", error));
        return glib::ExitCode::FAILURE;
    }

    // Settings are read before the main loop starts: the application cannot run
    // without its schema, and here we can still exit with a clear message and an
    // exit code.
    let settings = match settings::load() {
        Ok(settings) => settings,
        Err(message) => {
            eprintln!("{message}");
            return glib::ExitCode::FAILURE;
        }
    };

    // The application. It takes the files it is handed — `grustyfm <path>`, a folder
    // opened with it from another program — and a second process hands them to the first.
    let app = Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    // Once for the process, before its first window: the histories and the journal are the
    // application's, not a window's. Read again for each window, a second one put the file
    // over what this process held — this session's operations, which Ctrl+Z walks back,
    // and whatever had not been written yet — and numbered operations afresh.
    let at_startup = settings.clone();
    app.connect_startup(move |app| {
        places::load(&at_startup);
        journal::load(&at_startup);
        search_history::load(&at_startup);
        utils::follow_size_units(&at_startup);
        // Started by the bus for a call to the file manager (`--gapplication-service`):
        // no window until the call asks for one, and a moment for the call to arrive.
        if app.flags().contains(gio::ApplicationFlags::IS_SERVICE) {
            app.set_inactivity_timeout(10_000);
            drop(app.hold());
        }
        if let Some(connection) = app.dbus_connection() {
            let settings = at_startup.clone();
            let app = app.downgrade();
            file_manager::serve(&connection, move |request, startup_id| {
                let Some(app) = app.upgrade() else {
                    return;
                };
                let window =
                    main_window(&app).unwrap_or_else(|| app::AppWindow::new(&app, &settings));
                window.serve_file_manager(request);
                if !startup_id.is_empty() {
                    window.set_startup_id(startup_id);
                }
                window.present();
            });
        }
    });
    let at_open = settings.clone();
    app.connect_open(move |app, files, _hint| {
        let window = main_window(app).unwrap_or_else(|| app::AppWindow::new(app, &at_open));
        window.open_handed_over(files);
        window.present();
    });
    app.connect_activate(move |app| build_ui(app, &settings));
    // The history waits a moment before it is written; at exit there is no moment left.
    app.connect_shutdown(|_| {
        places::flush();
        journal::flush();
        search_history::flush();
        // What the window wrote as it closed — its size — is on its way to dconf, and the
        // process may end before it gets there.
        gio::Settings::sync();
    });
    app.run()
}

fn build_ui(app: &Application, settings: &gio::Settings) {
    let window = app::AppWindow::new(app, settings);
    window.present();
}

/// The main window last used, if there is one: what is handed over goes to it.
fn main_window(app: &Application) -> Option<app::AppWindow> {
    app.windows().into_iter().find_map(|window| window.downcast::<app::AppWindow>().ok())
}
