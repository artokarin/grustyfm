mod app;
mod errors;
mod file_panel;
mod file_entry;
mod utils;
mod progress_dialog;
mod copy_manager;
mod thread_pool;

use gtk::prelude::*;
use gtk::{glib, Application};
use libadwaita as adw;
use tracing_subscriber::EnvFilter;

const APP_ID: &str = "com.github.grustyfm";

fn main() -> glib::ExitCode {
    // Инициализация логирования
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("grustyfm=info")),
        )
        .init();

    // Путь к скомпилированным GSettings schemas (для cargo run)
    // SAFETY: вызывается в начале main() до запуска потоков
    if std::env::var("GSETTINGS_SCHEMA_DIR").is_err() {
        unsafe { std::env::set_var("GSETTINGS_SCHEMA_DIR", env!("OUT_DIR")) };
    }

    // Инициализация libadwaita
    adw::init().expect("Failed to initialize libadwaita");

    // Создание приложения
    let app = Application::builder()
        .application_id(APP_ID)
        .build();

    app.connect_activate(build_ui);
    app.run()
}

fn build_ui(app: &Application) {
    let window = app::AppWindow::new(app);
    window.present();
}