use gtk::prelude::*;
use gtk::{
    Box, Button, Entry, Label, Orientation, ScrolledWindow,
    ColumnView, ColumnViewColumn, ListItem, SignalListItemFactory,
    MultiSelection, StringList, Image, DropDown, AlertDialog, Spinner,
    Popover, ListBox, ListBoxRow, EventControllerKey, GestureClick
};
use glib;
use gtk::gdk::{ModifierType, Key};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::cell::RefCell;
use crate::file_entry::FileEntry;
use crate::utils;

// Структура для представления тома в dropdown
#[derive(Clone, Debug)]
struct VolumeItem {
    name: String,
    mount: Option<gio::Mount>,
    volume: Option<gio::Volume>,
    uri: Option<String>,
    can_unmount: bool,
    can_eject: bool,
}

impl VolumeItem {
    fn new_from_mount(mount: &gio::Mount) -> Self {
        let name = mount.name().to_string();
        let root = mount.default_location();
        let uri = Some(root.uri().to_string());
        let volume = mount.volume();
        
        let can_eject = mount.can_eject() ||
                       volume.as_ref().map_or(false, |v| v.can_eject());
        let can_unmount = mount.can_unmount() && !can_eject;
        
        Self {
            name,
            mount: Some(mount.clone()),
            volume,
            uri,
            can_unmount,
            can_eject,
        }
    }
    
    fn new_from_volume(volume: &gio::Volume) -> Self {
        let name = volume.name().to_string();
        
        Self {
            name,
            mount: None,
            volume: Some(volume.clone()),
            uri: None,
            can_unmount: false,
            can_eject: volume.can_eject(),
        }
    }
    
    fn new_system(name: String, path: PathBuf) -> Self {
        let uri = Some(gio::File::for_path(&path).uri().to_string());
        
        Self {
            name,
            mount: None,
            volume: None,
            uri,
            can_unmount: false,
            can_eject: false,
        }
    }
}

pub struct FilePanel {
    container: Box,
    current_path: Rc<RefCell<PathBuf>>,
    path_entry: Entry,
    column_view: ColumnView,
    string_list: StringList,
    selection_model: MultiSelection,
    name: String,
    file_entries: Rc<RefCell<Vec<FileEntry>>>,
    show_hidden: Rc<RefCell<bool>>,
    hidden_button: Button,
    volumes_dropdown: DropDown,
    volume_monitor: gio::VolumeMonitor,
    volumes_list: StringList,
    volumes_data: Rc<RefCell<Vec<VolumeItem>>>,
    mounting_volumes: Rc<RefCell<std::collections::HashSet<String>>>, // Для отслеживания монтируемых томов
    updating_dropdown: Rc<RefCell<bool>>, // Флаг для предотвращения бесконечных циклов при обновлении DropDown
    mounting_volume_name: Rc<RefCell<Option<String>>>, // Имя монтируемого тома для точной идентификации
    on_activate_callback: Rc<RefCell<Option<std::boxed::Box<dyn Fn()>>>>,
    on_selection_changed_callback: Rc<RefCell<Option<std::boxed::Box<dyn Fn()>>>>,
    // История навигации
    history: Rc<RefCell<Vec<PathBuf>>>,
    history_index: Rc<RefCell<usize>>,
    back_button: Button,
    forward_button: Button,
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
        
        // Создаем выпадающий список томов
        let volumes_list = StringList::new(&[] as &[&str]);
        
