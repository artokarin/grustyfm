use gtk::prelude::*;
use gtk::{ApplicationWindow, Window};
use std::rc::Rc;
use std::path::Path;
use tracing::{info, warn, error};
use crate::file_panel::FilePanel;

use super::AppWindow;

impl AppWindow {
    pub(crate) fn create_directory(parent_window: &ApplicationWindow, current_dir: &std::path::Path, active_panel: &Rc<FilePanel>) {
        // Создаем окно для ввода имени директории
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title("Создать новую папку")
            .default_width(400)
            .default_height(150)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Метка
        let label = gtk::Label::new(Some("Введите имя новой папки:"));
        label.set_halign(gtk::Align::Start);
        main_box.append(&label);

        // Поле ввода
        let entry = gtk::Entry::new();
        entry.set_text("Новая папка");
        entry.set_hexpand(true);
        main_box.append(&entry);

        // Контейнер для кнопок
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        button_box.set_halign(gtk::Align::End);

        let cancel_button = gtk::Button::with_label("Отмена");
        let create_button = gtk::Button::with_label("Создать");
        create_button.add_css_class("suggested-action");

        button_box.append(&cancel_button);
        button_box.append(&create_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));

        let current_dir_clone = current_dir.to_path_buf();
        let active_panel_clone = active_panel.clone();
        let dialog_window_clone = dialog_window.clone();

        // Обработчик кнопки "Создать"
        let entry_clone = entry.clone();
        let dialog_window_for_create = dialog_window.clone();
        create_button.connect_clicked(move |_| {
            let folder_name = entry_clone.text().trim().to_string();

            if folder_name.is_empty() {
                Self::show_error_dialog(&dialog_window_for_create, "Ошибка", "Имя папки не может быть пустым");
                return;
            }

            // Проверяем на недопустимые символы в имени
            if folder_name.contains('/') || folder_name.contains('\0') {
                let message = format!("Недопустимые символы в имени папки: {}\n\nИмя папки не может содержать символы / и \\0", folder_name);
                Self::show_error_dialog(&dialog_window_for_create, "Ошибка", &message);
                return;
            }

            let new_dir_path = current_dir_clone.join(&folder_name);

            if crate::utils::path_exists(&new_dir_path) {
                let message = format!("Папка с именем '{}' уже существует в данной директории", folder_name);
                Self::show_error_dialog(&dialog_window_for_create, "Ошибка", &message);
                return;
            }

            // Создаем директорию
            match std::fs::create_dir(&new_dir_path) {
                Ok(()) => {
                    info!(path = %new_dir_path.display(), "Directory created");
                    active_panel_clone.refresh();
                    dialog_window_for_create.close();
                }
                Err(err) => {
                    let message = format!("Не удалось создать папку '{}':\n\nОшибка: {}", folder_name, err);
                    Self::show_error_dialog(&dialog_window_for_create, "Ошибка создания папки", &message);
                }
            }
        });

        // Обработчик кнопки "Отмена"
        cancel_button.connect_clicked(move |_| {
            dialog_window_clone.close();
        });

        // Обработчик Enter в поле ввода
        let create_button_clone = create_button.clone();
        entry.connect_activate(move |_| {
            create_button_clone.emit_clicked();
        });

        // Показываем окно и устанавливаем фокус
        dialog_window.present();
        entry.grab_focus();
        entry.select_region(0, -1);
    }

    pub(crate) fn rename_file(parent_window: &ApplicationWindow, file_path: &Path, active_panel: &Rc<FilePanel>) {
        if !crate::utils::path_exists(file_path) {
            warn!(path = %file_path.display(), "File/directory does not exist");
            return;
        }

        let current_name = file_path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new(""))
            .to_string_lossy()
            .to_string();

        let file_type = if file_path.is_dir() { "папку" } else { "файл" };

        // Создаем диалоговое окно для переименования
        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(format!("Переименовать {}", file_type))
            .default_width(450)
            .default_height(150)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Метка
        let label = gtk::Label::new(Some(&format!("Введите новое имя для {}:", file_type)));
        label.set_halign(gtk::Align::Start);
        main_box.append(&label);

        // Поле ввода с текущим именем
        let entry = gtk::Entry::new();
        entry.set_text(&current_name);
        entry.set_hexpand(true);
        main_box.append(&entry);

        // Контейнер для кнопок
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        button_box.set_halign(gtk::Align::End);

        let cancel_button = gtk::Button::with_label("Отмена");
        let rename_button = gtk::Button::with_label("Переименовать");
        rename_button.add_css_class("suggested-action");

        button_box.append(&cancel_button);
        button_box.append(&rename_button);
        main_box.append(&button_box);

        dialog_window.set_child(Some(&main_box));

        let file_path_clone = file_path.to_path_buf();
        let active_panel_clone = active_panel.clone();
        let dialog_window_clone = dialog_window.clone();

        // Обработчик кнопки "Переименовать"
        let entry_clone = entry.clone();
        let dialog_window_for_rename = dialog_window.clone();
        rename_button.connect_clicked(move |_| {
            let new_name = entry_clone.text().trim().to_string();

            if new_name.is_empty() {
                warn!("New name cannot be empty");
                return;
            }

            if new_name == current_name {
                // Имя не изменилось, просто закрываем диалог
                dialog_window_for_rename.close();
                return;
            }

            // Проверяем на недопустимые символы в имени
            if new_name.contains('/') || new_name.contains('\0') {
                warn!(name = %new_name, "Invalid characters in name");
                return;
            }

            let parent_dir = file_path_clone.parent().unwrap_or_else(|| Path::new("/"));
            let new_path = parent_dir.join(&new_name);

            if crate::utils::path_exists(&new_path) {
                warn!(name = %new_name, "File or directory with this name already exists");
                return;
            }

            // Выполняем переименование
            match std::fs::rename(&file_path_clone, &new_path) {
                Ok(()) => {
                    info!(
                        old = %file_path_clone.display(),
                        new = %new_path.display(),
                        "Renamed"
                    );
                    active_panel_clone.refresh();
                    dialog_window_for_rename.close();
                }
                Err(err) => {
                    error!(
                        old = %file_path_clone.display(),
                        new = %new_name,
                        error = %err,
                        "Rename failed"
                    );
                }
            }
        });

        // Обработчик кнопки "Отмена"
        cancel_button.connect_clicked(move |_| {
            dialog_window_clone.close();
        });

        // Обработчик Enter в поле ввода
        let rename_button_clone = rename_button.clone();
        entry.connect_activate(move |_| {
            rename_button_clone.emit_clicked();
        });

        // Показываем окно и устанавливаем фокус
        dialog_window.present();
        entry.grab_focus();
        entry.select_region(0, -1);
    }
}
