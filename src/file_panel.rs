use gtk::prelude::*;
use gtk::{
    Box, Button, Entry, Label, Orientation, ScrolledWindow,
    ColumnView, ColumnViewColumn, ListItem, SignalListItemFactory,
    SingleSelection, StringList
};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::cell::RefCell;
use crate::file_entry::FileEntry;
use crate::utils;

pub struct FilePanel {
    container: Box,
    current_path: Rc<RefCell<PathBuf>>,
    path_entry: Entry,
    column_view: ColumnView,
    string_list: StringList,
    selection_model: SingleSelection,
    name: String,
    file_entries: Rc<RefCell<Vec<FileEntry>>>,
    show_hidden: Rc<RefCell<bool>>,
    hidden_button: Button,
}

impl FilePanel {
    pub fn new(name: &str, initial_path: PathBuf) -> Self {
        let container = Box::new(Orientation::Vertical, 5);
        container.set_margin_top(5);
        container.set_margin_bottom(5);
        container.set_margin_start(5);
        container.set_margin_end(5);

        // Заголовок панели
        let header_box = Box::new(Orientation::Horizontal, 5);
        let title_label = Label::new(Some(name));
        title_label.set_halign(gtk::Align::Start);
        title_label.add_css_class("heading");
        
        let up_button = Button::with_label("↑");
        up_button.set_tooltip_text(Some("Перейти в родительскую директорию"));
        
        let hidden_button = Button::with_label("👁");
        hidden_button.set_tooltip_text(Some("Показать/скрыть скрытые файлы (Ctrl+H)"));
        
        header_box.append(&title_label);
        header_box.append(&up_button);
        header_box.append(&hidden_button);

        // Поле ввода пути
        let path_entry = Entry::new();
        path_entry.set_text(&initial_path.to_string_lossy());
        path_entry.set_hexpand(true);

        // Создание модели данных
        let string_list = StringList::new(&[] as &[&str]);
        
        // Создание ColumnView
        let selection_model = SingleSelection::new(Some(string_list.clone()));
        let column_view = ColumnView::new(Some(selection_model.clone()));
        column_view.set_hexpand(true);
        column_view.set_vexpand(true);

        // Создание колонки для имен файлов
        let name_factory = SignalListItemFactory::new();
        name_factory.connect_setup(|_, list_item| {
            let label = Label::new(None);
            label.set_halign(gtk::Align::Start);
            
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                list_item.set_child(Some(&label));
            }
        });

