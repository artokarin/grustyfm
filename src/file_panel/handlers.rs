// SPDX-License-Identifier: GPL-3.0-or-later

//! Connecting signal handlers to the panel's widgets.
//!
//! The widgets come from the template, so the functions here need no arguments —
//! everything is taken from `self.imp()`. The panel is captured by a weak reference:
//! the closures live on widgets the panel itself owns, and a strong capture would
//! close a cycle that kept the panel alive forever.

use glib::subclass::prelude::*;
use gtk::gdk::{Key, ModifierType};
use gtk::prelude::*;
use gtk::{Box, EventControllerKey, GestureClick, Image, Label, ListItem};
use std::path::Path;
use tr::tr;
use tracing::debug;

use crate::file_entry::FileEntry;
use crate::utils;

/// How many places a history menu offers. A hundred are kept, and a menu of a hundred is
/// no menu; browsers stop at about this many too.
const HISTORY_MENU_LENGTH: usize = 15;

use super::FilePanel;
use super::volumes::{VolumeItem, VolumeRowWidgets};

/// The item bound to a list row.
///
/// Data used to be looked up in a parallel vector by position or by name; now the
/// model is typed and the item sits right there in the `ListItem`.
fn bound_item<T: glib::object::IsA<glib::Object>>(list_item: &glib::Object) -> Option<T> {
    list_item.downcast_ref::<ListItem>().and_then(|li| li.item()).and_downcast::<T>()
}

/// The widgets of a volume row, as created in `connect_setup`.
fn row_widgets(list_item: &glib::Object) -> Option<VolumeRowWidgets> {
    let main_box =
        list_item.downcast_ref::<ListItem>().and_then(|li| li.child()).and_downcast::<Box>()?;
    VolumeRowWidgets::from_box(&main_box)
}

/// How many letters of a name its cell keeps, however little room the other columns leave.
const NAME_AT_LEAST: i32 = 16;

