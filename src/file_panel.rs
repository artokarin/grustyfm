use gtk::prelude::*;
use gtk::{
    Box, Button, Entry, Label, Orientation, ScrolledWindow,
    ColumnView, ColumnViewColumn, ListItem, SignalListItemFactory,
    SingleSelection, StringList, Image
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
    on_activate_callback: Rc<RefCell<Option<std::boxed::Box<dyn Fn()>>>>,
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
        
        // Добавляем заголовок только если имя не пустое
        if !name.is_empty() {
            let title_label = Label::new(Some(name));
            title_label.set_halign(gtk::Align::Start);
            title_label.add_css_class("heading");
            header_box.append(&title_label);
        }
        
        let hidden_button = Button::with_label("👁");
        hidden_button.set_tooltip_text(Some("Показать/скрыть скрытые файлы (Ctrl+H)"));
        
        header_box.append(&hidden_button);

        // Контейнер для кнопки "вверх" и поля ввода пути
        let path_box = Box::new(Orientation::Horizontal, 5);
        
        let up_button = Button::with_label("↑");
        up_button.set_tooltip_text(Some("Перейти в родительскую директорию"));
        
        let path_entry = Entry::new();
        let safe_initial_path = utils::format_path_for_display(&initial_path);
        path_entry.set_text(&safe_initial_path);
        path_entry.set_hexpand(true);
        
        path_box.append(&up_button);
        path_box.append(&path_entry);

        // Создание модели данных
        let string_list = StringList::new(&[] as &[&str]);
        
        // Создание ColumnView
        let selection_model = SingleSelection::new(Some(string_list.clone()));
        let column_view = ColumnView::new(Some(selection_model.clone()));
        column_view.set_hexpand(true);
        column_view.set_vexpand(true);

        // Инициализация переменных состояния
        let current_path = Rc::new(RefCell::new(initial_path.clone()));
        let file_entries = Rc::new(RefCell::new(Vec::<FileEntry>::new()));
        let show_hidden = Rc::new(RefCell::new(false));

        // Создание колонки для имен файлов с иконками
        let name_factory = SignalListItemFactory::new();
        name_factory.connect_setup(|_, list_item| {
            let box_widget = Box::new(Orientation::Horizontal, 5);
            let icon = Image::new();
            icon.set_pixel_size(16);
            let label = Label::new(None);
            label.set_halign(gtk::Align::Start);
            
            box_widget.append(&icon);
            box_widget.append(&label);
            
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                list_item.set_child(Some(&box_widget));
            }
        });

        let file_entries_for_factory = file_entries.clone();
        name_factory.connect_bind(move |_, list_item| {
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                if let Some(string_obj) = list_item.item().and_then(|item| item.downcast::<gtk::StringObject>().ok()) {
                    let text = string_obj.string();
                    
                    if let Some(box_widget) = list_item.child().and_then(|w| w.downcast::<Box>().ok()) {
                        let icon = box_widget.first_child().and_then(|w| w.downcast::<Image>().ok()).unwrap();
                        let label = box_widget.last_child().and_then(|w| w.downcast::<Label>().ok()).unwrap();
                        
                        if text == ".." {
                            icon.set_icon_name(Some("go-up-symbolic"));
                            label.set_text("..");
                        } else {
                            // Получаем оригинальное имя файла без эмодзи
                            let clean_name = text.as_str();
                            
                            // Ищем файл в списке файловых записей
                            let file_entries_ref = file_entries_for_factory.borrow();
                            if let Some(file_entry) = file_entries_ref.iter().find(|entry| {
                                format!("{}", entry.name) == clean_name
                            }) {
                                let icon_name = utils::get_file_icon(&file_entry.path, file_entry.is_dir);
                                icon.set_icon_name(Some(icon_name));
                                let safe_name = utils::sanitize_string_for_gtk(&file_entry.name);
                                label.set_text(&safe_name);
                            } else {
                                // Резервный вариант - используем имя как есть
                                let is_dir = text.starts_with("📁");
                                let clean_text = if text.starts_with("📁 ") || text.starts_with("📄 ") {
                                    &text[5..]
                                } else {
                                    &text
                                };
                                
                                let dummy_path = PathBuf::from(clean_text);
                                let icon_name = utils::get_file_icon(&dummy_path, is_dir);
                                icon.set_icon_name(Some(icon_name));
                                let safe_text = utils::sanitize_string_for_gtk(clean_text);
                                label.set_text(&safe_text);
                            }
                        }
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
        container.append(&path_box);
        container.append(&scrolled);
        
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
            on_activate_callback: Rc::new(RefCell::new(None)),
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
                let safe_path = utils::format_path_for_display(&path);
                path_entry_clone.set_text(&safe_path);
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
                let safe_path = utils::format_path_for_display(&current_path_clone.borrow());
                entry.set_text(&safe_path);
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
                            let safe_path = utils::format_path_for_display(&parent_path);
                            path_entry_clone.set_text(&safe_path);
                            refresh_directory(&string_list_clone, &file_entries_clone, &parent_path, *show_hidden_clone.borrow());
                        }
                    } else {
                        // Используем имя файла как есть, без очистки эмодзи
                        let selected_path = current_path_ref.join(&text);
                        
                        if selected_path.is_dir() {
                            // Переход в директорию
                            drop(current_path_ref);
                            *current_path_clone.borrow_mut() = selected_path.clone();
                            let safe_path = utils::format_path_for_display(&selected_path);
                            path_entry_clone.set_text(&safe_path);
                            refresh_directory(&string_list_clone, &file_entries_clone, &selected_path, *show_hidden_clone.borrow());
                        } else if selected_path.is_file() {
                            // Открываем файл в системном приложении
                            Self::edit_file_static(&selected_path);
                        }
                    }
                }
            }
        });

        // Обработчик выбора элементов для переключения активной панели
        let on_activate_callback_clone = panel.on_activate_callback.clone();
        panel.selection_model.connect_selection_changed(move |_, _, _| {
            if let Some(callback) = on_activate_callback_clone.borrow().as_ref() {
                callback();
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
                
                // Используем имя как есть
                let selected_path = self.current_path.borrow().join(&text);
                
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

    pub fn set_on_activate_callback<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        *self.on_activate_callback.borrow_mut() = Some(std::boxed::Box::new(callback));
    }

    pub fn grab_focus(&self) {
        // Передаем фокус на ColumnView для обработки клавиатурного ввода
        self.column_view.grab_focus();
    }

    fn edit_file_static(file_path: &Path) {
        // Сначала пробуем открыть в системном приложении по умолчанию
        if let Ok(mut child) = std::process::Command::new("xdg-open")
            .arg(file_path)
            .spawn() 
        {
            println!("Открываем файл {:?} в системном приложении", file_path);
            // Запускаем в фоновом режиме
            let _ = std::thread::spawn(move || {
                let _ = child.wait();
            });
            return;
        }

        // Если xdg-open не работает, пробуем текстовые редакторы
        let editors = ["code", "gedit", "nano", "vim", "emacs"];
        
        for editor in &editors {
            if let Ok(mut child) = std::process::Command::new(editor)
                .arg(file_path)
                .spawn() 
            {
                println!("Открываем файл {:?} в {}", file_path, editor);
                // Запускаем в фоновом режиме
                let _ = std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return;
            }
        }
        
        // Если ни один способ не сработал, выводим сообщение
        println!("Не удалось открыть файл {:?}", file_path);
        println!("Попробуйте установить xdg-open или один из редакторов: {}", editors.join(", "));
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