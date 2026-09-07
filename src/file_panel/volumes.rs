//! Список томов в панели: модель, отрисовка строк, монтирование и извлечение.

use gtk::prelude::*;
use gtk::{AlertDialog, Box, Button, Image, Label, Orientation, Spinner, StringList};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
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

// Структура для представления тома в dropdown
#[derive(Clone, Debug)]
pub(super) struct VolumeItem {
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
                       volume.as_ref().is_some_and(|v| v.can_eject());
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

impl FilePanel {
    pub(super) fn setup_volume_handlers(panel: &Rc<FilePanel>) {
        // Обработчик выбора тома
        let p = panel.clone();
        panel.volumes_dropdown.connect_selected_item_notify(move |dropdown| {
            // Проверяем, не обновляем ли мы DropDown программно
            if p.updating_dropdown.get() {
                return;
            }

            let selected = dropdown.selected();
            if selected == gtk::INVALID_LIST_POSITION {
                return;
            }
            let volumes_data_ref = p.volumes_data.borrow();
            let volume_item = match volumes_data_ref.get(selected as usize) {
                Some(v) => v.clone(),
                None => return,
            };
            drop(volumes_data_ref);

            if let Some(mount) = volume_item.mount.as_ref() {
                // Том уже смонтирован, переходим к нему с добавлением в историю.
                // path() пуст у томов без локального пути (сетевые, MTP) — туда не идём.
                match mount.default_location().path() {
                    Some(mount_path) => p.navigate_to(&mount_path),
                    None => warn!(
                        volume = %volume_item.name,
                        "У тома нет локального пути, переход невозможен"
                    ),
                }
            } else if let Some(ref volume) = volume_item.volume {
                // Том не смонтирован, начинаем монтирование
                if p.mount_state.borrow().is_mounting(&volume_item.name) {
                    return; // Том уже монтируется
                }

                p.mount_state.borrow_mut().start_mounting(&volume_item.name);

                // Обновляем интерфейс чтобы показать спиннер
                let current_selected = dropdown.selected();
                p.volumes_list.items_changed(0, p.volumes_list.n_items(), p.volumes_list.n_items());

                // Принудительно обновляем кнопку DropDown
                p.updating_dropdown.set(true);
                dropdown.set_selected(gtk::INVALID_LIST_POSITION);
                dropdown.set_selected(current_selected);
                p.updating_dropdown.set(false);

                let volume_for_mount = volume.clone();
                let volume_name = volume_item.name.clone();
                let p2 = p.clone();
                let dropdown_for_async = dropdown.clone();

                glib::spawn_future_local(async move {
                    match volume_for_mount.mount_future(gio::MountMountFlags::NONE, None::<&gio::MountOperation>).await {
                        Ok(()) => {
                            p2.mount_state.borrow_mut().finish_mounting(&volume_name);
                            p2.volumes_list.items_changed(0, p2.volumes_list.n_items(), p2.volumes_list.n_items());

                            if let Some(mount) = volume_for_mount.get_mount() {
                                match mount.default_location().path() {
                                    Some(mount_path) => p2.navigate_to(&mount_path),
                                    None => warn!(
                                        volume = %volume_name,
                                        "Том смонтирован, но не имеет локального пути"
                                    ),
                                }
                            }
                        }
                        Err(error) => {
                            p2.mount_state.borrow_mut().finish_mounting(&volume_name);
                            p2.volumes_list.items_changed(0, p2.volumes_list.n_items(), p2.volumes_list.n_items());

                            // Обновляем кнопку DropDown
                            let p3 = p2.clone();
                            let dropdown_clone = dropdown_for_async.clone();
                            glib::idle_add_local_once(move || {
                                p3.updating_dropdown.set(true);
                                let current = dropdown_clone.selected();
                                dropdown_clone.set_selected(gtk::INVALID_LIST_POSITION);
                                dropdown_clone.set_selected(current);
                                p3.updating_dropdown.set(false);
                            });

                            // Показываем диалог с ошибкой монтирования
                            let dialog = AlertDialog::builder()
                                .message(format!("Не удалось смонтировать том \"{}\"", volume_name))
                                .detail(format!("Ошибка: {}", error))
                                .buttons(vec!["OK"])
                                .default_button(0)
                                .build();

                            if let Some(window) = dropdown_for_async.root().and_then(|w| w.downcast::<gtk::Window>().ok()) {
                                glib::spawn_future_local(async move {
                                    let _ = dialog.choose_future(Some(&window)).await;
                                });
                            } else {
                                glib::spawn_future_local(async move {
                                    let _ = dialog.choose_future(None::<&gtk::Window>).await;
                                });
                            }
                        }
                    }
                });
            } else if let Some(ref uri) = volume_item.uri {
                // Системная папка, переходим к ней с добавлением в историю
                if let Some(path) = gio::File::for_uri(uri).path() {
                    p.navigate_to(&path);
                }
            }
        });

        // Обработчик mount_added
        let p = panel.clone();
        panel.volume_monitor.connect_mount_added(move |monitor, mount| {
            let mount_name = mount.name().to_string();
            Self::update_volumes_static(monitor, &p.volumes_list, &p.volumes_data);

            let is_our = p.mount_state.borrow().is_our_mount(&mount_name);
            if is_our {
                p.mount_state.borrow_mut().finish_mounting(&mount_name);

                let volumes_data_ref = p.volumes_data.borrow();
                let new_index = volumes_data_ref.iter().position(|v| v.name == mount_name);
                drop(volumes_data_ref);

                if let Some(index) = new_index {
                    p.updating_dropdown.set(true);
                    p.volumes_dropdown.set_selected(index as u32);
                    p.updating_dropdown.set(false);
                }
            }

            p.volumes_list.items_changed(0, p.volumes_list.n_items(), p.volumes_list.n_items());
        });

        // Обработчик mount_removed
        let p = panel.clone();
        panel.volume_monitor.connect_mount_removed(move |monitor, mount| {
            if let Some(mount_path) = mount.default_location().path() {
                p.navigate_home_if_in_unmounted_path(&mount_path);
            }
            Self::update_volumes_static(monitor, &p.volumes_list, &p.volumes_data);
        });

        // Обработчик volume_added
        let p = panel.clone();
        panel.volume_monitor.connect_volume_added(move |monitor, _volume| {
            Self::update_volumes_static(monitor, &p.volumes_list, &p.volumes_data);
        });

        // Обработчик volume_removed
        let p = panel.clone();
        panel.volume_monitor.connect_volume_removed(move |monitor, _volume| {
            Self::update_volumes_static(monitor, &p.volumes_list, &p.volumes_data);
        });
    }

