//! Файловая панель: дерево виджетов, публичный API и состояние.
//!
//! Разделена на подмодули по ответственности:
//! [`bookmarks`] — закладки, [`directory`] — чтение каталога в модель,
//! [`handlers`] — разводка сигналов, [`history`] — история навигации,
//! [`mount_state`] — учёт монтируемых томов, [`volumes`] — список томов.
//! Подмодули дополняют `impl FilePanel` и видят его приватные поля.

use gtk::prelude::*;
use gtk::{
    Box, Button, Entry, Label, Orientation, ScrolledWindow,
    ColumnView, ColumnViewColumn, ListItem, SignalListItemFactory,
    MultiSelection, Image, DropDown,
    Popover, ListBox
};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::cell::{Cell, RefCell};
use tracing::info;
use crate::file_entry::FileEntry;
use crate::utils;

mod bookmarks;
mod directory;
mod handlers;
mod history;
mod mount_state;
mod volumes;

use directory::refresh_directory;
use history::NavigationHistory;
use mount_state::MountState;
use volumes::{VolumeItem, VolumeRowWidgets};

pub struct FilePanel {
    container: Box,
    current_path: RefCell<PathBuf>,
    path_entry: Entry,
    column_view: ColumnView,
    /// Модель файлового списка: типизированные `FileEntry`, а не строки
    store: gio::ListStore,
    selection_model: MultiSelection,
    show_hidden: Cell<bool>,
    hidden_button: Button,
    volumes_dropdown: DropDown,
    volume_monitor: gio::VolumeMonitor,
    volumes_store: gio::ListStore,
    mount_state: RefCell<MountState>,
    updating_dropdown: Cell<bool>,
    on_activate_callback: RefCell<Option<std::boxed::Box<dyn Fn()>>>,
    on_selection_changed_callback: RefCell<Option<std::boxed::Box<dyn Fn()>>>,
    history: RefCell<NavigationHistory>,
    back_button: Button,
    forward_button: Button,
    // Фабрики хранятся для привязки connect_bind после создания Rc<Self>
    button_factory: SignalListItemFactory,
    list_factory: SignalListItemFactory,
    name_factory: SignalListItemFactory,
}

impl FilePanel {
    pub fn new(initial_path: PathBuf, show_hidden: bool) -> Rc<Self> {
        let container = Box::new(Orientation::Vertical, 5);
        container.set_margin_top(5);
        container.set_margin_bottom(5);
        container.set_margin_start(5);
        container.set_margin_end(5);

        // Заголовок панели
        let header_box = Box::new(Orientation::Horizontal, 5);

        // Создаем выпадающий список томов
        let volumes_store = gio::ListStore::new::<VolumeItem>();

        // Создаем фабрику для кнопки DropDown (выбранный элемент)
        let button_factory = SignalListItemFactory::new();
        button_factory.connect_setup(|_, list_item| {
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                list_item.set_child(Some(&VolumeRowWidgets::setup()));
            }
        });

