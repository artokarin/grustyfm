//! Список томов в панели: модель, отрисовка строк, монтирование и извлечение.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{AlertDialog, Box, Button, Image, Label, Orientation, Spinner};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use tracing::{error, info, warn};

use super::mount_state::MountState;
use super::FilePanel;

/// Виджеты одной строки в dropdown томов (создаются в setup, извлекаются в bind)
pub(super) struct VolumeRowWidgets {
    icon: Image,
    label: Label,
    spinner: Spinner,
    eject_button: Button,
}

impl VolumeRowWidgets {
    pub(super) fn setup() -> Box {
        let main_box = Box::new(Orientation::Horizontal, 8);
        main_box.set_hexpand(true);

        let icon = Image::new();
        icon.set_pixel_size(16);

        let label = Label::new(None);
        label.set_halign(gtk::Align::Start);
        label.set_hexpand(true);

        // Имя действия здесь не задаём: без параметра GTK отказывается его
        // активировать («parameter type s, target type NULL»), клик уходит в
        // строку списка, та выбирается — и том тут же монтируется обратно.
        // Имя ставится в bind, уже вместе с целью.
        let eject_button = Button::new();
        eject_button.set_has_frame(false);
        eject_button.add_css_class("flat");
        eject_button.set_visible(false);
        eject_button.set_child(Some(&Image::from_icon_name("media-eject-symbolic")));

        let spinner = Spinner::new();
        spinner.set_visible(false);

        main_box.append(&icon);
        main_box.append(&label);
        main_box.append(&spinner);
        main_box.append(&eject_button);

        main_box
    }

    pub(super) fn from_box(main_box: &Box) -> Option<Self> {
        let child1 = main_box.first_child();
        let icon = child1.as_ref()?.downcast_ref::<Image>()?.clone();

        let child2 = child1?.next_sibling();
        let label = child2.as_ref()?.downcast_ref::<Label>()?.clone();

        let child3 = child2?.next_sibling();
        let spinner = child3.as_ref()?.downcast_ref::<Spinner>()?.clone();

        let child4 = child3?.next_sibling();
        let eject_button = child4.as_ref()?.downcast_ref::<Button>()?.clone();

        Some(Self { icon, label, spinner, eject_button })
    }
}

mod imp {
    use super::*;

    /// Поля неизменяемы после создания, поэтому `OnceCell`, а не `RefCell`.
    #[derive(Default)]
    pub struct VolumeItem {
        pub name: OnceCell<String>,
        pub mount: OnceCell<Option<gio::Mount>>,
        pub volume: OnceCell<Option<gio::Volume>>,
        pub uri: OnceCell<Option<String>>,
        pub can_unmount: Cell<bool>,
        pub can_eject: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for VolumeItem {
        const NAME: &'static str = "GrustyFmVolumeItem";
        type Type = super::VolumeItem;
    }

    impl ObjectImpl for VolumeItem {}
}

glib::wrapper! {
    /// Том в выпадающем списке.
    ///
    /// GObject, чтобы лежать прямо в `gio::ListStore`: раньше рядом со списком
    /// имён жил параллельный `Vec<VolumeItem>`, и строка находила свои данные
    /// по позиции в нём.
    pub struct VolumeItem(ObjectSubclass<imp::VolumeItem>);
}

impl VolumeItem {
    fn new_from_mount(mount: &gio::Mount) -> Self {
        let root = mount.default_location();
        let volume = mount.volume();

        let can_eject = mount.can_eject() || volume.as_ref().is_some_and(|v| v.can_eject());
        let can_unmount = mount.can_unmount() && !can_eject;

        Self::build(
            mount.name().to_string(),
            Some(mount.clone()),
            volume,
            Some(root.uri().to_string()),
            can_unmount,
            can_eject,
        )
    }

    fn new_from_volume(volume: &gio::Volume) -> Self {
        Self::build(
            volume.name().to_string(),
            None,
            Some(volume.clone()),
            None,
            false,
            volume.can_eject(),
        )
    }

    fn new_system(name: String, path: PathBuf) -> Self {
        let uri = Some(gio::File::for_path(&path).uri().to_string());
        Self::build(name, None, None, uri, false, false)
    }