impl FilePanel {
    /// Mounts the archive and shows its contents, as though it were a folder.
    ///
    /// Mounting is asynchronous, so the panel moves only once gvfs answers. Failure is
    /// not the end of the road: the file is handed to the system application instead,
    /// which is what it did before archives were understood at all — a damaged archive,
    /// or one in a format the backend cannot read, still opens in the archive manager.
    ///
    /// The time it takes grows with what is in the archive, and the user may have gone
    /// elsewhere by then, or into another: then the panel stays where it is, and no
    /// application comes up. That it could not be opened is said either way. Enter on it again
    /// waits for the same opening: gvfs would read the whole archive a second time.
    fn open_archive(&self, path: &Path) {
        let fallback = path.to_path_buf();
        let generation = self.next_address_generation();
        self.wait_for_mount(generation);
        let already = self.imp().archives_opening.borrow().waiting_for(path);
        if let Some(waiting) = already {
            waiting.set(generation);
            return;
        }
        let waiting =
            self.imp().archives_opening.borrow_mut().start_mounting(path.to_path_buf(), generation);

        crate::archive::open(
            path,
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |result| {
                    panel.imp().archives_opening.borrow_mut().finish_mounting(&fallback);
                    let wanted = panel.mount_answered(waiting.get());
                    match result {
                        Ok(mounted) if wanted => panel.navigate_to(&mounted),
                        Ok(_) => debug!("The archive is open, and the panel has gone elsewhere"),
                        Err(error) => {
                            panel.report_error(&error.message());
                            if !wanted {
                                return;
                            }
                            crate::open_with::open_file(
                                &fallback,
                                &crate::ui::launch_context(&panel),
                                glib::clone!(
                                    #[weak]
                                    panel,
                                    move |message: String| panel.report_error(&message)
                                ),
                            );
                        }
                    }
                }
            ),
        );
    }

    /// Opens a row as Enter and a double click do, and as "Open" in its menu does: a folder
    /// is walked into, an archive is mounted and walked into, and anything else goes to the
    /// application the desktop has for it.
    pub fn open_entry(&self, entry: &FileEntry) {
        if entry.is_broken() {
            return self.say_link_is_broken(entry);
        }

        // Not as the administrator: gvfsd-archive would have to mount `admin:///` in a
        // process of its own, password and all. The application has it instead.
        if entry.is_dir() {
            self.navigate_to(&entry.path());
        } else if crate::archive::is_archive(&entry.path())
            && !crate::admin::is_admin(&entry.path())
        {
            self.open_archive(&entry.path());
        } else {
            // Nothing opened it and nothing was said: that used to be an `error!` and no
            // more.
            crate::open_with::open_file(
                &entry.path(),
                &crate::ui::launch_context(self),
                glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    move |message: String| panel.report_error(&message)
                ),
            );
        }
    }

    /// Says of a link that leads nowhere where it was to lead: Enter, F3 and F4 on one did
    /// nothing at all.
    pub fn say_link_is_broken(&self, entry: &FileEntry) {
        let (link, name) = (crate::gfile::file(&entry.path()), entry.name());
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            async move {
                let info = link
                    .query_info_future(
                        "standard::symlink-target",
                        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                        glib::Priority::DEFAULT,
                    )
                    .await;
                let message = match info.ok().and_then(|info| info.symlink_target()) {
                    Some(target) => tr!(
                        "The link \"{}\" leads nowhere: \"{}\" is not found",
                        name,
                        target.to_string_lossy()
                    ),
                    None => tr!("The link \"{}\" leads nowhere", name),
                };
                panel.report_error(&message);
            }
        ));
    }

    /// A right click or a long press on back or forward lists where that button leads, as
    /// in a browser and in Nautilus.
    fn connect_history_menus(&self) {
        let imp = self.imp();
        for (button, forward) in [(imp.back_button.get(), false), (imp.forward_button.get(), true)]
        {
            let click = GestureClick::new();
            click.set_button(gtk::gdk::BUTTON_SECONDARY);
            click.connect_pressed(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                #[weak]
                button,
                move |gesture, _n_press, _x, _y| {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    panel.show_history_menu(&button, forward);
                }
            ));
            button.add_controller(click);

            let long_press = gtk::GestureLongPress::new();
            long_press.connect_pressed(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                #[weak]
                button,
                move |gesture, _x, _y| {
                    // Claimed, so that letting go does not also go back a step: the
                    // button's own click would otherwise fire on the release.
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    panel.show_history_menu(&button, forward);
                }
            ));
            button.add_controller(long_press);
        }
    }

    /// The places back or forward from here, as a menu under `button`.
    ///
    /// A box of flat buttons, like the network menu and for its reason: a button has a
    /// name and a `click` action over AT-SPI, a list row has neither.
    fn show_history_menu(&self, button: &gtk::Button, forward: bool) {
        let imp = self.imp();
        if let Some(previous) = imp.history_popover.take() {
            previous.unparent();
        }

        let places: Vec<super::history::Place> = {
            let history = imp.history.borrow();
            let places: std::boxed::Box<dyn Iterator<Item = &super::history::Place>> = if forward {
                std::boxed::Box::new(history.forward_entries())
            } else {
                std::boxed::Box::new(history.back_entries())
            };
            places.take(HISTORY_MENU_LENGTH).cloned().collect()
        };
        if places.is_empty() {
            return;
        }

        let list = Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&list).build();

        for (index, place) in places.iter().enumerate() {
            let steps = index as isize + 1;
            let offset = if forward { steps } else { -steps };

            let text = match place {
                super::history::Place::Folder(path) => utils::format_path_for_display(path),
                super::history::Place::Results(run) => run.label(),
            };
            let label = Label::builder()
                .label(text)
                .xalign(0.0)
                // The end of a path is the part that tells two places apart.
                .ellipsize(gtk::pango::EllipsizeMode::Start)
                .max_width_chars(60)
                .build();
            let item = gtk::Button::builder().child(&label).build();
            item.add_css_class("flat");
            item.connect_clicked(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                #[weak]
                popover,
                move |_| {
                    popover.popdown();
                    panel.move_through_history(|history| history.jump(offset));
                }
            ));
            list.append(&item);
        }

        popover.set_parent(button);
        self.keyboard_back_from(&popover, button);
        popover.connect_closed(|popover| {
            // Not from inside the signal: the item that closed it is still being clicked.
            let popover = popover.clone();
            glib::idle_add_local_once(move || popover.unparent());
        });
        imp.history_popover.replace(Some(popover.clone()));
        popover.popup();
    }

    /// Filling in list rows: the factories are declared in the markup, while the row
    /// contents are created and bound here.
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
            // In the middle, so the extension stays in sight; and at all, so that a long
            // name does not push the other columns off the edge.
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            // But not to a few letters: where the other columns take more than the panel
            // has — the wastebasket's and the recent files' add one — the list scrolls
            // sideways instead.
            label.set_width_chars(NAME_AT_LEAST);
            label.set_xalign(0.0);

            box_widget.append(&icon);
            box_widget.append(&label);

            if let Some(list_item) = list_item.downcast_ref::<ListItem>() {
                list_item.set_child(Some(&box_widget));
                // What a right click on the row is traced back by.
                super::context_menu::tag_name_cell(box_widget.upcast_ref(), list_item);
                super::marks::show_mark(list_item, &box_widget, &[], Some(&label));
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

            // By the name shown rather than the path: on Google Drive the path ends in an
            // id, which has no extension to go by.
            let icon_name = if entry.is_parent() {
                "go-up-symbolic"
            } else {
                utils::get_file_icon(Path::new(&entry.name()), entry.is_dir(), entry.is_broken())
            };
            icon.set_icon_name(Some(icon_name));
            label.set_text(&utils::sanitize_string_for_gtk(&entry.name()));
        });
    }

    /// Handlers for navigation, bookmarks, hidden files and input devices.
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
        self.connect_history_menus();

        imp.refresh_button.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.refresh()
        ));

        imp.hidden_button.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.toggle_hidden_files()
        ));

        // Activating an item (double click or Enter).
        // The path comes from the model, so ".." is no different from an ordinary
        // directory: its path already points at the parent.
        imp.column_view.connect_activate(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, position| {
                // A position in the view, so in the sorted list.
                if let Some(entry) =
                    panel.imp().selection_model().item(position).and_downcast::<FileEntry>()
                {
                    panel.open_entry(&entry);
                }
            }
        ));

        // The buttons follow the cursor, or Nautilus's selection.
        let models: [gtk::SelectionModel; 2] =
            [imp.cursor_model().clone().upcast(), imp.multi_model().clone().upcast()];
        for model in models {
            model.connect_selection_changed(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_, _, _| panel.notify_selection_changed()
            ));
        }

        // Bookmarks: the MenuButton opens its popover itself; each item leads somewhere.
        self.connect_bookmarks_menu();

        // Alt+arrows navigate the history, and a path can be started from the list
        let key_controller = EventControllerKey::new();
        key_controller.connect_key_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _code, modifier| {
                // A path begins with one of these, so typing it in the list starts one —
                // as in Nautilus.
                if !modifier.intersects(ModifierType::CONTROL_MASK | ModifierType::ALT_MASK)
                    && let Some(start @ ('/' | '~')) = key.to_unicode()
                {
                    panel.focus_address(Some(start));
                    return glib::Propagation::Stop;
                }
                // GNOME's keys for a context menu. Here rather than in the window's
                // controller: in the path entry Shift+F10 is the entry's own menu.
                let held = modifier & gtk::accelerator_get_default_mod_mask();
                if (key == Key::Menu && held.is_empty())
                    || (key == Key::F10 && held == ModifierType::SHIFT_MASK)
                {
                    panel.context_menu_from_keyboard();
                    return glib::Propagation::Stop;
                }
                // After the quick search's: its Escape ends the typing first.
                if key == Key::Escape && held.is_empty() && panel.stop_search() {
                    return glib::Propagation::Stop;
                }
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

        // The side mouse buttons do the same
        let mouse_controller = GestureClick::new();
        mouse_controller.set_button(0); // listen to every button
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

        self.connect_context_menu();
        self.connect_quick_search();
        self.connect_dnd();
    }
}