    pub(super) fn update_volumes(&self) {
        Self::update_volumes_static(&self.volume_monitor, &self.volumes_list, &self.volumes_data);
    }

    fn update_volumes_static(
        volume_monitor: &gio::VolumeMonitor,
        volumes_list: &StringList,
        volumes_data: &RefCell<Vec<VolumeItem>>,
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

    /// Общий bind для строки тома: иконка, название, спиннер
    pub(super) fn bind_volume_common(
        w: &VolumeRowWidgets,
        volume_item: &VolumeItem,
        mount_state: &RefCell<MountState>,
    ) {
        w.icon.set_icon_name(Some(Self::get_volume_icon(volume_item)));
        w.label.set_text(&volume_item.name);

        let is_mounting = mount_state.borrow().is_mounting(&volume_item.name);
        w.spinner.set_visible(is_mounting);
        if is_mounting { w.spinner.start(); } else { w.spinner.stop(); }
    }

    /// Настроить кнопку eject/unmount (только для list_factory)
    pub(super) fn bind_eject_button(w: &VolumeRowWidgets, volume_item: &VolumeItem) {
        let is_mounting = w.spinner.is_visible();
        if is_mounting {
            w.eject_button.set_visible(false);
            return;
        }

        let show = volume_item.mount.is_some()
            && (volume_item.can_unmount || volume_item.can_eject);
        if !show {
            w.eject_button.set_visible(false);
            return;
        }

        let tooltip = if volume_item.can_eject { "Извлечь" } else { "Размонтировать" };
        w.eject_button.set_child(Some(&Image::from_icon_name("media-eject-symbolic")));
        w.eject_button.set_tooltip_text(Some(tooltip));
        w.eject_button.set_visible(true);
        w.eject_button.set_sensitive(true);

        let volume_item_clone = volume_item.clone();
        w.eject_button.connect_clicked(move |button| {
            Self::handle_eject_click(button, &volume_item_clone);
        });
    }

    /// Обработчик клика по кнопке eject/unmount
    fn handle_eject_click(button: &Button, volume_item: &VolumeItem) {
        let mount = match volume_item.mount {
            Some(ref m) => m.clone(),
            None => return,
        };
        let volume_name = volume_item.name.clone();
        let can_eject = volume_item.can_eject;
        let button_clone = button.clone();

        glib::spawn_future_local(async move {
            let result = Self::eject_or_unmount(&mount, can_eject, gio::MountUnmountFlags::NONE).await;
            match result {
                Ok(()) => {
                    info!(volume = %volume_name, "Volume ejected/unmounted successfully");
                }
                Err(error) => {
                    let error_msg = error.to_string();
                    if error_msg.contains("заняты") || error_msg.contains("busy") || error_msg.contains("занят") {
                        Self::show_force_eject_dialog(&button_clone, &mount, &volume_name, can_eject);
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

    fn show_force_eject_dialog(button: &Button, mount: &gio::Mount, volume_name: &str, can_eject: bool) {
        let dialog = AlertDialog::builder()
            .message(format!("Том \"{}\" используется приложениями", volume_name))
            .detail("Вы хотите принудительно отключить его?")
            .buttons(vec!["Отмена", "Принудительно отключить"])
            .cancel_button(0)
            .default_button(0)
            .build();

        let mount = mount.clone();
        let volume_name = volume_name.to_owned();
        let window = button.root().and_then(|w| w.downcast::<gtk::Window>().ok());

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
}
