//! Подключение обработчиков сигналов к виджетам панели.
//!
//! Виджеты приходят из шаблона, поэтому функциям здесь не нужны аргументы —
//! всё берётся из `self.imp()`. Панель захватывается слабой ссылкой: замыкания
//! живут на виджетах, которыми владеет она сама, и сильный захват замкнул бы
//! цикл, из-за которого панель не освобождалась бы никогда.

use glib::subclass::prelude::*;
use gtk::gdk::{Key, ModifierType};
use gtk::prelude::*;
use gtk::{Box, EventControllerKey, GestureClick, Image, Label, ListItem};
use std::path::PathBuf;
use tracing::warn;

use crate::file_entry::FileEntry;
use crate::utils;

use super::volumes::{VolumeItem, VolumeRowWidgets};
use super::FilePanel;

/// Элемент, привязанный к строке списка.
///
/// Раньше данные искались в параллельном векторе по позиции или по имени;
/// теперь модель типизирована и элемент лежит прямо в `ListItem`.
fn bound_item<T: glib::object::IsA<glib::Object>>(list_item: &glib::Object) -> Option<T> {
    list_item
        .downcast_ref::<ListItem>()
        .and_then(|li| li.item())
        .and_downcast::<T>()
}

/// Виджеты строки тома, созданные в `connect_setup`.
fn row_widgets(list_item: &glib::Object) -> Option<VolumeRowWidgets> {
    let main_box = list_item
        .downcast_ref::<ListItem>()
        .and_then(|li| li.child())
        .and_downcast::<Box>()?;
    VolumeRowWidgets::from_box(&main_box)
}

impl FilePanel {
    /// Наполнение строк списков: фабрики объявлены в разметке, а содержимое
    /// строк создаётся и привязывается здесь.
    pub(super) fn connect_factories(&self) {
        let imp = self.imp();

        imp.button_factory.connect_setup(|_, list_item| {
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                list_item.set_child(Some(&VolumeRowWidgets::setup()));
            }
        });

        imp.list_factory.connect_setup(|_, list_item| {
            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                list_item.set_child(Some(&VolumeRowWidgets::setup()));
            }
        });

        imp.name_factory.connect_setup(|_, list_item| {
            let box_widget = Box::new(gtk::Orientation::Horizontal, 5);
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

        imp.button_factory.connect_bind(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, list_item| {
                let Some(w) = row_widgets(list_item) else { return };
                let Some(volume_item) = bound_item::<VolumeItem>(list_item) else {
                    return;
                };
                Self::bind_volume_common(&w, &volume_item, &panel.imp().mount_state);
            }
        ));

        imp.list_factory.connect_bind(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, list_item| {
                let Some(w) = row_widgets(list_item) else { return };
                let Some(volume_item) = bound_item::<VolumeItem>(list_item) else {
                    return;
                };
                Self::bind_volume_common(&w, &volume_item, &panel.imp().mount_state);
                Self::bind_eject_button(&w, &volume_item);
            }
        ));

        imp.name_factory.connect_bind(move |_, list_item| {
            let Some(entry) = bound_item::<FileEntry>(list_item) else {
                return;
            };
            let Some(box_widget) = list_item
                .downcast_ref::<ListItem>()
                .and_then(|li| li.child())
                .and_downcast::<Box>()
            else {
                return;
            };
            let (Some(icon), Some(label)) = (
                box_widget.first_child().and_downcast::<Image>(),
                box_widget.last_child().and_downcast::<Label>(),
            ) else {
                return;
            };

            let icon_name = if entry.is_parent() {
                "go-up-symbolic"
            } else {
                utils::get_file_icon(&entry.path(), entry.is_dir(), entry.is_broken())
            };
            icon.set_icon_name(Some(icon_name));
            label.set_text(&utils::sanitize_string_for_gtk(&entry.name()));
        });
    }

    /// Обработчики навигации, закладок, скрытых файлов и устройств ввода.
    pub(super) fn connect_handlers(&self) {
        let imp = self.imp();

        imp.back_button.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.navigate_back()
        ));

        imp.forward_button.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.navigate_forward()
        ));

        imp.path_entry.connect_activate(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |entry| {
                let new_path = PathBuf::from(entry.text());
                if new_path.exists() && new_path.is_dir() {
                    panel.navigate_to(&new_path);
                } else {
                    entry.set_text(&utils::format_path_for_display(&panel.current_path()));
                }
            }
        ));

        imp.hidden_button.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.toggle_hidden_files()
        ));

        // Обработка активации элемента (двойной клик или Enter).
        // Путь берётся из модели, поэтому «..» ничем не отличается от обычного
        // каталога: его path уже указывает на родителя.
        imp.column_view.connect_activate(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, position| {
                let Some(entry) = panel.imp().store().item(position).and_downcast::<FileEntry>()
                else {
                    return;
                };

                if entry.is_broken() {
                    warn!(path = %entry.path().display(), "Битая ссылка, открывать нечего");
                    return;
                }

                if entry.is_dir() {
                    panel.navigate_to(&entry.path());
                } else {
                    crate::open_with::open_file(&entry.path());
                }
            }
        ));

        // Выбор элементов переключает активную панель
        imp.selection_model().connect_selection_changed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, _, _| panel.notify_selection_changed()
        ));

        // Закладки: MenuButton раскрывает popover сам, остаётся только переход
        let bookmarks_data = Self::load_bookmarks_into_list(&imp.bookmarks_list);
        imp.bookmarks_list.connect_row_activated(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, row| {
                if let Some(path) = bookmarks_data.get(row.index() as usize) {
                    if path.exists() && path.is_dir() {
                        panel.navigate_to(path);
                        panel.imp().bookmarks_button.popdown();
                    }
                }
            }
        ));

        // Alt+стрелки — навигация по истории
        let key_controller = EventControllerKey::new();
        key_controller.connect_key_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _code, modifier| {
                if modifier.contains(ModifierType::ALT_MASK) && key == Key::Left {
                    panel.navigate_back();
                    return glib::Propagation::Stop;
                }
                if modifier.contains(ModifierType::ALT_MASK) && key == Key::Right {
                    panel.navigate_forward();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        imp.column_view.add_controller(key_controller);

        // Боковые кнопки мыши — тоже история
        let mouse_controller = GestureClick::new();
        mouse_controller.set_button(0); // слушаем все кнопки
        mouse_controller.connect_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |controller, _n_press, _x, _y| {
                match controller.current_button() {
                    8 | 4 => panel.navigate_back(),
                    9 | 5 => panel.navigate_forward(),
                    _ => {}
                }
            }
        ));
        imp.column_view.add_controller(mouse_controller);
    }
}
