//! Подключение обработчиков сигналов к виджетам панели.
//!
//! Вынесено из `FilePanel::new`, чтобы конструктор занимался только сборкой
//! дерева виджетов, а не ещё и разводкой событий.

use gtk::prelude::*;
use gtk::gdk::{Key, ModifierType};
use gtk::{Box, Button, EventControllerKey, GestureClick, Image, Label, ListBox, ListItem, Popover};
use std::path::PathBuf;
use std::rc::Rc;
use tracing::warn;

use crate::file_entry::FileEntry;
use crate::utils;

use super::{FilePanel, VolumeItem, VolumeRowWidgets};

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
    /// Привязка connect_bind для фабрик списков (после создания `Rc<Self>`).
    pub(super) fn connect_factories(panel: &Rc<FilePanel>) {
            let p = panel.clone();
            panel.button_factory.connect_bind(move |_, list_item| {
                let Some(w) = row_widgets(list_item) else { return };
                let Some(volume_item) = bound_item::<VolumeItem>(list_item) else { return };
                Self::bind_volume_common(&w, &volume_item, &p.mount_state);
            });

            let p = panel.clone();
            panel.list_factory.connect_bind(move |_, list_item| {
                let Some(w) = row_widgets(list_item) else { return };
                let Some(volume_item) = bound_item::<VolumeItem>(list_item) else { return };
                Self::bind_volume_common(&w, &volume_item, &p.mount_state);
                Self::bind_eject_button(&w, &volume_item);
            });

            panel.name_factory.connect_bind(move |_, list_item| {
                let Some(entry) = bound_item::<FileEntry>(list_item) else { return };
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
    #[allow(clippy::too_many_arguments)]
    pub(super) fn connect_handlers(
        panel: &Rc<FilePanel>,
        back_button: &Button,
        forward_button: &Button,
        hidden_button: &Button,
        show_hidden: bool,
        bookmarks_button: &Button,
        bookmarks_popover: &Popover,
        bookmarks_list: &ListBox,
    ) {
            // Обработчик кнопки "Назад"
            let panel_for_back = panel.clone();
            back_button.connect_clicked(move |_| {
                panel_for_back.navigate_back();
            });

            // Обработчик кнопки "Вперед"
            let panel_for_forward = panel.clone();
            forward_button.connect_clicked(move |_| {
                panel_for_forward.navigate_forward();
            });
        
            // Обработчик поля ввода пути
            let panel_for_entry = panel.clone();
            panel.path_entry.connect_activate(move |entry| {
                let new_path = PathBuf::from(entry.text());
                if new_path.exists() && new_path.is_dir() {
                    panel_for_entry.navigate_to(&new_path);
                } else {
                    let safe_path = utils::format_path_for_display(&panel_for_entry.current_path.borrow());
                    entry.set_text(&safe_path);
                }
            });

            // Начальное состояние кнопки скрытых файлов
            if show_hidden {
                hidden_button.set_icon_name("view-reveal-symbolic");
                hidden_button.add_css_class("suggested-action");
            }

            // Обработчик кнопки скрытых файлов
            let panel_for_hidden = panel.clone();
            hidden_button.connect_clicked(move |_| {
                panel_for_hidden.toggle_hidden_files();
            });

            // Обработка активации элемента (двойной клик или Enter).
            // Путь берётся из модели, поэтому «..» ничем не отличается от
            // обычного каталога: его path уже указывает на родителя.
            let panel_for_activate = panel.clone();
            panel.column_view.connect_activate(move |_, position| {
                let Some(entry) = panel_for_activate
                    .store
                    .item(position)
                    .and_downcast::<FileEntry>()
                else {
                    return;
                };

                if entry.is_broken() {
                    warn!(path = %entry.path().display(), "Битая ссылка, открывать нечего");
                    return;
                }

                if entry.is_dir() {
                    panel_for_activate.navigate_to(&entry.path());
                } else {
                    crate::open_with::open_file(&entry.path());
                }
            });

            // Обработчик выбора элементов для переключения активной панели
            let p = panel.clone();
            panel.selection_model.connect_selection_changed(move |_, _, _| {
                if let Some(callback) = p.on_activate_callback.borrow().as_ref() {
                    callback();
                }
                if let Some(callback) = p.on_selection_changed_callback.borrow().as_ref() {
                    callback();
                }
            });

            // Загружаем закладки после создания панели
            let bookmarks_data = Self::load_bookmarks_into_list(bookmarks_list);
        
            // Обработчик выбора закладки
            let panel_for_bookmarks = panel.clone();
            let bookmarks_popover_for_close = bookmarks_popover.clone();
            bookmarks_list.connect_row_activated(move |_, row| {
                let index = row.index() as usize;
                if let Some(path) = bookmarks_data.get(index) {
                    if path.exists() && path.is_dir() {
                        panel_for_bookmarks.navigate_to(path);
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
            let panel_for_keys = panel.clone();
            key_controller.connect_key_pressed(move |_, key, _code, modifier| {
                if modifier.contains(ModifierType::ALT_MASK) && key == Key::Left {
                    panel_for_keys.navigate_back();
                    return glib::Propagation::Stop;
                }
                if modifier.contains(ModifierType::ALT_MASK) && key == Key::Right {
                    panel_for_keys.navigate_forward();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            panel.column_view.add_controller(key_controller);
        
            // Добавляем контроллер мыши для дополнительных кнопок
            let mouse_controller = GestureClick::new();
            mouse_controller.set_button(0); // Слушаем все кнопки мыши
            let panel_for_mouse = panel.clone();
            mouse_controller.connect_pressed(move |controller, _n_press, _x, _y| {
                let button = controller.current_button();
                if button == 8 || button == 4 {
                    panel_for_mouse.navigate_back();
                }
                if button == 9 || button == 5 {
                    panel_for_mouse.navigate_forward();
                }
            });
            panel.column_view.add_controller(mouse_controller);
    }
}