        // Создаем фабрику для кнопки DropDown (выбранный элемент)
        let button_factory = SignalListItemFactory::new();
        button_factory.connect_setup(|_, list_item| {
            let main_box = Box::new(Orientation::Horizontal, 8);
            main_box.set_hexpand(true);
            
            let icon = Image::new();
            icon.set_pixel_size(16);
            
            let label = Label::new(None);
            label.set_halign(gtk::Align::Start);
            label.set_hexpand(true);
            
            let eject_button = Button::new();
            eject_button.set_has_frame(false);
            eject_button.add_css_class("flat");
            eject_button.set_sensitive(false);
            eject_button.set_visible(false);
            
            let spinner = Spinner::new();
            spinner.set_visible(false);
            
            main_box.append(&icon);
            main_box.append(&label);
            main_box.append(&spinner);
            main_box.append(&eject_button);
            
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                list_item.set_child(Some(&main_box));
            }
        });

        // Создаем фабрику для раскрытого списка томов
        let list_factory = SignalListItemFactory::new();
        list_factory.connect_setup(|_, list_item| {
            let main_box = Box::new(Orientation::Horizontal, 8);
            main_box.set_hexpand(true);
            
            let icon = Image::new();
            icon.set_pixel_size(16);
            
            let label = Label::new(None);
            label.set_halign(gtk::Align::Start);
            label.set_hexpand(true);
            
            let eject_button = Button::new();
            eject_button.set_has_frame(false);
            eject_button.add_css_class("flat");
            eject_button.set_sensitive(false);
            eject_button.set_visible(false);
            
            let spinner = Spinner::new();
            spinner.set_visible(false);
            
            main_box.append(&icon);
            main_box.append(&label);
            main_box.append(&spinner);
            main_box.append(&eject_button);
            
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                list_item.set_child(Some(&main_box));
            }
        });
        
        // Инициализируем VolumeMonitor
        let volume_monitor = gio::VolumeMonitor::get();
        let volumes_data = Rc::new(RefCell::new(Vec::new()));
        let mounting_volumes = Rc::new(RefCell::new(std::collections::HashSet::new()));
        let updating_dropdown = Rc::new(RefCell::new(false));
        let mounting_volume_name = Rc::new(RefCell::new(None));
        
        // Добавляем bind коллбэк для кнопки DropDown (только иконка, текст и спиннер)
        let volumes_data_for_button = volumes_data.clone();
        let mounting_volumes_for_button = mounting_volumes.clone();
        
        button_factory.connect_bind(move |_, list_item| {
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                let position = list_item.position();
                
                if let Some(main_box) = list_item.child().and_then(|w| w.downcast::<Box>().ok()) {
                    // Получаем дочерние элементы: icon, label, spinner
                    let child1 = main_box.first_child();
                    let icon = child1.as_ref().and_then(|w| w.downcast_ref::<Image>()).unwrap();
                    
                    let child2 = child1.clone().and_then(|w| w.next_sibling());
                    let label = child2.as_ref().and_then(|w| w.downcast_ref::<Label>()).unwrap();
                    
                    let child3 = child2.clone().and_then(|w| w.next_sibling());
                    let spinner = child3.as_ref().and_then(|w| w.downcast_ref::<Spinner>()).unwrap();
                    
                    let volumes_data_ref = volumes_data_for_button.borrow();
                    if let Some(volume_item) = volumes_data_ref.get(position as usize) {
                        // Устанавливаем иконку в зависимости от типа тома
                        let icon_name = Self::get_volume_icon(&volume_item);
                        icon.set_icon_name(Some(icon_name));
                        
                        // Устанавливаем текст
                        label.set_text(&volume_item.name);
                        
                        // Проверяем, монтируется ли том сейчас
                        let is_mounting = mounting_volumes_for_button.borrow().contains(&volume_item.name);
                        
                        if is_mounting {
                            // Показываем спиннер во время монтирования
                            spinner.set_visible(true);
                            spinner.start();
                        } else {
                            // Скрываем спиннер
                            spinner.set_visible(false);
                            spinner.stop();
                        }
                    }
                }
            }
        });

        // Добавляем bind коллбэк для раскрытого списка (с кнопкой извлечения)
        let volumes_data_for_list = volumes_data.clone();
        let mounting_volumes_for_list = mounting_volumes.clone();
        
        list_factory.connect_bind(move |_, list_item| {
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                let position = list_item.position();
                
                if let Some(main_box) = list_item.child().and_then(|w| w.downcast::<Box>().ok()) {
                    // Получаем дочерние элементы в правильном порядке: icon, label, spinner, eject_button
                    let child1 = main_box.first_child();
                    let icon = child1.as_ref().and_then(|w| w.downcast_ref::<Image>()).unwrap();
                    
                    let child2 = child1.clone().and_then(|w| w.next_sibling());
                    let label = child2.as_ref().and_then(|w| w.downcast_ref::<Label>()).unwrap();
                    
                    let child3 = child2.clone().and_then(|w| w.next_sibling());
                    let spinner = child3.as_ref().and_then(|w| w.downcast_ref::<Spinner>()).unwrap();
                    
                    let child4 = child3.clone().and_then(|w| w.next_sibling());
                    let eject_button = child4.as_ref().and_then(|w| w.downcast_ref::<Button>()).unwrap();
                    
                    let volumes_data_ref = volumes_data_for_list.borrow();
                    if let Some(volume_item) = volumes_data_ref.get(position as usize) {
                        // Устанавливаем иконку в зависимости от типа тома
                        let icon_name = Self::get_volume_icon(&volume_item);
                        icon.set_icon_name(Some(icon_name));
                        
                        // Устанавливаем текст
                        label.set_text(&volume_item.name);
                        
                        // Проверяем, монтируется ли том сейчас
                        let is_mounting = mounting_volumes_for_list.borrow().contains(&volume_item.name);
                        
                        if is_mounting {
                            // Показываем спиннер во время монтирования
                            spinner.set_visible(true);
                            spinner.start();
                            eject_button.set_visible(false);
                        } else {
                            // Скрываем спиннер
                            spinner.set_visible(false);
                            spinner.stop();
                            
                            // Показываем кнопку размонтирования/извлечения для смонтированных томов
                            if volume_item.mount.is_some() && (volume_item.can_unmount || volume_item.can_eject) {
                                if volume_item.can_eject {
                                    eject_button.set_child(Some(&Image::from_icon_name("media-eject-symbolic")));
                                    eject_button.set_tooltip_text(Some("Извлечь"));
                                } else {
                                    eject_button.set_child(Some(&Image::from_icon_name("media-eject-symbolic")));
                                    eject_button.set_tooltip_text(Some("Размонтировать"));
                                }
                                eject_button.set_visible(true);
                                eject_button.set_sensitive(true);
                                
                                // Добавляем обработчик клика для размонтирования/извлечения
                                let volume_item_clone = volume_item.clone();
                                
                                eject_button.connect_clicked(move |button| {
                                if let Some(ref mount) = volume_item_clone.mount {
                                    let mount_clone = mount.clone();
                                    let volume_name = volume_item_clone.name.clone();
                                    let can_eject = volume_item_clone.can_eject;
                                    let button_clone = button.clone();
                                    
                                    glib::spawn_future_local(async move {
                                        let result = if can_eject {
                                            mount_clone.eject_with_operation_future(gio::MountUnmountFlags::NONE, None::<&gio::MountOperation>).await
                                        } else {
                                            mount_clone.unmount_with_operation_future(gio::MountUnmountFlags::NONE, None::<&gio::MountOperation>).await
                                        };
                                        
                                        match result {
                                            Ok(()) => {
                                                println!("Том {} успешно извлечен/размонтирован", volume_name);
                                            }
                                            Err(error) => {
                                                let error_msg = error.to_string();
                                                if error_msg.contains("заняты") || error_msg.contains("busy") || error_msg.contains("занят") {
                                                    // Показываем диалог для принудительного отключения
                                                    let dialog = AlertDialog::builder()
                                                        .message(&format!("Том \"{}\" используется приложениями", volume_name))
                                                        .detail("Вы хотите принудительно отключить его?")
                                                        .buttons(vec!["Отмена", "Принудительно отключить"])
                                                        .cancel_button(0)
                                                        .default_button(0)
                                                        .build();
                                                    
                                                    let mount_for_force = mount_clone.clone();
                                                    let volume_name_for_force = volume_name.clone();
                                                    let can_eject_for_force = can_eject;
                                                    
                                                    let window = button_clone.root().and_then(|w| w.downcast::<gtk::Window>().ok());
                                                    
                                                    glib::spawn_future_local(async move {
                                                        if let Ok(response) = dialog.choose_future(window.as_ref()).await {
                                                            if response == 1 { // "Принудительно отключить" button
                                                                let mount_force_clone = mount_for_force.clone();
                                                                let volume_name_force_clone = volume_name_for_force.clone();
                                                                
                                                                let force_result = if can_eject_for_force {
                                                                    mount_force_clone.eject_with_operation_future(gio::MountUnmountFlags::FORCE, None::<&gio::MountOperation>).await
                                                                } else {
                                                                    mount_force_clone.unmount_with_operation_future(gio::MountUnmountFlags::FORCE, None::<&gio::MountOperation>).await
                                                                };
                                                                
                                                                match force_result {
                                                                    Ok(()) => {
                                                                        println!("Том {} принудительно извлечен/размонтирован", volume_name_force_clone);
                                                                    }
                                                                    Err(force_error) => {
                                                                        println!("Не удалось принудительно извлечь/размонтировать том {}: {}", volume_name_force_clone, force_error);
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    });
                                                } else {
                                                    println!("Не удалось извлечь/размонтировать том {}: {}", volume_name, error);
                                                }
                                            }
                                        }
                                    });
                                }
                            });
                            } else {
                                eject_button.set_visible(false);
                            }
                        }
                    }
                }
            }
        });
        
        let volumes_dropdown = DropDown::new(Some(volumes_list.clone()), None::<&gtk::Expression>);
        volumes_dropdown.set_factory(Some(&button_factory));      // Фабрика для кнопки
        volumes_dropdown.set_list_factory(Some(&list_factory));   // Фабрика для раскрытого списка
        volumes_dropdown.set_tooltip_text(Some("Выбрать том для навигации"));
        volumes_dropdown.set_hexpand(false);
        
        let hidden_button = Button::new();
        hidden_button.set_icon_name("view-conceal-symbolic");
        hidden_button.set_tooltip_text(Some("Показать/скрыть скрытые файлы (Ctrl+H)"));
        
        // Создаем кнопку закладок
        let bookmarks_button = Button::new();
        bookmarks_button.set_icon_name("starred-symbolic");
        bookmarks_button.set_tooltip_text(Some("Закладки"));
        
        // Создаем popover для закладок
        let bookmarks_popover = Popover::new();
        bookmarks_popover.set_parent(&bookmarks_button);
        bookmarks_popover.set_position(gtk::PositionType::Bottom);
        
        // Создаем список закладок
        let bookmarks_list = ListBox::new();
        bookmarks_list.set_selection_mode(gtk::SelectionMode::Single);
        bookmarks_list.set_activate_on_single_click(true);
        bookmarks_list.add_css_class("navigation-sidebar");
        bookmarks_list.set_size_request(250, -1);
        
        // Создаем скролл для списка
        let bookmarks_scroll = ScrolledWindow::new();
        bookmarks_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        bookmarks_scroll.set_max_content_height(400);
        bookmarks_scroll.set_propagate_natural_height(true);
        bookmarks_scroll.set_child(Some(&bookmarks_list));
        
        // Устанавливаем содержимое popover
        bookmarks_popover.set_child(Some(&bookmarks_scroll));
        
        header_box.append(&volumes_dropdown);
        
        // Добавляем spacer для прижатия кнопок вправо
        let spacer = Label::new(None);
        spacer.set_hexpand(true);
        header_box.append(&spacer);
        
        // Меняем местами и прижимаем кнопки вправо
        header_box.append(&bookmarks_button);
        header_box.append(&hidden_button);

        // Контейнер для кнопок навигации и поля ввода пути
        let path_box = Box::new(Orientation::Horizontal, 5);
        
        let back_button = Button::new();
        back_button.set_icon_name("go-previous-symbolic");
        back_button.set_tooltip_text(Some("Назад"));
        back_button.set_sensitive(false); // Изначально неактивна
        
        let forward_button = Button::new();
        forward_button.set_icon_name("go-next-symbolic");
        forward_button.set_tooltip_text(Some("Вперед"));
        forward_button.set_sensitive(false); // Изначально неактивна
        
        let path_entry = Entry::new();
        let safe_initial_path = utils::format_path_for_display(&initial_path);
        path_entry.set_text(&safe_initial_path);
        path_entry.set_hexpand(true);
        
        path_box.append(&back_button);
        path_box.append(&forward_button);
        path_box.append(&path_entry);

        // Создание модели данных
        let string_list = StringList::new(&[] as &[&str]);
        
        // Создание ColumnView
        let selection_model = MultiSelection::new(Some(string_list.clone()));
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
        
        // Инициализация истории навигации
        let history = Rc::new(RefCell::new(vec![initial_path.clone()]));
        let history_index = Rc::new(RefCell::new(0));
        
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
            volumes_dropdown: volumes_dropdown.clone(),
            volume_monitor: volume_monitor.clone(),
            volumes_list: volumes_list.clone(),
            volumes_data: volumes_data.clone(),
            mounting_volumes: mounting_volumes.clone(),
            updating_dropdown: updating_dropdown.clone(),
            mounting_volume_name: mounting_volume_name.clone(),
            on_activate_callback: Rc::new(RefCell::new(None)),
            on_selection_changed_callback: Rc::new(RefCell::new(None)),
            history: history.clone(),
            history_index: history_index.clone(),
            back_button: back_button.clone(),
            forward_button: forward_button.clone(),
        };

        // Обработчик кнопки "Назад"
        let current_path_for_back = current_path.clone();
        let string_list_for_back = panel.string_list.clone();
        let path_entry_for_back = panel.path_entry.clone();
        let file_entries_for_back = file_entries.clone();
        let show_hidden_for_back = show_hidden.clone();
        let history_for_back = history.clone();
        let history_index_for_back = history_index.clone();
        let back_button_for_back = panel.back_button.clone();
        let forward_button_for_back = panel.forward_button.clone();
        
        back_button.connect_clicked(move |_| {
            let mut index = history_index_for_back.borrow_mut();
            let history_ref = history_for_back.borrow();
            
            if *index > 0 {
                *index -= 1;
                let new_path = history_ref[*index].clone();
                drop(history_ref);
                drop(index);
                
                *current_path_for_back.borrow_mut() = new_path.clone();
                let safe_path = utils::format_path_for_display(&new_path);
                path_entry_for_back.set_text(&safe_path);
                refresh_directory(&string_list_for_back, &file_entries_for_back, &new_path, *show_hidden_for_back.borrow());
                
                // Обновляем состояние кнопок
                Self::update_navigation_buttons(&back_button_for_back, &forward_button_for_back, &history_for_back, &history_index_for_back);
            }
        });
        
        // Обработчик кнопки "Вперед"
        let current_path_for_forward = current_path.clone();
        let string_list_for_forward = panel.string_list.clone();
        let path_entry_for_forward = panel.path_entry.clone();
        let file_entries_for_forward = file_entries.clone();
        let show_hidden_for_forward = show_hidden.clone();
        let history_for_forward = history.clone();
        let history_index_for_forward = history_index.clone();
        let back_button_for_forward = panel.back_button.clone();
        let forward_button_for_forward = panel.forward_button.clone();
        
        forward_button.connect_clicked(move |_| {
            let mut index = history_index_for_forward.borrow_mut();
            let history_ref = history_for_forward.borrow();
            
            if *index < history_ref.len() - 1 {
                *index += 1;
                let new_path = history_ref[*index].clone();
                drop(history_ref);
                drop(index);
                
                *current_path_for_forward.borrow_mut() = new_path.clone();
                let safe_path = utils::format_path_for_display(&new_path);
                path_entry_for_forward.set_text(&safe_path);
                refresh_directory(&string_list_for_forward, &file_entries_for_forward, &new_path, *show_hidden_for_forward.borrow());
                
                // Обновляем состояние кнопок
                Self::update_navigation_buttons(&back_button_for_forward, &forward_button_for_forward, &history_for_forward, &history_index_for_forward);
            }
        });
        
        // Обработчик поля ввода пути
        let current_path_for_entry = current_path.clone();
        let string_list_for_entry = panel.string_list.clone();
        let file_entries_for_entry = file_entries.clone();
        let show_hidden_for_entry = show_hidden.clone();
        let history_for_entry = history.clone();
        let history_index_for_entry = history_index.clone();
        let back_button_for_entry = panel.back_button.clone();
        let forward_button_for_entry = panel.forward_button.clone();
        
        panel.path_entry.connect_activate(move |entry| {
            let new_path = PathBuf::from(entry.text());
            if new_path.exists() && new_path.is_dir() {
                Self::navigate_to_path(
                    &new_path,
                    &current_path_for_entry,
                    entry,
                    &string_list_for_entry,
                    &file_entries_for_entry,
                    &show_hidden_for_entry,
                    &history_for_entry,
                    &history_index_for_entry,
                    &back_button_for_entry,
                    &forward_button_for_entry,
                );
            } else {
                // Вернуть старый путь если новый недействителен
                let safe_path = utils::format_path_for_display(&current_path_for_entry.borrow());
                entry.set_text(&safe_path);
            }
        });

        // Обработчик кнопки скрытых файлов
        let current_path_for_hidden = current_path.clone();
        let string_list_for_hidden = panel.string_list.clone();
        let file_entries_for_hidden = file_entries.clone();
        let show_hidden_for_hidden = show_hidden.clone();
        let hidden_button_clone = hidden_button.clone();
        
        hidden_button.connect_clicked(move |_| {
            let mut show_hidden_ref = show_hidden_for_hidden.borrow_mut();
            *show_hidden_ref = !*show_hidden_ref;
            
            // Обновляем внешний вид кнопки
            if *show_hidden_ref {
                hidden_button_clone.set_icon_name("view-reveal-symbolic");
                hidden_button_clone.add_css_class("suggested-action");
            } else {
                hidden_button_clone.set_icon_name("view-conceal-symbolic");
                hidden_button_clone.remove_css_class("suggested-action");
            }
            
            let current_path_ref = current_path_for_hidden.borrow();
            refresh_directory(&string_list_for_hidden, &file_entries_for_hidden, &current_path_ref, *show_hidden_ref);
        });

        // Обработка активации элемента (двойной клик или Enter)
        let current_path_for_activate = current_path.clone();
        let string_list_for_activate = panel.string_list.clone();
        let path_entry_for_activate = panel.path_entry.clone();
        let file_entries_for_activate = file_entries.clone();
        let show_hidden_for_activate = show_hidden.clone();
        let history_for_activate = history.clone();
        let history_index_for_activate = history_index.clone();
        let back_button_for_activate = panel.back_button.clone();
        let forward_button_for_activate = panel.forward_button.clone();
        
        panel.column_view.connect_activate(move |_, position| {
            // Получаем элемент по позиции
            if let Some(item) = string_list_for_activate.item(position) {
                if let Ok(string_obj) = item.downcast::<gtk::StringObject>() {
                    let text = string_obj.string().to_string();
                    let current_path_ref = current_path_for_activate.borrow();
                    
                    if text == ".." {
                        // Переход в родительскую директорию
                        if let Some(parent) = current_path_ref.parent() {
                            let parent_path = parent.to_path_buf();
                            drop(current_path_ref);
                            
                            Self::navigate_to_path(
                                &parent_path,
                                &current_path_for_activate,
                                &path_entry_for_activate,
                                &string_list_for_activate,
                                &file_entries_for_activate,
                                &show_hidden_for_activate,
                                &history_for_activate,
                                &history_index_for_activate,
                                &back_button_for_activate,
                                &forward_button_for_activate,
                            );
                        }
                    } else {
                        // Используем имя файла как есть, без очистки эмодзи
                        let selected_path = current_path_ref.join(&text);
                        drop(current_path_ref);
                        
                        if selected_path.is_dir() {
                            // Переход в директорию с историей
                            Self::navigate_to_path(
                                &selected_path,
                                &current_path_for_activate,
                                &path_entry_for_activate,
                                &string_list_for_activate,
                                &file_entries_for_activate,
                                &show_hidden_for_activate,
                                &history_for_activate,
                                &history_index_for_activate,
                                &back_button_for_activate,
                                &forward_button_for_activate,
                            );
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
        let on_selection_changed_callback_clone = panel.on_selection_changed_callback.clone();
        panel.selection_model.connect_selection_changed(move |_, _, _| {
            if let Some(callback) = on_activate_callback_clone.borrow().as_ref() {
                callback();
            }
            if let Some(callback) = on_selection_changed_callback_clone.borrow().as_ref() {
                callback();
            }
        });

        // Инициализация и обработчики томов
        Self::setup_volume_handlers(&panel);
        panel.update_volumes();

        // Первоначальная загрузка директории
        refresh_directory(&panel.string_list, &file_entries, &initial_path, false);

        // Загружаем закладки после создания панели
        let bookmarks_data = Self::load_bookmarks_into_list(&bookmarks_list);
        
        // Обработчик выбора закладки
        let current_path_for_bookmarks = current_path.clone();
        let string_list_for_bookmarks = panel.string_list.clone();
        let path_entry_for_bookmarks = panel.path_entry.clone();
        let file_entries_for_bookmarks = file_entries.clone();
        let show_hidden_for_bookmarks = show_hidden.clone();
        let history_for_bookmarks = history.clone();
        let history_index_for_bookmarks = history_index.clone();
        let back_button_for_bookmarks = panel.back_button.clone();
        let forward_button_for_bookmarks = panel.forward_button.clone();
        let bookmarks_popover_for_close = bookmarks_popover.clone();
        
        bookmarks_list.connect_row_activated(move |_, row| {
            let index = row.index() as usize;
            if let Some(path) = bookmarks_data.get(index) {
                if path.exists() && path.is_dir() {
                    Self::navigate_to_path(
                        &path,
                        &current_path_for_bookmarks,
                        &path_entry_for_bookmarks,
                        &string_list_for_bookmarks,
                        &file_entries_for_bookmarks,
                        &show_hidden_for_bookmarks,
                        &history_for_bookmarks,
                        &history_index_for_bookmarks,
                        &back_button_for_bookmarks,
                        &forward_button_for_bookmarks,
                    );
                    bookmarks_popover_for_close.popdown();
                }
            }
        });
        
        // Обработчик клика на кнопку закладок
        let bookmarks_popover_clone = bookmarks_popover.clone();
        bookmarks_button.connect_clicked(move |_| {
            bookmarks_popover_clone.popup();
        });

        // Добавляем контроллер клавиатуры для горячих клавиш навигации
        let key_controller = EventControllerKey::new();
        let current_path_for_keys = current_path.clone();
        let string_list_for_keys = panel.string_list.clone();
        let path_entry_for_keys = panel.path_entry.clone();
        let file_entries_for_keys = file_entries.clone();
        let show_hidden_for_keys = show_hidden.clone();
        let history_for_keys = history.clone();
        let history_index_for_keys = history_index.clone();
        let back_button_for_keys = panel.back_button.clone();
        let forward_button_for_keys = panel.forward_button.clone();
        
        key_controller.connect_key_pressed(move |_, key, _code, modifier| {
            // Alt + Left Arrow (Назад)
            if modifier.contains(ModifierType::ALT_MASK) && key == Key::Left {
                let mut index = history_index_for_keys.borrow_mut();
                let history_ref = history_for_keys.borrow();
                
                if *index > 0 {
                    *index -= 1;
                    let new_path = history_ref[*index].clone();
                    drop(history_ref);
                    drop(index);
                    
                    *current_path_for_keys.borrow_mut() = new_path.clone();
                    let safe_path = utils::format_path_for_display(&new_path);
                    path_entry_for_keys.set_text(&safe_path);
                    refresh_directory(&string_list_for_keys, &file_entries_for_keys, &new_path, *show_hidden_for_keys.borrow());
                    
                    Self::update_navigation_buttons(&back_button_for_keys, &forward_button_for_keys, &history_for_keys, &history_index_for_keys);
                }
                return glib::Propagation::Stop;
            }
            
            // Alt + Right Arrow (Вперед)
            if modifier.contains(ModifierType::ALT_MASK) && key == Key::Right {
                let mut index = history_index_for_keys.borrow_mut();
                let history_ref = history_for_keys.borrow();
                
                if *index < history_ref.len() - 1 {
                    *index += 1;
                    let new_path = history_ref[*index].clone();
                    drop(history_ref);
                    drop(index);
                    
                    *current_path_for_keys.borrow_mut() = new_path.clone();
                    let safe_path = utils::format_path_for_display(&new_path);
                    path_entry_for_keys.set_text(&safe_path);
                    refresh_directory(&string_list_for_keys, &file_entries_for_keys, &new_path, *show_hidden_for_keys.borrow());
                    
                    Self::update_navigation_buttons(&back_button_for_keys, &forward_button_for_keys, &history_for_keys, &history_index_for_keys);
                }
                return glib::Propagation::Stop;
            }
            
            glib::Propagation::Proceed
        });
        
        panel.column_view.add_controller(key_controller);
        
        // Добавляем контроллер мыши для дополнительных кнопок
        let mouse_controller = GestureClick::new();
        mouse_controller.set_button(0); // Слушаем все кнопки мыши
        
        let current_path_for_mouse = current_path.clone();
        let string_list_for_mouse = panel.string_list.clone();
        let path_entry_for_mouse = panel.path_entry.clone();
        let file_entries_for_mouse = file_entries.clone();
        let show_hidden_for_mouse = show_hidden.clone();
        let history_for_mouse = history.clone();
        let history_index_for_mouse = history_index.clone();
        let back_button_for_mouse = panel.back_button.clone();
        let forward_button_for_mouse = panel.forward_button.clone();
        
        mouse_controller.connect_pressed(move |controller, _n_press, _x, _y| {
            // Получаем номер кнопки мыши
            let button = controller.current_button();
            
            // Кнопка "Назад" (обычно кнопка 8 или 4)
            if button == 8 || button == 4 {
                    let mut index = history_index_for_mouse.borrow_mut();
                    let history_ref = history_for_mouse.borrow();
                    
                    if *index > 0 {
                        *index -= 1;
                        let new_path = history_ref[*index].clone();
                        drop(history_ref);
                        drop(index);
                        
                        *current_path_for_mouse.borrow_mut() = new_path.clone();
                        let safe_path = utils::format_path_for_display(&new_path);
                        path_entry_for_mouse.set_text(&safe_path);
                        refresh_directory(&string_list_for_mouse, &file_entries_for_mouse, &new_path, *show_hidden_for_mouse.borrow());
                        
                        Self::update_navigation_buttons(&back_button_for_mouse, &forward_button_for_mouse, &history_for_mouse, &history_index_for_mouse);
                    }
                }
                
            // Кнопка "Вперед" (обычно кнопка 9 или 5)
            if button == 9 || button == 5 {
                let mut index = history_index_for_mouse.borrow_mut();
                let history_ref = history_for_mouse.borrow();
                
                if *index < history_ref.len() - 1 {
                    *index += 1;
                    let new_path = history_ref[*index].clone();
                    drop(history_ref);
                    drop(index);
                    
                    *current_path_for_mouse.borrow_mut() = new_path.clone();
                    let safe_path = utils::format_path_for_display(&new_path);
                    path_entry_for_mouse.set_text(&safe_path);
                    refresh_directory(&string_list_for_mouse, &file_entries_for_mouse, &new_path, *show_hidden_for_mouse.borrow());
                    
                    Self::update_navigation_buttons(&back_button_for_mouse, &forward_button_for_mouse, &history_for_mouse, &history_index_for_mouse);
                }
            }
        });
        
        panel.column_view.add_controller(mouse_controller);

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
            self.hidden_button.set_icon_name("view-reveal-symbolic");
            self.hidden_button.add_css_class("suggested-action");
        } else {
            self.hidden_button.set_icon_name("view-conceal-symbolic");
            self.hidden_button.remove_css_class("suggested-action");
        }
        
        let current_path_ref = self.current_path.borrow();
        refresh_directory(&self.string_list, &self.file_entries, &current_path_ref, *show_hidden_ref);
    }

    pub fn get_selected_file(&self) -> Option<PathBuf> {
        let selected_files = self.get_selected_files();
        selected_files.into_iter().next()
    }

    pub fn get_selected_files(&self) -> Vec<PathBuf> {
        let mut selected_files = Vec::new();
        let selection = self.selection_model.selection();
        
        for i in 0..self.string_list.n_items() {
            if selection.contains(i) {
                if let Some(item) = self.string_list.item(i) {
                    if let Ok(string_obj) = item.downcast::<gtk::StringObject>() {
                        let text = string_obj.string().to_string();
                        
                        if text == ".." {
                            continue; // Пропускаем родительскую директорию
                        }
                        
                        // Используем имя как есть
                        let selected_path = self.current_path.borrow().join(&text);
                        
                        if selected_path.exists() {
                            selected_files.push(selected_path);
                        }
                    }
                }
            }
        }
        
        selected_files
    }

    pub fn set_on_activate_callback<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        *self.on_activate_callback.borrow_mut() = Some(std::boxed::Box::new(callback));
    }

    pub fn set_on_selection_changed_callback<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        *self.on_selection_changed_callback.borrow_mut() = Some(std::boxed::Box::new(callback));
    }

    pub fn grab_focus(&self) {
        // Передаем фокус на ColumnView для обработки клавиатурного ввода
        self.column_view.grab_focus();
    }

    pub fn clear_selection(&self) {
        // Временно отключаем callback чтобы избежать двойного заимствования
        let old_callback = self.on_activate_callback.borrow_mut().take();
        
        // Очищаем все выделение в панели
        self.selection_model.unselect_all();
        
        // Восстанавливаем callback
        *self.on_activate_callback.borrow_mut() = old_callback;
    }

    pub fn select_first_item(&self) {
        // Выделяем первый элемент в панели (делает переключение видимым)
        if self.string_list.n_items() > 0 {
            self.selection_model.select_item(0, false);
        }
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

    fn setup_volume_handlers(panel: &FilePanel) {
        let volumes_dropdown_clone = panel.volumes_dropdown.clone();
        let volumes_data_clone = panel.volumes_data.clone();
        let mounting_volumes_clone = panel.mounting_volumes.clone();
        let updating_dropdown_clone = panel.updating_dropdown.clone();
        let volumes_list_clone = panel.volumes_list.clone();
        let current_path_clone = panel.current_path.clone();
        let string_list_clone = panel.string_list.clone();
        let path_entry_clone = panel.path_entry.clone();
        let file_entries_clone = panel.file_entries.clone();
        let show_hidden_clone = panel.show_hidden.clone();
        let mounting_volume_name_clone = panel.mounting_volume_name.clone();
        // Добавляем переменные для истории навигации
        let history_clone = panel.history.clone();
        let history_index_clone = panel.history_index.clone();
        let back_button_clone = panel.back_button.clone();
        let forward_button_clone = panel.forward_button.clone();
        
        // Обработчик выбора тома
        volumes_dropdown_clone.connect_selected_item_notify(move |dropdown| {
            // Проверяем, не обновляем ли мы DropDown программно
            if *updating_dropdown_clone.borrow() {
                return; // Игнорируем программные обновления
            }
            
            let selected = dropdown.selected();
            if selected != gtk::INVALID_LIST_POSITION {
                let volumes_data_ref = volumes_data_clone.borrow();
                if let Some(volume_item) = volumes_data_ref.get(selected as usize) {
                    let volume_clone = volume_item.clone();
                    drop(volumes_data_ref);
                    
                    if let Some(ref mount) = volume_clone.mount {
                        // Том уже смонтирован, переходим к нему с добавлением в историю
                        let mount_path = mount.default_location().path().unwrap();
                        Self::navigate_to_path(
                            &mount_path,
                            &current_path_clone,
                            &path_entry_clone,
                            &string_list_clone,
                            &file_entries_clone,
                            &show_hidden_clone,
                            &history_clone,
                            &history_index_clone,
                            &back_button_clone,
                            &forward_button_clone,
                        );
                    } else if let Some(ref volume) = volume_clone.volume {
                        // Том не смонтирован, начинаем монтирование
                        
                        // Проверяем, не монтируется ли том уже
                        if mounting_volumes_clone.borrow().contains(&volume_clone.name) {
                            return; // Том уже монтируется, выходим
                        }
                        
                        // Добавляем том в список монтируемых и показываем спиннер
                        mounting_volumes_clone.borrow_mut().insert(volume_clone.name.clone());
                        
                        // Сохраняем имя монтируемого тома
                        *mounting_volume_name_clone.borrow_mut() = Some(volume_clone.name.clone());
                        
                        // Получаем текущий выбранный индекс
                        let current_selected = dropdown.selected();
                        
                        // Обновляем интерфейс чтобы показать спиннер
                        volumes_list_clone.items_changed(0, volumes_list_clone.n_items(), volumes_list_clone.n_items());
                        
                        // Принудительно обновляем кнопку DropDown
                        *updating_dropdown_clone.borrow_mut() = true;
                        dropdown.set_selected(gtk::INVALID_LIST_POSITION);
                        dropdown.set_selected(current_selected);
                        *updating_dropdown_clone.borrow_mut() = false;
                        
                        let volume_clone_for_mount = volume.clone();
                        let volume_name_for_mount = volume_clone.name.clone();
                        let mounting_volumes_for_mount = mounting_volumes_clone.clone();
                        let volumes_list_for_mount = volumes_list_clone.clone();
                        let current_path_clone_for_mount = current_path_clone.clone();
                        let string_list_clone_for_mount = string_list_clone.clone();
                        let path_entry_clone_for_mount = path_entry_clone.clone();
                        let file_entries_clone_for_mount = file_entries_clone.clone();
                        let show_hidden_clone_for_mount = show_hidden_clone.clone();
                        let dropdown_for_async = dropdown.clone();
                        let updating_dropdown_for_async = updating_dropdown_clone.clone();
                        let _volumes_data_for_async = volumes_data_clone.clone();
                        let mounting_volume_name_for_async = mounting_volume_name_clone.clone();
                        // Переменные для истории навигации
                        let history_for_mount = history_clone.clone();
                        let history_index_for_mount = history_index_clone.clone();
                        let back_button_for_mount = back_button_clone.clone();
                        let forward_button_for_mount = forward_button_clone.clone();
                        
                        glib::spawn_future_local(async move {
                            match volume_clone_for_mount.mount_future(gio::MountMountFlags::NONE, None::<&gio::MountOperation>).await {
                                Ok(()) => {
                                    // Убираем том из списка монтируемых
                                    mounting_volumes_for_mount.borrow_mut().remove(&volume_name_for_mount);
                                    
                                    // Очищаем имя монтируемого тома
                                    *mounting_volume_name_for_async.borrow_mut() = None;
                                    
                                    // Обновляем интерфейс чтобы скрыть спиннер
                                    volumes_list_for_mount.items_changed(0, volumes_list_for_mount.n_items(), volumes_list_for_mount.n_items());
                                    
                                    if let Some(mount) = volume_clone_for_mount.get_mount() {
                                        let mount_path = mount.default_location().path().unwrap();
                                        Self::navigate_to_path(
                                            &mount_path,
                                            &current_path_clone_for_mount,
                                            &path_entry_clone_for_mount,
                                            &string_list_clone_for_mount,
                                            &file_entries_clone_for_mount,
                                            &show_hidden_clone_for_mount,
                                            &history_for_mount,
                                            &history_index_for_mount,
                                            &back_button_for_mount,
                                            &forward_button_for_mount,
                                        );
                                    }
                                    
                                    // НЕ обновляем выбранный элемент здесь, так как это будет сделано в обработчике mount_added
                                }
                                Err(error) => {
                                    // Убираем том из списка монтируемых при ошибке
                                    mounting_volumes_for_mount.borrow_mut().remove(&volume_name_for_mount);
                                    
                                    // Очищаем имя монтируемого тома
                                    *mounting_volume_name_for_async.borrow_mut() = None;
                                    
                                    // Обновляем интерфейс чтобы скрыть спиннер
                                    volumes_list_for_mount.items_changed(0, volumes_list_for_mount.n_items(), volumes_list_for_mount.n_items());
                                    
                                    // Обновляем кнопку DropDown безопасно из main thread
                                    let dropdown_clone = dropdown_for_async.clone();
                                    let updating_dropdown_clone = updating_dropdown_for_async.clone();
                                    glib::idle_add_local_once(move || {
                                        *updating_dropdown_clone.borrow_mut() = true;
                                        let current = dropdown_clone.selected();
                                        dropdown_clone.set_selected(gtk::INVALID_LIST_POSITION);
                                        dropdown_clone.set_selected(current);
                                        *updating_dropdown_clone.borrow_mut() = false;
                                    });
                                    
                                    // Показываем диалог с ошибкой монтирования
                                    let dialog = AlertDialog::builder()
                                        .message(&format!("Не удалось смонтировать том \"{}\"", volume_name_for_mount))
                                        .detail(&format!("Ошибка: {}", error))
                                        .buttons(vec!["OK"])
                                        .default_button(0)
                                        .build();
                                    
                                    // Получаем окно для диалога
                                    if let Some(window) = dropdown_for_async.root().and_then(|w| w.downcast::<gtk::Window>().ok()) {
                                        glib::spawn_future_local(async move {
                                            let _ = dialog.choose_future(Some(&window)).await;
                                        });
                                    } else {
                                        // Если не можем получить окно, показываем диалог без родителя
                                        glib::spawn_future_local(async move {
                                            let _ = dialog.choose_future(None::<&gtk::Window>).await;
                                        });
                                    }
                                }
                            }
                        });
                    } else if let Some(ref uri) = volume_clone.uri {
                        // Системная папка, переходим к ней с добавлением в историю
                        if let Some(path) = gio::File::for_uri(uri).path() {
                            Self::navigate_to_path(
                                &path,
                                &current_path_clone,
                                &path_entry_clone,
                                &string_list_clone,
                                &file_entries_clone,
                                &show_hidden_clone,
                                &history_clone,
                                &history_index_clone,
                                &back_button_clone,
                                &forward_button_clone,
                            );
                        }
                    }
                }
            }
        });

        // Обработчики событий VolumeMonitor
        let volume_monitor_clone = panel.volume_monitor.clone();
        let volumes_list_clone = panel.volumes_list.clone();
        let volumes_data_clone = panel.volumes_data.clone();
        let volumes_dropdown_for_mount = panel.volumes_dropdown.clone();
        let updating_dropdown_for_mount = panel.updating_dropdown.clone();
        let mounting_volume_name_for_mount = panel.mounting_volume_name.clone();
        let mounting_volumes_for_mount = panel.mounting_volumes.clone();
        
        volume_monitor_clone.connect_mount_added(move |monitor, mount| {
            // Сохраняем имя смонтированного тома
            let mount_name = mount.name().to_string();
            
            // Обновляем список томов
            Self::update_volumes_static(monitor, &volumes_list_clone, &volumes_data_clone);
            
            // Проверяем, является ли это томом, который мы монтировали
            let is_our_mount = if let Some(ref mounting_name) = *mounting_volume_name_for_mount.borrow() {
                mounting_name == &mount_name
            } else {
                false
            };
            
            // Устанавливаем выбор только если это том, который мы монтировали
            if is_our_mount {
                // Убираем том из списка монтируемых
                mounting_volumes_for_mount.borrow_mut().remove(&mount_name);
                
                // Находим индекс смонтированного тома в обновленном списке
                let volumes_data_ref = volumes_data_clone.borrow();
                let new_index = volumes_data_ref.iter().position(|v| v.name == mount_name);
                drop(volumes_data_ref);
                
                // Устанавливаем правильный выбранный элемент
                if let Some(index) = new_index {
                    *updating_dropdown_for_mount.borrow_mut() = true;
                    volumes_dropdown_for_mount.set_selected(index as u32);
                    *updating_dropdown_for_mount.borrow_mut() = false;
                }
                
                // Очищаем имя монтируемого тома
                *mounting_volume_name_for_mount.borrow_mut() = None;
            }
            
            // Принудительно обновляем список, чтобы скрыть спиннер
            volumes_list_clone.items_changed(0, volumes_list_clone.n_items(), volumes_list_clone.n_items());
        });
        
        let volume_monitor_clone2 = panel.volume_monitor.clone();
        let volumes_list_clone2 = panel.volumes_list.clone();
        let volumes_data_clone2 = panel.volumes_data.clone();
        
        let current_path_clone2 = panel.current_path.clone();
        let path_entry_clone2 = panel.path_entry.clone();
        let string_list_clone2 = panel.string_list.clone();
        let file_entries_clone2 = panel.file_entries.clone();
        let show_hidden_clone2 = panel.show_hidden.clone();
        
        volume_monitor_clone2.connect_mount_removed(move |monitor, mount| {
            // Проверяем, нужно ли перейти в домашнюю папку
            if let Some(mount_path) = mount.default_location().path() {
                Self::navigate_to_home_if_in_unmounted_path(
                    &mount_path,
                    &current_path_clone2,
                    &path_entry_clone2,
                    &string_list_clone2,
                    &file_entries_clone2,
                    &show_hidden_clone2,
                );
            }
            
            Self::update_volumes_static(monitor, &volumes_list_clone2, &volumes_data_clone2);
        });
        
        let volume_monitor_clone3 = panel.volume_monitor.clone();
        let volumes_list_clone3 = panel.volumes_list.clone();
        let volumes_data_clone3 = panel.volumes_data.clone();
        
        volume_monitor_clone3.connect_volume_added(move |monitor, _volume| {
            Self::update_volumes_static(monitor, &volumes_list_clone3, &volumes_data_clone3);
        });
        
        let volume_monitor_clone4 = panel.volume_monitor.clone();
        let volumes_list_clone4 = panel.volumes_list.clone();
        let volumes_data_clone4 = panel.volumes_data.clone();
        
        volume_monitor_clone4.connect_volume_removed(move |monitor, _volume| {
            Self::update_volumes_static(monitor, &volumes_list_clone4, &volumes_data_clone4);
        });
    }

    fn update_volumes(&self) {
        Self::update_volumes_static(&self.volume_monitor, &self.volumes_list, &self.volumes_data);
    }

    fn update_volumes_static(
        volume_monitor: &gio::VolumeMonitor,
        volumes_list: &StringList,
        volumes_data: &Rc<RefCell<Vec<VolumeItem>>>,
    ) {
        let mut volumes = Vec::new();
        
        // Добавляем системные места
        volumes.push(VolumeItem::new_system("Домашняя папка".to_string(), dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home"))));
        volumes.push(VolumeItem::new_system("Корень файловой системы".to_string(), PathBuf::from("/")));
        
        // Получаем смонтированные тома
        for mount in volume_monitor.mounts() {
            // Пропускаем только действительно системные монты
            let root = mount.default_location();
            let skip_mount = if let Some(path) = root.path() {
                let path_str = path.to_string_lossy();
                
                // Пропускаем системные файловые системы
                if path_str.starts_with("/proc") ||
                   path_str.starts_with("/sys") ||
                   path_str.starts_with("/dev") ||
                   path_str.starts_with("/run") ||
                   path_str.starts_with("/tmp") ||
                   path_str == "/" {
                    true
                } else if path_str == dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home")).to_string_lossy() {
                    // Пропускаем саму домашнюю директорию
                    true
                } else {
                    // Не пропускаем монты внутри /home - это могут быть пользовательские монты
                    false
                }
            } else {
                false
            };
            
            if skip_mount {
                continue;
            }
            
            volumes.push(VolumeItem::new_from_mount(&mount));
        }
        
        // Получаем все тома (включая несмонтированные)
        for volume in volume_monitor.volumes() {
            // Добавляем только несмонтированные тома
            if volume.get_mount().is_none() {
                // Проверяем, что это не системный том
                if let Some(uuid) = volume.uuid() {
                    if !uuid.is_empty() {
                        volumes.push(VolumeItem::new_from_volume(&volume));
                    }
                } else {
                    // Если UUID нет, проверяем по имени
                    let name = volume.name().to_string();
                    if !name.is_empty() && !name.starts_with("System") && !name.starts_with("/") {
                        volumes.push(VolumeItem::new_from_volume(&volume));
                    }
                }
            }
        }
        
        // Обновляем список (убираем эмодзи, так как теперь используем иконки)
        let volume_names: Vec<String> = volumes.iter().map(|v| v.name.clone()).collect();
        
        volumes_list.splice(0, volumes_list.n_items(), &volume_names.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        *volumes_data.borrow_mut() = volumes;
    }

    fn get_volume_icon(volume_item: &VolumeItem) -> &'static str {
        if let Some(ref mount) = volume_item.mount {
            // Смонтированные тома
            if let Some(ref volume) = mount.volume() {
                match volume.identifier("class") {
                    Some(class) if class.contains("network") => "folder-remote-symbolic",
                    Some(class) if class.contains("optical") => "media-optical-symbolic",
                    _ => {
                        if mount.can_eject() || volume.can_eject() {
                            "drive-removable-media-symbolic"
                        } else {
                            "drive-harddisk-symbolic"
                        }
                    }
                }
            } else {
                // Монт без volume (например, сетевой)
                "folder-remote-symbolic"
            }
        } else if let Some(ref volume) = volume_item.volume {
            // Несмонтированные тома
            if volume.can_eject() {
                "drive-removable-media-symbolic"
            } else {
                "drive-harddisk-symbolic"
            }
        } else {
            // Системные места
            if volume_item.name.contains("Домашняя") {
                "user-home-symbolic"
            } else if volume_item.name.contains("Корень") {
                "drive-harddisk-system-symbolic"
            } else {
                "folder-symbolic"
            }
        }
    }

    fn navigate_to_home_if_in_unmounted_path(
        unmounted_path: &Path,
        current_path: &Rc<RefCell<PathBuf>>,
        path_entry: &Entry,
        string_list: &StringList,
        file_entries: &Rc<RefCell<Vec<FileEntry>>>,
        show_hidden: &Rc<RefCell<bool>>,
    ) {
        let current = current_path.borrow().clone();
        
        // Проверяем, находится ли текущий путь внутри размонтированного тома
        if current.starts_with(unmounted_path) {
            // Переходим в домашнюю папку
            let home_path = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home"));
            Self::navigate_to_path_static(
                &home_path,
                current_path,
                path_entry,
                string_list,
                file_entries,
                show_hidden,
            );
            println!("Перешли в домашнюю папку после размонтирования тома");
        }
    }

    fn load_bookmarks_into_list(bookmarks_list: &ListBox) -> Vec<PathBuf> {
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
        if let Ok(content) = std::fs::read_to_string(&bookmarks_file) {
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

    // Методы для работы с историей навигации
    fn add_to_history(
        path: &PathBuf,
        history: &Rc<RefCell<Vec<PathBuf>>>,
        history_index: &Rc<RefCell<usize>>,
    ) {
        let mut history_ref = history.borrow_mut();
        let mut index_ref = history_index.borrow_mut();
        
        // Если это не последний элемент в истории, удаляем все элементы после текущего
        if *index_ref < history_ref.len() - 1 {
            history_ref.drain((*index_ref + 1)..);
        }
        
        // Проверяем, не является ли это дублированием текущего пути
        if let Some(last_path) = history_ref.last() {
            if last_path == path {
                return; // Не добавляем дубликат
            }
        }
        
        // Добавляем новый путь
        history_ref.push(path.clone());
        *index_ref = history_ref.len() - 1;
    }

    fn update_navigation_buttons(
        back_button: &Button,
        forward_button: &Button,
        history: &Rc<RefCell<Vec<PathBuf>>>,
        history_index: &Rc<RefCell<usize>>,
    ) {
        let history_ref = history.borrow();
        let index = *history_index.borrow();
        
        // Кнопка "Назад" активна, если есть предыдущие элементы
        back_button.set_sensitive(index > 0);
        
        // Кнопка "Вперед" активна, если есть следующие элементы
        forward_button.set_sensitive(index < history_ref.len() - 1);
    }

    fn navigate_to_path(
        new_path: &PathBuf,
        current_path: &Rc<RefCell<PathBuf>>,
        path_entry: &Entry,
        string_list: &StringList,
        file_entries: &Rc<RefCell<Vec<FileEntry>>>,
        show_hidden: &Rc<RefCell<bool>>,
        history: &Rc<RefCell<Vec<PathBuf>>>,
        history_index: &Rc<RefCell<usize>>,
        back_button: &Button,
        forward_button: &Button,
    ) {
        if new_path.exists() && new_path.is_dir() {
            // Добавляем в историю
            Self::add_to_history(new_path, history, history_index);
            
            // Обновляем текущий путь
            *current_path.borrow_mut() = new_path.clone();
            let safe_path = utils::format_path_for_display(new_path);
            path_entry.set_text(&safe_path);
            
            // Обновляем содержимое директории
            refresh_directory(string_list, file_entries, new_path, *show_hidden.borrow());
            
            // Обновляем состояние кнопок
            Self::update_navigation_buttons(back_button, forward_button, history, history_index);
        }
    }

    fn navigate_to_path_static(
        new_path: &PathBuf,
        current_path: &Rc<RefCell<PathBuf>>,
        path_entry: &Entry,
        string_list: &StringList,
        file_entries: &Rc<RefCell<Vec<FileEntry>>>,
        show_hidden: &Rc<RefCell<bool>>,
    ) {
        if new_path.exists() && new_path.is_dir() {
            // Навигация без добавления в историю (для системных операций)
            *current_path.borrow_mut() = new_path.clone();
            let safe_path = utils::format_path_for_display(new_path);
            path_entry.set_text(&safe_path);
            refresh_directory(string_list, file_entries, new_path, *show_hidden.borrow());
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