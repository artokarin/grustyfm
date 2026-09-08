//! Файловая панель: подкласс `Gtk.Box` с деревом виджетов в
//! [`file_panel.blp`](file_panel.blp).
//!
//! Разделена на подмодули по ответственности:
//! [`bookmarks`] — закладки, [`directory`] — чтение каталога в модель,
//! [`handlers`] — разводка сигналов, [`history`] — история навигации,
//! [`mount_state`] — учёт монтируемых томов, [`volumes`] — список томов.
//! Подмодули дополняют `impl FilePanel` и видят приватные поля через `imp()`.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use std::path::{Path, PathBuf};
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
use volumes::VolumeItem;

mod imp {
    use super::*;
    use gtk::subclass::prelude::*;
    use gtk::{
        Button, ColumnView, DropDown, Entry, ListBox, MenuButton, MultiSelection,
        SignalListItemFactory, TemplateChild,
    };
    use std::cell::{Cell, OnceCell, RefCell};

    use super::mount_state::MountState;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(file = "src/file_panel/file_panel.blp")]
    pub struct FilePanel {
        // --- виджеты из разметки ---
        #[template_child]
        pub volumes_dropdown: TemplateChild<DropDown>,
        #[template_child]
        pub button_factory: TemplateChild<SignalListItemFactory>,
        #[template_child]
        pub list_factory: TemplateChild<SignalListItemFactory>,
        #[template_child]
        pub bookmarks_button: TemplateChild<MenuButton>,
        #[template_child]
        pub bookmarks_list: TemplateChild<ListBox>,
        #[template_child]
        pub hidden_button: TemplateChild<Button>,
        #[template_child]
        pub back_button: TemplateChild<Button>,
        #[template_child]
        pub forward_button: TemplateChild<Button>,
        #[template_child]
        pub path_entry: TemplateChild<Entry>,
        #[template_child]
        pub column_view: TemplateChild<ColumnView>,
        #[template_child]
        pub name_factory: TemplateChild<SignalListItemFactory>,

        // --- модели ---
        // Создаются лениво: у ListStore и VolumeMonitor нет Default, а он нужен
        // для конструирования GObject. Порядок инициализации при этом неважен.
        store: OnceCell<gio::ListStore>,
        volumes_store: OnceCell<gio::ListStore>,
        selection_model: OnceCell<MultiSelection>,
        volume_monitor: OnceCell<gio::VolumeMonitor>,

        // --- состояние ---
        pub current_path: RefCell<PathBuf>,
        pub show_hidden: Cell<bool>,
        // Уже, чем остальные поля: сами типы приватны для file_panel
        pub(in crate::file_panel) history: RefCell<NavigationHistory>,
        pub(in crate::file_panel) mount_state: RefCell<MountState>,
        pub updating_dropdown: Cell<bool>,
        pub on_activate_callback: RefCell<Option<std::boxed::Box<dyn Fn()>>>,
        pub on_selection_changed_callback: RefCell<Option<std::boxed::Box<dyn Fn()>>>,
    }

    impl FilePanel {
        pub(in crate::file_panel) fn store(&self) -> &gio::ListStore {
            self.store.get_or_init(gio::ListStore::new::<FileEntry>)
        }

        pub(in crate::file_panel) fn volumes_store(&self) -> &gio::ListStore {
            self.volumes_store
                .get_or_init(gio::ListStore::new::<VolumeItem>)
        }

        pub(in crate::file_panel) fn selection_model(&self) -> &MultiSelection {
            self.selection_model
                .get_or_init(|| MultiSelection::new(Some(self.store().clone())))
        }

        pub(in crate::file_panel) fn volume_monitor(&self) -> &gio::VolumeMonitor {
            self.volume_monitor.get_or_init(gio::VolumeMonitor::get)
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FilePanel {
        const NAME: &'static str = "GrustyFmFilePanel";
        type Type = super::FilePanel;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for FilePanel {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup();
        }

        fn dispose(&self) {
            // Иначе GTK ругается на неотцепленные дочерние виджеты шаблона
            self.dispose_template();
        }
    }

    impl WidgetImpl for FilePanel {
        /// Фокус панели — это фокус её списка файлов.
        fn grab_focus(&self) -> bool {
            self.column_view.grab_focus()
        }
    }

    impl BoxImpl for FilePanel {}
}

glib::wrapper! {
    pub struct FilePanel(ObjectSubclass<imp::FilePanel>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl FilePanel {
    pub fn new(initial_path: PathBuf, show_hidden: bool) -> Self {
        let panel: Self = glib::Object::new();
        panel.init_state(initial_path, show_hidden);
        panel
    }

    /// Привязка моделей, фабрик и обработчиков. Вызывается из `constructed`,
    /// когда виджеты шаблона уже существуют.
    fn setup(&self) {
        let imp = self.imp();

        imp.column_view.set_model(Some(imp.selection_model()));
        imp.volumes_dropdown.set_model(Some(imp.volumes_store()));

        self.install_volume_actions();
        self.setup_volume_handlers();
        self.update_volumes();

        self.connect_factories();
        self.connect_handlers();
    }

    /// Начальный каталог и режим показа скрытых файлов.
    fn init_state(&self, initial_path: PathBuf, show_hidden: bool) {
        let imp = self.imp();

        imp.show_hidden.set(show_hidden);
        if show_hidden {
            imp.hidden_button.set_icon_name("view-reveal-symbolic");
            imp.hidden_button.add_css_class("suggested-action");
        }

        *imp.current_path.borrow_mut() = initial_path.clone();
        *imp.history.borrow_mut() = NavigationHistory::new(initial_path.clone());
        imp.path_entry
            .set_text(&utils::format_path_for_display(&initial_path));

        refresh_directory(imp.store(), &initial_path, show_hidden);
    }

    pub fn current_path(&self) -> PathBuf {
        self.imp().current_path.borrow().clone()
    }

    pub fn refresh(&self) {
        let imp = self.imp();
        let path = self.current_path();
        refresh_directory(imp.store(), &path, imp.show_hidden.get());
    }

    /// Установить видимость скрытых файлов (идемпотентно)
    pub fn set_hidden_files_state(&self, show: bool) {
        let imp = self.imp();
        if imp.show_hidden.get() == show {
            return;
        }
        imp.show_hidden.set(show);

        if show {
            imp.hidden_button.set_icon_name("view-reveal-symbolic");
            imp.hidden_button.add_css_class("suggested-action");
        } else {
            imp.hidden_button.set_icon_name("view-conceal-symbolic");
            imp.hidden_button.remove_css_class("suggested-action");
        }

        let current_path = imp.current_path.borrow();
        refresh_directory(imp.store(), &current_path, show);
    }

    pub fn toggle_hidden_files(&self) {
        self.set_hidden_files_state(!self.imp().show_hidden.get());
    }

    pub fn get_selected_file(&self) -> Option<PathBuf> {
        self.get_selected_files().into_iter().next()
    }

    /// Пути выделенных элементов.
    ///
    /// Путь берётся из модели, а не собирается из отображаемого имени, поэтому
    /// проверка существования здесь не нужна: модель перечитывается на каждой
    /// навигации и после каждой операции, а битые ссылки — законный объект для
    /// удаления и копирования.
    pub fn get_selected_files(&self) -> Vec<PathBuf> {
        let imp = self.imp();
        let mut selected_files = Vec::new();
        let selection = imp.selection_model().selection();
        let store = imp.store();

        for i in 0..store.n_items() {
            if !selection.contains(i) {
                continue;
            }
            let Some(entry) = store.item(i).and_downcast::<FileEntry>() else {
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
        *self.imp().on_activate_callback.borrow_mut() = Some(std::boxed::Box::new(callback));
    }

    pub fn set_on_selection_changed_callback<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        *self.imp().on_selection_changed_callback.borrow_mut() =
            Some(std::boxed::Box::new(callback));
    }

    /// Оповещает подписчиков о смене выделения.
    ///
    /// Отдельным методом, а не замыканием: там `Ref` из `RefCell` пережил бы
    /// поднятую слабую ссылку на панель, и заимствование не сходилось бы.
    fn notify_selection_changed(&self) {
        let imp = self.imp();
        if let Some(callback) = imp.on_activate_callback.borrow().as_ref() {
            callback();
        }
        if let Some(callback) = imp.on_selection_changed_callback.borrow().as_ref() {
            callback();
        }
    }

    pub fn clear_selection(&self) {
        let imp = self.imp();
        // Временно отключаем callback чтобы избежать двойного заимствования
        let old_callback = imp.on_activate_callback.borrow_mut().take();

        imp.selection_model().unselect_all();

        *imp.on_activate_callback.borrow_mut() = old_callback;
    }

    pub fn select_first_item(&self) {
        let imp = self.imp();
        // Выделяем первый элемент в панели (делает переключение видимым)
        if imp.store().n_items() > 0 {
            imp.selection_model().select_item(0, false);
        }
    }

    fn update_nav_buttons(&self) {
        let imp = self.imp();
        let history = imp.history.borrow();
        imp.back_button.set_sensitive(history.can_go_back());
        imp.forward_button.set_sensitive(history.can_go_forward());
    }

    /// Навигация в указанную директорию с добавлением в историю
    pub fn navigate_to(&self, new_path: &Path) {
        if new_path.exists() && new_path.is_dir() {
            self.imp().history.borrow_mut().add(new_path);
            self.navigate_to_path_no_history(new_path);
        }
    }

    /// Навигация назад по истории
    pub fn navigate_back(&self) {
        let previous = self.imp().history.borrow_mut().back();
        if let Some(new_path) = previous {
            self.navigate_to_path_no_history(&new_path);
        }
    }

    /// Навигация вперёд по истории
    pub fn navigate_forward(&self) {
        let next = self.imp().history.borrow_mut().forward();
        if let Some(new_path) = next {
            self.navigate_to_path_no_history(&new_path);
        }
    }

    /// Обновить путь, отображение и кнопки навигации (без записи в историю)
    fn navigate_to_path_no_history(&self, new_path: &Path) {
        let imp = self.imp();
        *imp.current_path.borrow_mut() = new_path.to_path_buf();
        imp.path_entry
            .set_text(&utils::format_path_for_display(new_path));
        refresh_directory(imp.store(), new_path, imp.show_hidden.get());
        self.update_nav_buttons();
    }

    /// Навигация в домашнюю папку при размонтировании тома
    pub fn navigate_home_if_in_unmounted_path(&self, unmounted_path: &Path) {
        let current = self.current_path();
        if current.starts_with(unmounted_path) {
            let home_path = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home"));
            self.navigate_to_path_no_history(&home_path);
            info!("Navigated to home directory after volume unmount");
        }
    }
}
