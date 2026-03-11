use gtk::prelude::*;
use std::rc::Rc;
use std::path::Path;
use crate::file_panel::FilePanel;
use chrono::{DateTime, Local};

use super::AppWindow;

impl AppWindow {
    // Обновляет состояние кнопок просмотра и редактирования в зависимости от выделенного элемента
    pub(crate) fn update_button_states(view_button: &gtk::Button, edit_button: &gtk::Button, panel: &Rc<FilePanel>) {
        if let Some(selected_file) = panel.get_selected_file() {
            let is_file = selected_file.is_file();
            view_button.set_sensitive(is_file);
            edit_button.set_sensitive(is_file);
        } else {
            // Если ничего не выбрано, делаем кнопки неактивными
            view_button.set_sensitive(false);
            edit_button.set_sensitive(false);
        }
    }

    // Находит кнопку по тексту в HeaderBar
    pub(crate) fn find_button_by_label(header_bar: &gtk::HeaderBar, label_text: &str) -> Option<gtk::Button> {
        Self::find_button_in_widget(header_bar.upcast_ref::<gtk::Widget>(), label_text)
    }

    // Рекурсивно ищет кнопку с заданным текстом в виджете и его детях
    fn find_button_in_widget(widget: &gtk::Widget, label_text: &str) -> Option<gtk::Button> {
        // Проверяем, является ли виджет кнопкой с нужным текстом
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            if let Some(button_text) = button.label() {
                if button_text == label_text {
                    return Some(button.clone());
                }
            }
        }

        // Рекурсивно проверяем дочерние виджеты
        let mut child = widget.first_child();
        while let Some(current_child) = child {
            if let Some(found_button) = Self::find_button_in_widget(&current_child, label_text) {
                return Some(found_button);
            }
            child = current_child.next_sibling();
        }

        None
    }

    // Получение информации о файле (размер, дата изменения)
    pub(crate) fn get_file_info(file_path: &Path) -> String {
        if let Ok(metadata) = file_path.metadata() {
            let size = if metadata.is_dir() {
                "Папка".to_string()
            } else {
                let size_bytes = metadata.len();
                Self::format_file_size(size_bytes)
            };

            if let Ok(modified) = metadata.modified() {
                let datetime: DateTime<Local> = modified.into();
                format!("{}, {}", size, datetime.format("%d.%m.%Y %H:%M"))
            } else {
                size
            }
        } else {
            "Недоступно".to_string()
        }
    }

    // Форматирование размера файла
    pub(crate) fn format_file_size(size: u64) -> String {
        const UNITS: &[&str] = &["Б", "КБ", "МБ", "ГБ", "ТБ"];
        let mut size = size as f64;
        let mut unit_index = 0;

        while size >= 1024.0 && unit_index < UNITS.len() - 1 {
            size /= 1024.0;
            unit_index += 1;
        }

        if unit_index == 0 {
            format!("{} {}", size as u64, UNITS[unit_index])
        } else {
            format!("{:.1} {}", size, UNITS[unit_index])
        }
    }
}
