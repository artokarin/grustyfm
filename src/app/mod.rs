pub(crate) mod helpers;
pub(crate) mod dialogs;
pub(crate) mod file_view_edit;
pub(crate) mod replace_dialog;
pub(crate) mod checksum;
pub(crate) mod create_rename;
pub(crate) mod delete_ops;
pub(crate) mod move_ops;
pub(crate) mod copy_ops;
pub(crate) mod preferences;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, gio, Application, ApplicationWindow, EventControllerKey};
use libadwaita::Toast;
use std::path::{Path, PathBuf};

use crate::file_panel::FilePanel;
use crate::utils;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum PanelSide {
    #[default]
    Left,
    Right,
}

mod imp {
    use super::*;
    use gtk::subclass::prelude::*;
    use gtk::TemplateChild;
    use libadwaita::ToastOverlay;
    use std::cell::Cell;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(file = "src/app/app_window.blp")]
    pub struct AppWindow {
        #[template_child]
        pub left_panel: TemplateChild<FilePanel>,
        #[template_child]
        pub right_panel: TemplateChild<FilePanel>,
        #[template_child]
        pub toast_overlay: TemplateChild<ToastOverlay>,
        #[template_child]
        pub rename_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub view_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub copy_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub move_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub new_folder_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub delete_button: TemplateChild<gtk::Button>,

        pub active_panel: Cell<PanelSide>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AppWindow {
        const NAME: &'static str = "GrustyFmAppWindow";
        type Type = super::AppWindow;
        type ParentType = gtk::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            // Тип панели должен быть зарегистрирован до разбора шаблона,
            // иначе GTK не найдёт класс GrustyFmFilePanel
            FilePanel::ensure_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for AppWindow {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup();
        }

        fn dispose(&self) {
            self.dispose_template();
        }
    }

    impl WidgetImpl for AppWindow {}
    impl WindowImpl for AppWindow {}
    impl ApplicationWindowImpl for AppWindow {}
}