        // Создаем фабрику для раскрытого списка томов
        let list_factory = SignalListItemFactory::new();
        list_factory.connect_setup(|_, list_item| {
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                list_item.set_child(Some(&VolumeRowWidgets::setup()));
            }
        });
        
        // Инициализируем VolumeMonitor
        let volume_monitor = gio::VolumeMonitor::get();
        let mount_state = RefCell::new(MountState::new());

        let volumes_dropdown = DropDown::new(Some(volumes_store.clone()), None::<&gtk::Expression>);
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
        let store = gio::ListStore::new::<FileEntry>();

        // Создание ColumnView
        let selection_model = MultiSelection::new(Some(store.clone()));
        let column_view = ColumnView::new(Some(selection_model.clone()));
        column_view.set_hexpand(true);
        column_view.set_vexpand(true);

        // Инициализация переменных состояния
        let current_path = RefCell::new(initial_path.clone());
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

        let name_column = ColumnViewColumn::new(Some("Имя"), Some(name_factory.clone()));
        name_column.set_expand(true);
        column_view.append_column(&name_column);

        let scrolled = ScrolledWindow::new();
        scrolled.set_child(Some(&column_view));
        scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        scrolled.set_vexpand(true);

        container.append(&header_box);
        container.append(&path_box);
        container.append(&scrolled);
        
        let panel = Rc::new(Self {
            container,
            current_path,
            path_entry,
            column_view,
            store,
            selection_model: selection_model.clone(),
            show_hidden: Cell::new(show_hidden),
            hidden_button: hidden_button.clone(),
            volumes_dropdown: volumes_dropdown.clone(),
            volume_monitor: volume_monitor.clone(),
            volumes_store,
            mount_state,
            updating_dropdown: Cell::new(false),
            on_activate_callback: RefCell::new(None),
            on_selection_changed_callback: RefCell::new(None),
            history: RefCell::new(NavigationHistory::new(initial_path.clone())),
            back_button: back_button.clone(),
            forward_button: forward_button.clone(),
            button_factory,
            list_factory,
            name_factory,
        });

        // Инициализация и обработчики томов
        Self::install_volume_actions(&panel);
        Self::setup_volume_handlers(&panel);
        panel.update_volumes();

        // Первоначальная загрузка директории
        refresh_directory(&panel.store, &initial_path, show_hidden);

        Self::connect_factories(&panel);
        Self::connect_handlers(
            &panel,
            &back_button,
            &forward_button,
            &hidden_button,
            show_hidden,
            &bookmarks_button,
            &bookmarks_popover,
            &bookmarks_list,
        );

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
        refresh_directory(&self.store, &path, self.show_hidden.get());
    }

    /// Установить видимость скрытых файлов (идемпотентно)
    pub fn set_hidden_files_state(&self, show: bool) {
        if self.show_hidden.get() == show {
            return;
        }
        self.show_hidden.set(show);

        if show {
            self.hidden_button.set_icon_name("view-reveal-symbolic");
            self.hidden_button.add_css_class("suggested-action");
        } else {
            self.hidden_button.set_icon_name("view-conceal-symbolic");
            self.hidden_button.remove_css_class("suggested-action");
        }

        let current_path_ref = self.current_path.borrow();
        refresh_directory(&self.store, &current_path_ref, show);
    }

    pub fn toggle_hidden_files(&self) {
        self.set_hidden_files_state(!self.show_hidden.get());
    }

    pub fn get_selected_file(&self) -> Option<PathBuf> {
        let selected_files = self.get_selected_files();
        selected_files.into_iter().next()
    }

    /// Пути выделенных элементов.
    ///
    /// Путь берётся из модели, а не собирается из отображаемого имени, поэтому
    /// проверка существования здесь больше не нужна: модель перечитывается на
    /// каждой навигации и после каждой операции, а битые ссылки — законный
    /// объект для удаления и копирования.
    pub fn get_selected_files(&self) -> Vec<PathBuf> {
        let mut selected_files = Vec::new();
        let selection = self.selection_model.selection();

        for i in 0..self.store.n_items() {
            if !selection.contains(i) {
                continue;
            }
            let Some(entry) = self.store.item(i).and_downcast::<FileEntry>() else {
                continue;
            };
            if entry.is_parent() {
                continue;
            }
            selected_files.push(entry.path());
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
        if self.store.n_items() > 0 {
            self.selection_model.select_item(0, false);
        }
    }

    fn update_nav_buttons(&self) {
        let history = self.history.borrow();
        self.back_button.set_sensitive(history.can_go_back());
        self.forward_button.set_sensitive(history.can_go_forward());
    }

    /// Навигация в указанную директорию с добавлением в историю
    pub fn navigate_to(&self, new_path: &Path) {
        if new_path.exists() && new_path.is_dir() {
            self.history.borrow_mut().add(new_path);
            self.navigate_to_path_no_history(new_path);
        }
    }

    /// Навигация назад по истории
    pub fn navigate_back(&self) {
        if let Some(new_path) = self.history.borrow_mut().back() {
            self.navigate_to_path_no_history(&new_path);
        }
    }

    /// Навигация вперёд по истории
    pub fn navigate_forward(&self) {
        if let Some(new_path) = self.history.borrow_mut().forward() {
            self.navigate_to_path_no_history(&new_path);
        }
    }

    /// Обновить путь, отображение и кнопки навигации (без записи в историю)
    fn navigate_to_path_no_history(&self, new_path: &Path) {
        *self.current_path.borrow_mut() = new_path.to_path_buf();
        let safe_path = utils::format_path_for_display(new_path);
        self.path_entry.set_text(&safe_path);
        refresh_directory(&self.store, new_path, self.show_hidden.get());
        self.update_nav_buttons();
    }

    /// Навигация в домашнюю папку при размонтировании тома
    pub fn navigate_home_if_in_unmounted_path(&self, unmounted_path: &Path) {
        let current = self.current_path.borrow().clone();
        if current.starts_with(unmounted_path) {
            let home_path = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home"));
            self.navigate_to_path_no_history(&home_path);
            info!("Navigated to home directory after volume unmount");
        }
    }
}
