//! Закладки панели: системные каталоги плюс пользовательские из файла GTK.

use gtk::prelude::*;
use gtk::{Box, Image, Label, ListBox, ListBoxRow, Orientation};
use std::path::PathBuf;
use tracing::debug;

use super::FilePanel;

impl FilePanel {
    pub(super) fn load_bookmarks_into_list(bookmarks_list: &ListBox) -> Vec<PathBuf> {
        let mut bookmark_paths = Vec::new();
        let mut existing_paths = std::collections::HashSet::new();
        
        // Сначала добавляем системные закладки
        let standard_places = vec![
            (dirs::document_dir(), "Документы", "folder-documents-symbolic"),
            (dirs::download_dir(), "Загрузки", "folder-download-symbolic"),
            (dirs::audio_dir(), "Музыка", "folder-music-symbolic"),
            (dirs::picture_dir(), "Изображения", "folder-pictures-symbolic"),
            (dirs::video_dir(), "Видео", "folder-videos-symbolic"),
        ];
        
        // Добавляем системные места в начало
        for (dir_opt, name, icon_name) in standard_places {
            if let Some(dir) = dir_opt {
                if dir.exists() {
                    existing_paths.insert(dir.clone());
                    
                    let row = ListBoxRow::new();
                    let row_box = Box::new(Orientation::Horizontal, 6);
                    row_box.set_margin_start(12);
                    row_box.set_margin_end(12);
                    row_box.set_margin_top(6);
                    row_box.set_margin_bottom(6);
                    
                    let icon = Image::from_icon_name(icon_name);
                    icon.set_pixel_size(16);
                    
                    let label = Label::new(Some(name));
                    label.set_halign(gtk::Align::Start);
                    label.set_hexpand(true);
                    
                    row_box.append(&icon);
                    row_box.append(&label);
                    row.set_child(Some(&row_box));
                    
                    bookmarks_list.append(&row);
                    bookmark_paths.push(dir.clone());
                }
            }
        }
        
        // Путь к файлу закладок GTK
        let config_dir = dirs::config_dir().unwrap_or_else(|| PathBuf::from("~/.config"));
        let bookmarks_file = config_dir.join("gtk-3.0/bookmarks");
        
        // Читаем файл закладок и добавляем пользовательские закладки
        if let Ok(content) = std::fs::read_to_string(&bookmarks_file).map_err(|e| {
            debug!(path = %bookmarks_file.display(), error = %e, "Failed to read bookmarks file");
            e
        }) {
            for line in content.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                
                // Парсим строку закладки
                let parts: Vec<&str> = line.splitn(2, ' ').collect();
                let uri = parts[0];
                let custom_name = parts.get(1).copied();
                
                // Преобразуем URI в путь
                if let Some(path) = gio::File::for_uri(uri).path() {
                    // Проверяем на дублирование путей
                    if existing_paths.contains(&path) {
                        continue;
                    }
                    existing_paths.insert(path.clone());
                    
                    // Создаем строку для списка закладок
                    let row = ListBoxRow::new();
                    let row_box = Box::new(Orientation::Horizontal, 6);
                    row_box.set_margin_start(12);
                    row_box.set_margin_end(12);
                    row_box.set_margin_top(6);
                    row_box.set_margin_bottom(6);
                    
                    // Иконка
                    let icon = Image::from_icon_name("folder-symbolic");
                    icon.set_pixel_size(16);
                    
                    // Имя закладки
                    let name = if let Some(custom) = custom_name {
                        custom.to_string()
                    } else {
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("Неизвестная папка")
                            .to_string()
                    };
                    
                    let label = Label::new(Some(&name));
                    label.set_halign(gtk::Align::Start);
                    label.set_hexpand(true);
                    
                    row_box.append(&icon);
                    row_box.append(&label);
                    row.set_child(Some(&row_box));
                    
                    bookmarks_list.append(&row);
                    bookmark_paths.push(path.clone());
                }
            }
        }
        
        bookmark_paths
    }
}
