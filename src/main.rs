// SPDX-License-Identifier: GPL-3.0-or-later

mod admin;
mod app;
mod archive;
mod checksum;
mod copy_manager;
mod copy_plan;
mod deletion;
mod destination;
mod errors;
mod file_entry;
mod file_panel;
mod folder_size;
mod gfile;
mod i18n;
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
mod trash;
mod ui;
mod utils;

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

    // The application
    let app = Application::builder().application_id(APP_ID).build();

    // Once for the process, before its first window: the histories and the journal are the
    // application's, not a window's. Read again for each window, a second one put the file
    // over what this process held — this session's operations, which Ctrl+Z walks back,
    // and whatever had not been written yet — and numbered operations afresh.
    let at_startup = settings.clone();
    app.connect_startup(move |_| {
        places::load(&at_startup);
        journal::load(&at_startup);
        search_history::load(&at_startup);
        utils::follow_size_units(&at_startup);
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
