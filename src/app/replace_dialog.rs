use gtk::prelude::*;
use gtk::{ApplicationWindow, Box, Orientation, Window};
use std::rc::Rc;
use std::path::Path;

use super::AppWindow;

#[derive(Debug, Clone, Copy)]
pub(crate) enum ReplaceDecision {
    Replace,
    Skip,
    Cancel,
    ReplaceAll,
}

impl AppWindow {
    // Показ диалога замены файла
    pub(crate) fn show_replace_dialog<F>(
        parent_window: &ApplicationWindow,
        source_path: &Path,
        target_path: &Path,
        operation_name: &str,
        show_replace_all: bool,
        callback: F,
    ) where
        F: Fn(ReplaceDecision) + 'static,
    {
        let _source_name = source_path.file_name().unwrap_or_default().to_string_lossy();
        let target_name = target_path.file_name().unwrap_or_default().to_string_lossy();

        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(&format!("Конфликт при {}", operation_name))
            .default_width(600)
            .default_height(350)
            .resizable(false)
            .build();

        // Основной контейнер
        let main_box = Box::new(Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Заголовок с иконкой предупреждения
        let header_box = Box::new(Orientation::Horizontal, 12);

        let warning_icon = gtk::Image::new();
        warning_icon.set_icon_name(Some("dialog-warning-symbolic"));
        warning_icon.set_pixel_size(32);

        // Определяем тип объекта (файл или папка)
        let is_directory = source_path.is_dir();
        let _object_type = if is_directory { "папка" } else { "файл" };
        let object_type_capitalized = if is_directory { "Папка" } else { "Файл" };

        let title_label = gtk::Label::new(Some(&format!("{} уже существует", object_type_capitalized)));
        title_label.add_css_class("heading");
        title_label.set_halign(gtk::Align::Start);

        header_box.append(&warning_icon);
        header_box.append(&title_label);
        main_box.append(&header_box);

        // Описание конфликта
        let description = format!(
            "{} с именем \"{}\" уже существует в целевой папке.\n\nЧто вы хотите сделать?",
            object_type_capitalized, target_name
        );
        let desc_label = gtk::Label::new(Some(&description));
        desc_label.set_halign(gtk::Align::Start);
        desc_label.set_wrap(true);
        main_box.append(&desc_label);

        // Информация о файлах/папках
        let info_frame_title = if is_directory { "Информация о папках" } else { "Информация о файлах" };
        let files_frame = gtk::Frame::new(Some(info_frame_title));
        let files_box = Box::new(Orientation::Vertical, 12);
        files_box.set_margin_top(12);
        files_box.set_margin_bottom(12);
        files_box.set_margin_start(16);
        files_box.set_margin_end(16);

        // Исходный объект
        let source_box = Box::new(Orientation::Vertical, 4);
        let source_title_text = if is_directory { "Исходная папка:" } else { "Исходный файл:" };
        let source_title = gtk::Label::new(Some(source_title_text));
        source_title.add_css_class("heading");
        source_title.set_halign(gtk::Align::Start);

        let source_path_label = gtk::Label::new(Some(&source_path.display().to_string()));
        source_path_label.add_css_class("monospace");
        source_path_label.set_halign(gtk::Align::Start);
        source_path_label.set_wrap(true);
        source_path_label.set_selectable(true);

        // Дополнительная информация о исходном объекте
        let source_info = Self::get_file_info(source_path);
        let source_info_label = gtk::Label::new(Some(&source_info));
        source_info_label.add_css_class("caption");
        source_info_label.set_halign(gtk::Align::Start);

        source_box.append(&source_title);
        source_box.append(&source_path_label);
        source_box.append(&source_info_label);
        files_box.append(&source_box);

        // Существующий объект
        let target_box = Box::new(Orientation::Vertical, 4);
        let target_title_text = if is_directory { "Существующая папка:" } else { "Существующий файл:" };
        let target_title = gtk::Label::new(Some(target_title_text));
        target_title.add_css_class("heading");
        target_title.set_halign(gtk::Align::Start);

        let target_path_label = gtk::Label::new(Some(&target_path.display().to_string()));
        target_path_label.add_css_class("monospace");
        target_path_label.set_halign(gtk::Align::Start);
        target_path_label.set_wrap(true);
        target_path_label.set_selectable(true);

        // Дополнительная информация о существующем объекте
        let target_info = Self::get_file_info(target_path);
        let target_info_label = gtk::Label::new(Some(&target_info));
        target_info_label.add_css_class("caption");
        target_info_label.set_halign(gtk::Align::Start);

        target_box.append(&target_title);
        target_box.append(&target_path_label);
        target_box.append(&target_info_label);
        files_box.append(&target_box);

        files_frame.set_child(Some(&files_box));
        main_box.append(&files_frame);

        // Кнопки
        let button_box = Box::new(Orientation::Horizontal, 6);
        button_box.set_halign(gtk::Align::End);

        let cancel_button = gtk::Button::with_label("Отмена");
        let skip_button = gtk::Button::with_label("Пропустить");
        let replace_button = gtk::Button::with_label("Заменить");
        replace_button.add_css_class("destructive-action");

        button_box.append(&cancel_button);
        button_box.append(&skip_button);
        button_box.append(&replace_button);

        // Добавляем кнопку "Заменить все" только если нужно (ДО установки содержимого диалога)
        let replace_all_button = if show_replace_all {
            let button = gtk::Button::with_label("Заменить все");
            button.add_css_class("destructive-action");
            button_box.append(&button);
            Some(button)
        } else {
            None
        };

        main_box.append(&button_box);
        dialog_window.set_child(Some(&main_box));

        // Обработчики кнопок
        let dialog_clone = dialog_window.clone();
        let callback_clone = Rc::new(callback);

        // Подключаем обработчик для кнопки "Заменить все", если она есть
        if let Some(replace_all_btn) = replace_all_button {
            let callback_for_replace_all = callback_clone.clone();
            let dialog_for_replace_all = dialog_clone.clone();
            replace_all_btn.connect_clicked(move |_| {
                callback_for_replace_all(ReplaceDecision::ReplaceAll);
                dialog_for_replace_all.close();
            });
        }

        let callback_for_cancel = callback_clone.clone();
        let dialog_for_cancel = dialog_clone.clone();
        cancel_button.connect_clicked(move |_| {
            callback_for_cancel(ReplaceDecision::Cancel);
            dialog_for_cancel.close();
        });

        let callback_for_skip = callback_clone.clone();
        let dialog_for_skip = dialog_clone.clone();
        skip_button.connect_clicked(move |_| {
            callback_for_skip(ReplaceDecision::Skip);
            dialog_for_skip.close();
        });

        let callback_for_replace = callback_clone.clone();
        let dialog_for_replace = dialog_clone.clone();
        replace_button.connect_clicked(move |_| {
            callback_for_replace(ReplaceDecision::Replace);
            dialog_for_replace.close();
        });

        dialog_window.present();
        cancel_button.grab_focus();
    }
}