glib::wrapper! {
    pub struct AppWindow(ObjectSubclass<imp::AppWindow>)
        @extends gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl AppWindow {
    pub fn new(app: &Application, settings: &gio::Settings) -> Self {
        let window: Self = glib::Object::builder()
            .property("application", app)
            .build();

        window.install_actions(app, settings);
        window.open_home(settings);

        // Только теперь, когда список наполнен: фокус, взятый на пустой модели,
        // никуда не встаёт, и курсор в списке не появляется
        let imp = window.imp();
        imp.left_panel.grab_focus();
        window.update_button_states(&imp.left_panel);

        window
    }

    /// Разводка сигналов. Вызывается из `constructed`, когда виджеты шаблона
    /// уже созданы, но настройки приложения ещё недоступны.
    fn setup(&self) {
        let imp = self.imp();

        imp.rename_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.handle_rename()
        ));
        imp.view_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.handle_view()
        ));
        imp.edit_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.handle_edit()
        ));
        imp.copy_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.handle_copy()
        ));
        imp.move_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.handle_move()
        ));
        imp.new_folder_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.handle_create_dir()
        ));
        imp.delete_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.handle_delete()
        ));

        // Горячие клавиши перехватываются до того, как их увидят виджеты
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        key_controller.connect_key_pressed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_controller, key, _code, state| {
                match key {
                    gdk::Key::h if state.contains(gdk::ModifierType::CONTROL_MASK) => {
                        window.toggle_hidden_files()
                    }
                    gdk::Key::F2 => window.handle_rename(),
                    gdk::Key::F3 => window.handle_view(),
                    gdk::Key::F4 => window.handle_edit(),
                    gdk::Key::F5 => window.handle_copy(),
                    gdk::Key::F6 => window.handle_move(),
                    gdk::Key::F7 => window.handle_create_dir(),
                    gdk::Key::F8 => window.handle_delete(),
                    gdk::Key::Tab => window.handle_tab(),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        ));
        self.add_controller(key_controller);

        // Переключение активной панели по действию пользователя
        imp.left_panel.set_on_activate_callback(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || window.activate_panel(PanelSide::Left)
        ));
        imp.right_panel.set_on_activate_callback(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || window.activate_panel(PanelSide::Right)
        ));

        // Состояние кнопок при изменении выделения
        imp.left_panel.set_on_selection_changed_callback(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || {
                if window.imp().active_panel.get() == PanelSide::Left {
                    window.update_button_states(&window.imp().left_panel);
                }
            }
        ));
        imp.right_panel.set_on_selection_changed_callback(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || {
                if window.imp().active_panel.get() == PanelSide::Right {
                    window.update_button_states(&window.imp().right_panel);
                }
            }
        ));

    }

    /// Действия меню. Живут на уровне приложения, поэтому подключаются снаружи
    /// `constructed` — там ещё нет ни `Application`, ни настроек.
    fn install_actions(&self, app: &Application, settings: &gio::Settings) {
        let about = gio::ActionEntry::builder("about")
            .activate(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_app: &Application, _, _| {
                    Self::show_about_dialog(window.upcast_ref::<ApplicationWindow>());
                }
            ))
            .build();

        let shortcuts = gio::ActionEntry::builder("shortcuts")
            .activate(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_app: &Application, _, _| {
                    Self::show_shortcuts_window(window.upcast_ref::<ApplicationWindow>());
                }
            ))
            .build();

        let preferences = gio::ActionEntry::builder("preferences")
            .activate(glib::clone!(
                #[weak(rename_to = window)]
                self,
                #[strong]
                settings,
                move |_app: &Application, _, _| {
                    Self::show_preferences_dialog(
                        window.upcast_ref::<ApplicationWindow>(),
                        &settings,
                    );
                }
            ))
            .build();

        app.add_action_entries([about, shortcuts, preferences]);
    }

    /// Открывает домашний каталог в обеих панелях и следит за настройкой
    /// показа скрытых файлов.
    fn open_home(&self, settings: &gio::Settings) {
        let show_hidden = settings.boolean("show-hidden-files");
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));

        let imp = self.imp();
        imp.left_panel.initialize(home.clone(), show_hidden);
        imp.right_panel.initialize(home, show_hidden);

        settings.connect_changed(
            Some("show-hidden-files"),
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |settings, _key| {
                    let show = settings.boolean("show-hidden-files");
                    let imp = window.imp();
                    imp.left_panel.set_hidden_files_state(show);
                    imp.right_panel.set_hidden_files_state(show);
                }
            ),
        );
    }

    pub fn toggle_hidden_files(&self) {
        self.active_panel().toggle_hidden_files();
    }

    /// Активная панель
    fn active_panel(&self) -> FilePanel {
        let imp = self.imp();
        match imp.active_panel.get() {
            PanelSide::Left => imp.left_panel.get(),
            PanelSide::Right => imp.right_panel.get(),
        }
    }

    /// Возвращает (активную, целевую) панели
    fn panels(&self) -> (FilePanel, FilePanel) {
        let imp = self.imp();
        match imp.active_panel.get() {
            PanelSide::Left => (imp.left_panel.get(), imp.right_panel.get()),
            PanelSide::Right => (imp.right_panel.get(), imp.left_panel.get()),
        }
    }

    /// Показать toast-уведомление
    fn show_toast(&self, message: &str) {
        self.imp().toast_overlay.add_toast(Toast::new(message));
    }

    fn handle_view(&self) {
        let panel = self.active_panel();
        if let Some(selected_file) = panel.get_selected_file() {
            if selected_file.is_file() {
                Self::view_file(self.upcast_ref::<ApplicationWindow>(), &selected_file);
            } else if selected_file.is_dir() {
                self.show_toast("Невозможно просмотреть папку");
            }
        }
    }

    fn handle_edit(&self) {
        let panel = self.active_panel();
        if let Some(selected_file) = panel.get_selected_file() {
            if selected_file.is_file() {
                Self::edit_file(&selected_file);
            } else if selected_file.is_dir() {
                self.show_toast("Невозможно редактировать папку");
            }
        }
    }

    /// Отсекает перенос, который ничего не даёт или разрушает данные.
    ///
    /// Проверка живёт здесь, а не на кнопках: F5/F6 приходят от контроллера
    /// клавиш прямо сюда, мимо кнопок, так что гашение кнопок ничего бы
    /// не гарантировало.
    fn transfer_allowed(&self, sources: &[PathBuf], target_dir: &Path) -> bool {
        match utils::transfer_block_reason(sources, target_dir) {
            Some(reason) => {
                self.show_toast(reason);
                false
            }
            None => true,
        }
    }

    fn handle_copy(&self) {
        let (active, target) = self.panels();
        let selected_files = active.get_selected_files();
        if !selected_files.is_empty() {
            let target_path = target.current_path();
            if !self.transfer_allowed(&selected_files, &target_path) {
                return;
            }
            Self::show_copy_dialog_multiple(
                self.upcast_ref::<ApplicationWindow>(),
                &selected_files,
                &target_path,
                &target,
            );
        }
    }

    fn handle_move(&self) {
        let (active, target) = self.panels();
        let selected_files = active.get_selected_files();
        if !selected_files.is_empty() {
            let target_path = target.current_path();
            if !self.transfer_allowed(&selected_files, &target_path) {
                return;
            }
            Self::move_files_multiple(&selected_files, &target_path, &active, &target);
        }
    }

    fn handle_rename(&self) {
        let panel = self.active_panel();
        if let Some(selected_file) = panel.get_selected_file() {
            Self::rename_file(
                self.upcast_ref::<ApplicationWindow>(),
                &selected_file,
                &panel,
            );
        }
    }

    fn handle_create_dir(&self) {
        let panel = self.active_panel();
        let current_dir = panel.current_path();
        Self::create_directory(
            self.upcast_ref::<ApplicationWindow>(),
            &current_dir,
            &panel,
        );
    }

    fn handle_delete(&self) {
        let panel = self.active_panel();
        let selected_files = panel.get_selected_files();
        if !selected_files.is_empty() {
            Self::delete_files_multiple(
                self.upcast_ref::<ApplicationWindow>(),
                &selected_files,
                &panel,
                &self.imp().toast_overlay,
            );
        }
    }

    fn handle_tab(&self) {
        let imp = self.imp();
        let (new_side, from, to) = match imp.active_panel.get() {
            PanelSide::Left => (PanelSide::Right, imp.left_panel.get(), imp.right_panel.get()),
            PanelSide::Right => (PanelSide::Left, imp.right_panel.get(), imp.left_panel.get()),
        };
        imp.active_panel.set(new_side);
        from.clear_selection();
        to.select_first_item();
        to.grab_focus();
        self.update_button_states(&to);
    }

    fn activate_panel(&self, side: PanelSide) {
        let imp = self.imp();
        imp.active_panel.set(side);
        let (active, other) = match side {
            PanelSide::Left => (imp.left_panel.get(), imp.right_panel.get()),
            PanelSide::Right => (imp.right_panel.get(), imp.left_panel.get()),
        };
        other.clear_selection();
        self.update_button_states(&active);
    }
}
