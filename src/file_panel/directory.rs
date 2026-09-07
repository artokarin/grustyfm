//! Чтение каталога в модель списка панели.

use gtk::prelude::*;
use gtk::StringList;
use std::cell::RefCell;
use std::path::Path;
use tracing::warn;

use crate::file_entry::FileEntry;
use crate::utils;

pub(super) fn refresh_directory(string_list: &StringList, file_entries_ref: &RefCell<Vec<FileEntry>>, path: &Path, show_hidden: bool) {
    // Очистить список
    string_list.splice(0, string_list.n_items(), &[] as &[&str]);
    file_entries_ref.borrow_mut().clear();

    if let Ok(entries) = std::fs::read_dir(path).map_err(|e| {
        warn!(path = %path.display(), error = %e, "Failed to read directory contents");
        e
    }) {
        let mut file_entries = Vec::new();

        for entry in entries.flatten() {
            if let Ok(file_entry) = FileEntry::new(entry.path()) {
                // Фильтруем скрытые файлы, если не включено их отображение
                if !show_hidden && utils::is_hidden_file(&file_entry.path) {
                    continue;
                }
                file_entries.push(file_entry);
            }
        }

        // Сортировка: сначала директории, потом файлы, по имени
        file_entries.sort_by(|a, b| {
            match (a.is_dir, b.is_dir) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            }
        });

        let mut items = Vec::new();

        // Добавить ".." если не в корне
        if path.parent().is_some() {
            items.push("..".to_string());
        }

        // Добавить все файлы и директории (только имена, без эмодзи)
        for file_entry in &file_entries {
            let safe_name = utils::sanitize_string_for_gtk(&file_entry.name);
            items.push(safe_name);
        }

        // Сохранить записи файлов
        *file_entries_ref.borrow_mut() = file_entries;

        // Добавить элементы в список
        let string_refs: Vec<&str> = items.iter().map(|s| s.as_str()).collect();
        string_list.splice(0, 0, &string_refs);
    }
}