    fn build(
        name: String,
        mount: Option<gio::Mount>,
        volume: Option<gio::Volume>,
        uri: Option<String>,
        can_unmount: bool,
        can_eject: bool,
    ) -> Self {
        let object: Self = glib::Object::new();
        let imp = object.imp();

        imp.name.set(name).expect("объект только что создан");
        imp.mount.set(mount).expect("объект только что создан");
        imp.volume.set(volume).expect("объект только что создан");
        imp.uri.set(uri).expect("объект только что создан");
        imp.can_unmount.set(can_unmount);
        imp.can_eject.set(can_eject);

        object
    }

    pub(super) fn name(&self) -> String {
        self.imp().name.get().cloned().unwrap_or_default()
    }

    fn mount(&self) -> Option<gio::Mount> {
        self.imp().mount.get().cloned().flatten()
    }

    fn volume(&self) -> Option<gio::Volume> {
        self.imp().volume.get().cloned().flatten()
    }

    fn uri(&self) -> Option<String> {
        self.imp().uri.get().cloned().flatten()
    }

    fn can_unmount(&self) -> bool {
        self.imp().can_unmount.get()
    }

    fn can_eject(&self) -> bool {
        self.imp().can_eject.get()
    }
}

impl FilePanel {
    /// Действие извлечения тома, общее для всех строк списка.
    ///
    /// Кнопка в строке передаёт имя тома параметром, поэтому подключать сигнал
    /// на каждую привязку строки больше не нужно.
    pub(super) fn install_volume_actions(&self) {
        let group = gio::SimpleActionGroup::new();
        let eject = gio::SimpleAction::new("eject", Some(glib::VariantTy::STRING));

        eject.connect_activate(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, parameter| {
                let Some(name) = parameter.and_then(|value| value.str()) else {
                    return;
                };
                let Some(volume_item) = panel.find_volume(name) else {
                    warn!(volume = %name, "Том исчез из списка до извлечения");
                    return;
                };
                panel.eject_volume(&volume_item);
            }
        ));

        group.add_action(&eject);
        self.insert_action_group("volumes", Some(&group));
    }

    /// Ищет том в модели по имени.
    fn find_volume(&self, name: &str) -> Option<VolumeItem> {
        let store = self.imp().volumes_store();
        (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<VolumeItem>())
            .find(|item| item.name() == name)
    }

    /// Заставляет строки списка перерисоваться под изменившееся состояние
    /// монтирования: сами элементы модели при этом не меняются.
    ///
    /// `items_changed` выглядит для модели выбора как полная замена списка,
    /// поэтому вызов закрыт флагом — иначе он читается как выбор пользователя.
    fn refresh_volume_rows(&self) {
        let imp = self.imp();
        let was_updating = imp.updating_dropdown.replace(true);
        let count = imp.volumes_store().n_items();
        imp.volumes_store().items_changed(0, count, count);
        imp.updating_dropdown.set(was_updating);
    }

    /// Позиция тома с заданным именем в модели.
    fn index_of_volume(&self, name: &str) -> Option<u32> {
        let store = self.imp().volumes_store();
        (0..store.n_items()).find(|&i| {
            store
                .item(i)
                .and_downcast::<VolumeItem>()
                .is_some_and(|item| item.name() == name)
        })
    }

    pub(super) fn setup_volume_handlers(&self) {
        let imp = self.imp();

        // Обработчик выбора тома
        imp.volumes_dropdown
            .connect_selected_item_notify(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |dropdown| {
                    // Проверяем, не обновляем ли мы DropDown программно
                    if panel.imp().updating_dropdown.get() {
                        return;
                    }

                    let Some(volume_item) = dropdown.selected_item().and_downcast::<VolumeItem>()
                    else {
                        return;
                    };

                    if let Some(mount) = volume_item.mount() {
                        // Том уже смонтирован, переходим к нему с добавлением в историю.
                        // path() пуст у томов без локального пути (сетевые, MTP) — туда не идём.
                        match mount.default_location().path() {
                            Some(mount_path) => panel.navigate_to(&mount_path),
                            None => warn!(
                                volume = %volume_item.name(),
                                "У тома нет локального пути, переход невозможен"
                            ),
                        }
                    } else if let Some(volume) = volume_item.volume() {
                        panel.start_mounting(dropdown, &volume, &volume_item.name());
                    } else if let Some(uri) = volume_item.uri() {
                        // Системная папка, переходим к ней с добавлением в историю
                        if let Some(path) = gio::File::for_uri(&uri).path() {
                            panel.navigate_to(&path);
                        }
                    }
                }
            ));

