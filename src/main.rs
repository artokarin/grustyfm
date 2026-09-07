mod app;
mod errors;
mod file_panel;
mod file_entry;
mod utils;
mod progress_dialog;
mod copy_manager;
mod open_with;
mod settings;
mod thread_pool;

use gtk::prelude::*;
use gtk::{gio, glib, Application};
use libadwaita as adw;
use tracing_subscriber::EnvFilter;

pub(crate) const APP_ID: &str = "com.github.grustyfm";

fn main() -> glib::ExitCode {
    // Инициализация логирования
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("grustyfm=info")),
        )
        .init();

    // Инициализация libadwaita
    if let Err(error) = adw::init() {
        eprintln!("Не удалось инициализировать libadwaita: {error}");
        return glib::ExitCode::FAILURE;
    }

    // Настройки читаются до запуска цикла: без схемы приложение работать не может,
    // и здесь ещё можно выйти с внятным сообщением и кодом возврата.
    let settings = match settings::load() {
        Ok(settings) => settings,
        Err(message) => {
            eprintln!("{message}");
            return glib::ExitCode::FAILURE;
        }
    };

    // Создание приложения
    let app = Application::builder()
        .application_id(APP_ID)
        .build();

    app.connect_activate(move |app| build_ui(app, &settings));
    app.run()
}

fn build_ui(app: &Application, settings: &gio::Settings) {
    let window = app::AppWindow::new(app, settings);
    window.present();
}