        name_factory.connect_bind(|_, list_item| {
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                if let Some(string_obj) = list_item.item().and_then(|item| item.downcast::<gtk::StringObject>().ok()) {
                    let text = string_obj.string();
                    
                    if let Some(label) = list_item.child().and_then(|w| w.downcast::<Label>().ok()) {
                        label.set_text(&text);
                    }
                }
            }
        });

        let name_column = ColumnViewColumn::new(Some("Имя"), Some(name_factory));
        name_column.set_expand(true);
        column_view.append_column(&name_column);

        let scrolled = ScrolledWindow::new();
        scrolled.set_child(Some(&column_view));
        scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        scrolled.set_vexpand(true);

        container.append(&header_box);
        container.append(&path_entry);
        container.append(&scrolled);

        let current_path = Rc::new(RefCell::new(initial_path.clone()));
        let file_entries = Rc::new(RefCell::new(Vec::new()));
        let show_hidden = Rc::new(RefCell::new(false));
        
        let panel = Self {
            container,
            current_path: current_path.clone(),
            path_entry,
            column_view,
            string_list,
            selection_model: selection_model.clone(),
            name: name.to_string(),
            file_entries: file_entries.clone(),
            show_hidden: show_hidden.clone(),
            hidden_button: hidden_button.clone(),
        };

        // Обработчики событий
        let current_path_clone = current_path.clone();
        let string_list_clone = panel.string_list.clone();
        let path_entry_clone = panel.path_entry.clone();
        let file_entries_clone = file_entries.clone();
        let show_hidden_clone = show_hidden.clone();
        
        up_button.connect_clicked(move |_| {
            let mut path = current_path_clone.borrow_mut();
            if let Some(parent) = path.parent() {
                *path = parent.to_path_buf();
                path_entry_clone.set_text(&path.to_string_lossy());
                refresh_directory(&string_list_clone, &file_entries_clone, &path, *show_hidden_clone.borrow());
            }
        });

        let current_path_clone = current_path.clone();
        let string_list_clone = panel.string_list.clone();
        let file_entries_clone = file_entries.clone();
        let show_hidden_clone = show_hidden.clone();
        
        panel.path_entry.connect_activate(move |entry| {
            let new_path = PathBuf::from(entry.text());
            if new_path.exists() && new_path.is_dir() {
                *current_path_clone.borrow_mut() = new_path.clone();
                refresh_directory(&string_list_clone, &file_entries_clone, &new_path, *show_hidden_clone.borrow());
            } else {
                // Вернуть старый путь если новый недействителен
                entry.set_text(&current_path_clone.borrow().to_string_lossy());
            }
        });

        // Обработчик кнопки скрытых файлов
        let current_path_clone = current_path.clone();
        let string_list_clone = panel.string_list.clone();
        let file_entries_clone = file_entries.clone();
        let show_hidden_clone = show_hidden.clone();
        let hidden_button_clone = hidden_button.clone();
        
        hidden_button.connect_clicked(move |_| {
            let mut show_hidden_ref = show_hidden_clone.borrow_mut();
            *show_hidden_ref = !*show_hidden_ref;
            
            // Обновляем внешний вид кнопки
            if *show_hidden_ref {
                hidden_button_clone.set_label("👁️‍🗨️");
                hidden_button_clone.add_css_class("suggested-action");
            } else {
                hidden_button_clone.set_label("👁");
                hidden_button_clone.remove_css_class("suggested-action");
            }
            
            let current_path_ref = current_path_clone.borrow();
            refresh_directory(&string_list_clone, &file_entries_clone, &current_path_ref, *show_hidden_ref);
        });

        // Обработка активации элемента (двойной клик или Enter)
        let current_path_clone = current_path.clone();
        let string_list_clone = panel.string_list.clone();
        let path_entry_clone = panel.path_entry.clone();
        let file_entries_clone = file_entries.clone();
        let show_hidden_clone = show_hidden.clone();
        
        panel.column_view.connect_activate(move |_, position| {
            // Получаем элемент по позиции
            if let Some(item) = string_list_clone.item(position) {
                if let Ok(string_obj) = item.downcast::<gtk::StringObject>() {
                    let text = string_obj.string().to_string();
                    let current_path_ref = current_path_clone.borrow();
                    
                    if text == ".." {
                        // Переход в родительскую директорию
                        if let Some(parent) = current_path_ref.parent() {
                            let parent_path = parent.to_path_buf();
                            drop(current_path_ref);
                            *current_path_clone.borrow_mut() = parent_path.clone();
                            path_entry_clone.set_text(&parent_path.to_string_lossy());
                            refresh_directory(&string_list_clone, &file_entries_clone, &parent_path, *show_hidden_clone.borrow());
                        }
                    } else {
                        // Убираем эмодзи из названия
                        let clean_name = if text.starts_with("📁 ") {
                            text[5..].to_string()
                        } else if text.starts_with("📄 ") {
                            text[5..].to_string()
                        } else {
                            text
                        };
                        
                        let selected_path = current_path_ref.join(&clean_name);
                        
                        if selected_path.is_dir() {
                            // Переход в директорию
                            drop(current_path_ref);
                            *current_path_clone.borrow_mut() = selected_path.clone();
                            path_entry_clone.set_text(&selected_path.to_string_lossy());
                            refresh_directory(&string_list_clone, &file_entries_clone, &selected_path, *show_hidden_clone.borrow());
                        } else if selected_path.is_file() {
                            // Можно добавить логику открытия файлов
                            println!("Открытие файла: {:?}", selected_path);
                        }
                    }
                }
            }
        });

        // Первоначальная загрузка директории
        refresh_directory(&panel.string_list, &file_entries, &initial_path, false);

        panel
    }

    pub fn widget(&self) -> &Box {
        &self.container
    }

    pub fn current_path(&self) -> PathBuf {
        self.current_path.borrow().clone()
    }

    pub fn refresh(&self) {
        let path = self.current_path();
        refresh_directory(&self.string_list, &self.file_entries, &path, *self.show_hidden.borrow());
    }

    pub fn toggle_hidden_files(&self) {
        let mut show_hidden_ref = self.show_hidden.borrow_mut();
        *show_hidden_ref = !*show_hidden_ref;
        
        // Обновляем внешний вид кнопки
        if *show_hidden_ref {
            self.hidden_button.set_label("👁️‍🗨️");
            self.hidden_button.add_css_class("suggested-action");
        } else {
            self.hidden_button.set_label("👁");
            self.hidden_button.remove_css_class("suggested-action");
        }
        
        let current_path_ref = self.current_path.borrow();
        refresh_directory(&self.string_list, &self.file_entries, &current_path_ref, *show_hidden_ref);
    }

    pub fn get_selected_file(&self) -> Option<PathBuf> {
        if let Some(selected_item) = self.selection_model.selected_item() {
            if let Ok(string_obj) = selected_item.downcast::<gtk::StringObject>() {
                let text = string_obj.string().to_string();
                
                if text == ".." {
                    return None; // Не возвращаем родительскую директорию
                }
                
                // Убираем эмодзи из названия
                let clean_name = if text.starts_with("📁 ") {
                    text[5..].to_string()
                } else if text.starts_with("📄 ") {
                    text[5..].to_string()
                } else {
                    text
                };
                
                let selected_path = self.current_path.borrow().join(&clean_name);
                
                if selected_path.exists() {
                    return Some(selected_path);
                }
            }
        }
        None
    }

    pub fn get_selected_files(&self) -> Vec<PathBuf> {
        if let Some(file) = self.get_selected_file() {
            vec![file]
        } else {
            Vec::new()
        }
    }
}

fn refresh_directory(string_list: &StringList, file_entries_ref: &Rc<RefCell<Vec<FileEntry>>>, path: &Path, show_hidden: bool) {
    // Очистить список
    string_list.splice(0, string_list.n_items(), &[] as &[&str]);
    file_entries_ref.borrow_mut().clear();

    if let Ok(entries) = std::fs::read_dir(path) {
        let mut file_entries = Vec::new();

        for entry in entries {
            if let Ok(entry) = entry {
                if let Ok(file_entry) = FileEntry::new(entry.path()) {
                    // Фильтруем скрытые файлы, если не включено их отображение
                    if !show_hidden && utils::is_hidden_file(&file_entry.path) {
                        continue;
                    }
                    file_entries.push(file_entry);
                }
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

        // Добавить все файлы и директории
        for file_entry in &file_entries {
            let display_name = if file_entry.is_dir {
                format!("📁 {}", file_entry.name)
            } else {
                format!("📄 {}", file_entry.name)
            };
            items.push(display_name);
        }

        // Сохранить записи файлов
        *file_entries_ref.borrow_mut() = file_entries;

        // Добавить элементы в список
        let string_refs: Vec<&str> = items.iter().map(|s| s.as_str()).collect();
        string_list.splice(0, 0, &string_refs);
    }
}