        // Обработчик mount_added
        imp.volume_monitor().connect_mount_added(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_monitor, mount| {
                let mount_name = mount.name().to_string();
                panel.update_volumes();

                let is_our = panel.imp().mount_state.borrow().is_our_mount(&mount_name);
                if is_our {
                    panel
                        .imp()
                        .mount_state
                        .borrow_mut()
                        .finish_mounting(&mount_name);

                    if let Some(index) = panel.index_of_volume(&mount_name) {
                        let imp = panel.imp();
                        imp.updating_dropdown.set(true);
                        imp.volumes_dropdown.set_selected(index);
                        imp.updating_dropdown.set(false);
                    }
                }

                panel.refresh_volume_rows();
            }
        ));

        // Обработчик mount_removed
        imp.volume_monitor().connect_mount_removed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_monitor, mount| {
                if let Some(mount_path) = mount.default_location().path() {
                    panel.navigate_home_if_in_unmounted_path(&mount_path);
                }
                panel.update_volumes();
            }
        ));

        // Обработчик volume_added
        imp.volume_monitor().connect_volume_added(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_monitor, _volume| panel.update_volumes()
        ));

        // Обработчик volume_removed
        imp.volume_monitor().connect_volume_removed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_monitor, _volume| panel.update_volumes()
        ));
    }

    /// Монтирует том и переходит в него по завершении.
    fn start_mounting(&self, dropdown: &gtk::DropDown, volume: &gio::Volume, volume_name: &str) {
        let imp = self.imp();

        if imp.mount_state.borrow().is_mounting(volume_name) {
            return; // Том уже монтируется
        }
        imp.mount_state.borrow_mut().start_mounting(volume_name);

        // Обновляем интерфейс чтобы показать спиннер
        let current_selected = dropdown.selected();
        self.refresh_volume_rows();

        // Принудительно обновляем кнопку DropDown
        imp.updating_dropdown.set(true);
        dropdown.set_selected(gtk::INVALID_LIST_POSITION);
        dropdown.set_selected(current_selected);
        imp.updating_dropdown.set(false);

        let panel = self.clone();
        let dropdown = dropdown.clone();
        let volume = volume.clone();
        let volume_name = volume_name.to_owned();

        glib::spawn_future_local(async move {
            let result = volume
                .mount_future(gio::MountMountFlags::NONE, None::<&gio::MountOperation>)
                .await;

            panel
                .imp()
                .mount_state
                .borrow_mut()
                .finish_mounting(&volume_name);
            panel.refresh_volume_rows();

            match result {
                Ok(()) => {
                    if let Some(mount) = volume.get_mount() {
                        match mount.default_location().path() {
                            Some(mount_path) => panel.navigate_to(&mount_path),
                            None => warn!(
                                volume = %volume_name,
                                "Том смонтирован, но не имеет локального пути"
                            ),
                        }
                    }
                }
                Err(error) => {
                    // Обновляем кнопку DropDown
                    glib::idle_add_local_once(glib::clone!(
                        #[weak]
                        panel,
                        #[weak]
                        dropdown,
                        move || {
                            let imp = panel.imp();
                            imp.updating_dropdown.set(true);
                            let current = dropdown.selected();
                            dropdown.set_selected(gtk::INVALID_LIST_POSITION);
                            dropdown.set_selected(current);
                            imp.updating_dropdown.set(false);
                        }
                    ));

                    let dialog = AlertDialog::builder()
                        .message(format!("Не удалось смонтировать том \"{}\"", volume_name))
                        .detail(format!("Ошибка: {}", error))
                        .buttons(vec!["OK"])
                        .default_button(0)
                        .build();

                    let window = panel.root().and_downcast::<gtk::Window>();
                    let _ = dialog.choose_future(window.as_ref()).await;
                }
            }
        });
    }

    /// Перестраивает список томов.
    ///
    /// Замена содержимого сдвигает индексы (смонтированный том встаёт в список
    /// между другими), из-за чего выбор в DropDown съезжал на соседний том, а
    /// обработчик выбора принимал это за действие пользователя и уходил в чужой
    /// том. Поэтому перестройка закрыта флагом, а выбор восстанавливается по
    /// имени, а не по позиции.
    pub(super) fn update_volumes(&self) {
        let imp = self.imp();

        let selected_name = imp
            .volumes_dropdown
            .selected_item()
            .and_downcast::<VolumeItem>()
            .map(|item| item.name());

        let was_updating = imp.updating_dropdown.replace(true);

        let volumes = Self::collect_volumes(imp.volume_monitor());
        let store = imp.volumes_store();
        store.splice(0, store.n_items(), &volumes);

        if let Some(index) = selected_name.and_then(|name| self.index_of_volume(&name)) {
            imp.volumes_dropdown.set_selected(index);
        }

        imp.updating_dropdown.set(was_updating);
    }

    /// Собирает список томов.
    ///
    /// Позиция привязана к самому устройству, а не к состоянию монтирования:
    /// раньше тома лежали двумя группами — сначала смонтированные, потом
    /// остальные, — и строка прыгала из второй группы в первую, стоило том
    /// смонтировать. Теперь порядок задаёт `volumes()`, а монтирование меняет
    /// только содержимое строки.
    fn collect_volumes(volume_monitor: &gio::VolumeMonitor) -> Vec<VolumeItem> {
        let mut volumes = Vec::new();

        // Добавляем системные места
        volumes.push(VolumeItem::new_system("Домашняя папка".to_string(), dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home"))));
        volumes.push(VolumeItem::new_system("Корень файловой системы".to_string(), PathBuf::from("/")));

        let mut listed_roots = HashSet::new();

        for volume in volume_monitor.volumes() {
            match volume.get_mount() {
                Some(mount) => {
                    if Self::is_system_mount(&mount) {
                        continue;
                    }
                    listed_roots.insert(mount.default_location().uri().to_string());
                    volumes.push(VolumeItem::new_from_mount(&mount));
                }
                None => {
                    if Self::is_listable_volume(&volume) {
                        volumes.push(VolumeItem::new_from_volume(&volume));
                    }
                }
            }
        }

        // Монтирования без собственного тома: сетевые шары, FUSE (rclone).
        // Их не к чему привязать, поэтому они идут следом и по своей природе
        // появляются и исчезают вместе с монтированием.
        for mount in volume_monitor.mounts() {
            if Self::is_system_mount(&mount) {
                continue;
            }
            if !listed_roots.insert(mount.default_location().uri().to_string()) {
                continue; // уже добавлен через свой том
            }
            volumes.push(VolumeItem::new_from_mount(&mount));
        }

        volumes
    }

    /// Служебные точки монтирования, которым в списке не место.
    fn is_system_mount(mount: &gio::Mount) -> bool {
        let Some(path) = mount.default_location().path() else {
            return false;
        };
        let path_str = path.to_string_lossy();

        // Системные файловые системы. Монты внутри /home не трогаем —
        // это могут быть пользовательские.
        if path_str.starts_with("/proc")
            || path_str.starts_with("/sys")
            || path_str.starts_with("/dev")
            || path_str.starts_with("/run")
            || path_str.starts_with("/tmp")
            || path_str == "/"
        {
            return true;
        }

        // Домашняя директория уже есть отдельным пунктом
        path_str == dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home")).to_string_lossy()
    }

    /// Стоит ли показывать несмонтированный том.
    fn is_listable_volume(volume: &gio::Volume) -> bool {
        match volume.uuid() {
            Some(uuid) => !uuid.is_empty(),
            None => {
                let name = volume.name().to_string();
                !name.is_empty() && !name.starts_with("System") && !name.starts_with('/')
            }
        }
    }

    /// Общий bind для строки тома: иконка, название, спиннер
    pub(super) fn bind_volume_common(
        w: &VolumeRowWidgets,
        volume_item: &VolumeItem,
        mount_state: &RefCell<MountState>,
    ) {
        w.icon.set_icon_name(Some(Self::get_volume_icon(volume_item)));
        w.label.set_text(&volume_item.name());

        let is_mounting = mount_state.borrow().is_mounting(&volume_item.name());
        w.spinner.set_visible(is_mounting);
        if is_mounting { w.spinner.start(); } else { w.spinner.stop(); }
    }

    /// Настроить кнопку eject/unmount (только для list_factory).
    ///
    /// Никаких подключений сигналов: кнопка привязана к действию
    /// `volumes.eject`, здесь задаётся только его параметр и вид строки.
    pub(super) fn bind_eject_button(w: &VolumeRowWidgets, volume_item: &VolumeItem) {
        let is_mounting = w.spinner.is_visible();
        let show = !is_mounting
            && volume_item.mount().is_some()
            && (volume_item.can_unmount() || volume_item.can_eject());

        if !show {
            // Строки переиспользуются, поэтому действие снимаем явно: иначе
            // скрытая кнопка сохранила бы цель от предыдущего тома.
            w.eject_button.set_action_name(None);
            w.eject_button.set_visible(false);
            return;
        }

        let tooltip = if volume_item.can_eject() { "Извлечь" } else { "Размонтировать" };
        w.eject_button.set_tooltip_text(Some(tooltip));
        // Порядок важен: цель до имени, иначе GTK проверит типы на пустой цели
        w.eject_button.set_action_target_value(Some(&volume_item.name().to_variant()));
        w.eject_button.set_action_name(Some("volumes.eject"));
        w.eject_button.set_visible(true);
    }

    /// Извлекает или размонтирует том.
    ///
    /// Панель, стоящая внутри точки монтирования, держит её занятой, поэтому
    /// перед отключением уходим в домашний каталог. Вторая панель этого не
    /// знает — если занята она, останется диалог принудительного отключения.
    fn eject_volume(&self, volume_item: &VolumeItem) {
        let Some(mount) = volume_item.mount() else {
            return;
        };
        let volume_name = volume_item.name();
        let can_eject = volume_item.can_eject();

        if let Some(mount_path) = mount.default_location().path() {
            self.navigate_home_if_in_unmounted_path(&mount_path);
        }

        let panel = self.clone();

        glib::spawn_future_local(async move {
            let result = Self::eject_or_unmount(&mount, can_eject, gio::MountUnmountFlags::NONE).await;
            match result {
                Ok(()) => {
                    info!(volume = %volume_name, "Volume ejected/unmounted successfully");
                }
                Err(error) => {
                    let error_msg = error.to_string();
                    if error_msg.contains("заняты") || error_msg.contains("busy") || error_msg.contains("занят") {
                        panel.show_force_eject_dialog(&mount, &volume_name, can_eject);
                    } else {
                        error!(volume = %volume_name, error = %error, "Failed to eject/unmount volume");
                    }
                }
            }
        });
    }

    async fn eject_or_unmount(mount: &gio::Mount, can_eject: bool, flags: gio::MountUnmountFlags) -> Result<(), glib::Error> {
        if can_eject {
            mount.eject_with_operation_future(flags, None::<&gio::MountOperation>).await
        } else {
            mount.unmount_with_operation_future(flags, None::<&gio::MountOperation>).await
        }
    }

    fn show_force_eject_dialog(&self, mount: &gio::Mount, volume_name: &str, can_eject: bool) {
        let dialog = AlertDialog::builder()
            .message(format!("Том \"{}\" используется приложениями", volume_name))
            .detail("Вы хотите принудительно отключить его?")
            .buttons(vec!["Отмена", "Принудительно отключить"])
            .cancel_button(0)
            .default_button(0)
            .build();

        let mount = mount.clone();
        let volume_name = volume_name.to_owned();
        let window = self.root().and_downcast::<gtk::Window>();

        glib::spawn_future_local(async move {
            if let Ok(1) = dialog.choose_future(window.as_ref()).await {
                match Self::eject_or_unmount(&mount, can_eject, gio::MountUnmountFlags::FORCE).await {
                    Ok(()) => info!(volume = %volume_name, "Volume force ejected/unmounted"),
                    Err(e) => error!(volume = %volume_name, error = %e, "Failed to force eject/unmount volume"),
                }
            }
        });
    }

    fn get_volume_icon(volume_item: &VolumeItem) -> &'static str {
        if let Some(mount) = volume_item.mount() {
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
        } else if let Some(volume) = volume_item.volume() {
            // Несмонтированные тома
            if volume.can_eject() {
                "drive-removable-media-symbolic"
            } else {
                "drive-harddisk-symbolic"
            }
        } else {
            // Системные места
            let name = volume_item.name();
            if name.contains("Домашняя") {
                "user-home-symbolic"
            } else if name.contains("Корень") {
                "drive-harddisk-system-symbolic"
            } else {
                "folder-symbolic"
            }
        }
    }
}
