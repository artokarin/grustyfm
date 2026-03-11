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

const APP_ID: &str = "com.github.grustyfm";

fn main() -> glib::ExitCode {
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