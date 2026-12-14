// SPDX-License-Identifier: GPL-3.0-or-later

//! The path as a row of buttons, one per folder — breadcrumbs.
//!
//! On unless turned off (`path-breadcrumbs`), as in Nautilus; off, the path is text, as a
//! two-panel file manager has always shown it. The two share a `GtkStack`, and the entry is
//! never far — Ctrl+L, Alt+D, `/` or `~` typed in the list, or a click beside the buttons
//! bring it to the front, and leaving it puts the buttons back.
//!
//! Each button is an ordinary `GtkButton` with a label, so it has a name and a `click`
//! action over AT-SPI — which the entry, for its part, does not (see the driver). The
//! places come from [`remote::crumbs`], which reads a share, an archive and a Drive folder
//! the way the entry shows them.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, glib};
use libadwaita as adw;
use std::path::{Path, PathBuf};
use tr::tr;

use crate::remote;
use crate::utils;

use super::FilePanel;

/// The GSettings key that turns the buttons on.
pub const BREADCRUMBS_KEY: &str = "path-breadcrumbs";

const ENTRY_PAGE: &str = "entry";
const CRUMBS_PAGE: &str = "crumbs";
/// The line of a search's results, in the place of the path while the list shows them.
const RESULTS_PAGE: &str = "results";

/// The root of the local filesystem, which is shown as an icon — as the administrator's,
/// under the unlocked lock.
fn is_root(crumb: &remote::Crumb) -> bool {
    crumb.label == "/" && crumb.icon.is_some()
}

/// Makes the row look like what it stands in for, once for the whole display.
///
/// The theme draws buttons for a toolbar: bold, padded for a click target of their own,
/// and set apart with a fill. A path is a line of text, and drawn that way it fell apart —
/// wide gaps between the names, a bold root that read as a separator, a filled slab for
/// the current folder. So: the field an entry has (libadwaita's own `alpha(currentColor,
/// .1)` and radius, which follows a dark theme by itself), buttons as narrow as their
/// names and in the text's weight, and the current folder in bold. A server's root holds an
/// `AdwButtonContent`, whose label is bold of its own accord; it is told to inherit, or the
/// server read as a second current folder. `min-height: 0` lets
/// the buttons take the row's height, which the stack gives the entry's, rather than the
/// theme's; the margin keeps a hovered one inside the field.
fn install_path_bar_css() {
    static ONCE: std::sync::Once = std::sync::Once::new();

    ONCE.call_once(|| {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let provider = gtk::CssProvider::new();
        provider.load_from_string(
            ".path-bar { background-color: alpha(currentColor, .1); border-radius: 6px; padding: 0 3px; }
             .path-bar button { margin: 3px 0; padding: 0 6px; min-height: 0; min-width: 0; font-weight: normal; }
             .path-bar button label { font-weight: inherit; }
             .path-bar button.current { font-weight: bold; }
             .results-bar { padding: 0 3px 0 9px; }
             .admin entry, .admin .path-bar { background-color: alpha(@destructive_bg_color, .2); }
             .server entry, .server .path-bar { background-color: alpha(#3584e4, .25); }",
        );
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    });
}

impl FilePanel {
    /// Wires the buttons up. From `initialize`, because the setting does not exist before.
    pub(super) fn connect_breadcrumbs(&self) {
        let imp = self.imp();

        if let Some(settings) = imp.settings.get() {
            settings.connect_changed(
                Some(BREADCRUMBS_KEY),
                glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    move |_, _| panel.apply_breadcrumbs_setting()
                ),
            );
        }

        // A click beside the buttons is a click into the path, as in Nautilus. A click on
        // a button reaches here too, and is left to the button.
        let click = gtk::GestureClick::new();
        click.connect_released(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |gesture, _n_press, x, y| {
                let Some(row) = gesture.widget() else { return };
                let on_a_button = row
                    .pick(x, y, gtk::PickFlags::DEFAULT)
                    .is_some_and(|hit| {
                        hit.is::<gtk::Button>()
                            || hit.ancestor(gtk::Button::static_type()).is_some()
                    });
                if !on_a_button {
                    panel.focus_address(None);
                }
            }
        ));
        imp.crumbs_scroller.add_controller(click);

        // Back to the buttons once the entry is left for somewhere else in the window — but
        // not when the window itself is left: what was typed is still wanted on return.
        // Asked once the focus has settled, which it has not while the signal runs.
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| {
                glib::idle_add_local_once(glib::clone!(
                    #[weak]
                    panel,
                    move || {
                        let active = panel
                            .root()
                            .and_downcast::<gtk::Window>()
                            .is_some_and(|window| window.is_active());
                        if active && !panel.address_has_focus() {
                            panel.show_resting_page();
                        }
                    }
                ));
            }
        ));
        imp.path_entry.add_controller(focus);

        // A panel made narrower can hide the button it stands at.
        imp.crumbs_scroller.hadjustment().connect_changed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.queue_scroll_to_current_crumb()
        ));

        install_path_bar_css();
        self.apply_breadcrumbs_setting();
    }

    fn breadcrumbs_on(&self) -> bool {
        self.imp()
            .settings
            .get()
            .is_some_and(|settings| settings.boolean(BREADCRUMBS_KEY))
    }

    fn apply_breadcrumbs_setting(&self) {
        if self.breadcrumbs_on() {
            self.rebuild_crumbs();
        }
        if !self.address_has_focus() {
            self.show_resting_page();
        }
    }

    /// The entry in front, to type into.
    pub(super) fn show_entry_page(&self) {
        self.imp().address_stack.set_visible_child_name(ENTRY_PAGE);
    }

    /// What the row shows when nobody is typing into it: the line of a search's results
    /// while the list holds them, else the buttons if they are what the user asked for,
    /// else the entry.
    pub(super) fn show_resting_page(&self) {
        let page = if self.showing_results() {
            RESULTS_PAGE
        } else if self.breadcrumbs_on() {
            CRUMBS_PAGE
        } else {
            ENTRY_PAGE
        };
        self.imp().address_stack.set_visible_child_name(page);
    }

    /// Says whose place the panel stands in, on all three pages at once, as Ptyxis tints
    /// a terminal: an administrator's red, with the unlocked lock the buttons start from
    /// at the head of the entry; a server's blue. The blue is Adwaita's own, not the
    /// accent, which the user may have made any colour.
    pub(super) fn show_whose_place(&self, path: &Path) {
        let imp = self.imp();
        let entry = &imp.path_entry;
        let as_admin = crate::admin::is_admin(path);
        if as_admin {
            imp.address_stack.add_css_class("admin");
            entry.set_primary_icon_name(Some(crate::admin::ICON));
            entry.set_primary_icon_tooltip_text(Some(&tr!("As the administrator")));
        } else {
            imp.address_stack.remove_css_class("admin");
        }
        if crate::remote::is_server(path) {
            imp.address_stack.add_css_class("server");
        } else {
            imp.address_stack.remove_css_class("server");
        }
        // Shown and hidden rather than set and cleared: GTK makes the icon's image the
        // first time it is asked for one, cleared or not, and keeps it — and an empty
        // image still takes its width, which pushed the path along by an icon's breadth
        // (`gtk_entry_set_icon_from_icon_name`, GTK 4.14).
        let mut child = entry.first_child();
        while let Some(widget) = child {
            if widget.is::<gtk::Image>() && widget.has_css_class("left") {
                widget.set_visible(as_admin);
            }
            child = widget.next_sibling();
        }
    }

    /// Builds the buttons for where the panel stands.
    ///
    /// Going up to a place already on the row keeps the places below it, as Nautilus does:
    /// the way back down is then one click, and the button the panel stands at is told
    /// from the rest by not being flat.
    pub(super) fn rebuild_crumbs(&self) {
        if !self.breadcrumbs_on() {
            return;
        }
        let imp = self.imp();
        let fresh = remote::crumbs(&self.current_path());
        let current = fresh.len().saturating_sub(1);

        let row = {
            let shown = imp.crumbs.borrow();
            let on_the_way = shown.len() > fresh.len()
                && shown.iter().zip(&fresh).all(|(old, new)| old.path == new.path);
            if on_the_way {
                // The fresh labels, which may have learnt a title, and the old tail.
                let mut row = fresh.clone();
                row.extend_from_slice(&shown[fresh.len()..]);
                row
            } else {
                fresh
            }
        };

        // A menu still parented to a button about to go would be finalized with it.
        if let Some(popover) = imp.crumb_popover.take() {
            popover.unparent();
        }
        let container = &imp.crumbs_box;
        while let Some(child) = container.first_child() {
            container.remove(&child);
        }

        // A place written out with its own slash at the end — `localtest://` — needs no
        // second one; every other is followed by a separator, the root's icon included.
        let writes_its_own_slash = |crumb: &remote::Crumb| crumb.label.ends_with('/') && !is_root(crumb);
        for (index, crumb) in row.iter().enumerate() {
            if index > 0 && !writes_its_own_slash(&row[index - 1]) {
                let separator = gtk::Label::new(Some("/"));
                separator.add_css_class("dim-label");
                container.append(&separator);
            }
            container.append(&self.crumb_button(crumb, index == current));
        }

        imp.crumbs.replace(row);
        imp.current_crumb.set(current);
        self.queue_scroll_to_current_crumb();
    }

    fn crumb_button(&self, crumb: &remote::Crumb, current: bool) -> gtk::Button {
        // The root as a "/" of its own read as one more separator, and a large one: a
        // drive's icon, as in Nautilus, still named "/" for a screen reader. A server's
        // root keeps its name beside the icon — that is what tells two servers apart.
        let button = match crumb.icon {
            Some(icon) if is_root(crumb) => {
                let button = gtk::Button::from_icon_name(icon);
                button.update_property(&[gtk::accessible::Property::Label(&crumb.label)]);
                button
            }
            Some(icon) => gtk::Button::builder()
                .child(
                    &adw::ButtonContent::builder()
                        .icon_name(icon)
                        .label(&crumb.label)
                        .use_underline(false)
                        .build(),
                )
                .build(),
            None => gtk::Button::with_label(&crumb.label),
        };
        // Every one flat; the folder the panel stands at is told apart by its weight. A
        // filled button for it was a slab in the middle of a line of text.
        button.add_css_class("flat");
        if current {
            button.add_css_class("current");
        }
        button.set_tooltip_text(Some(&utils::format_path_for_display(&crumb.path)));

        let path = crumb.path.clone();
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[strong]
            path,
            move |_| {
                if path == panel.current_path() {
                    panel.refresh();
                } else {
                    panel.navigate_to(&path);
                }
            }
        ));

        // The middle button opens it in the other panel, as a middle click opens a link in
        // a new tab; the right one offers that and copying the path.
        let other = gtk::GestureClick::new();
        other.set_button(gdk::BUTTON_MIDDLE);
        other.connect_released(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[strong]
            path,
            move |_, _, _, _| panel.open_in_other_panel(&path)
        ));
        button.add_controller(other);

        let menu = gtk::GestureClick::new();
        menu.set_button(gdk::BUTTON_SECONDARY);
        menu.connect_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[weak]
            button,
            #[strong]
            path,
            move |gesture, _, _, _| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                panel.show_crumb_menu(&button, path.clone());
            }
        ));
        button.add_controller(menu);

        // A drop on it goes into its folder.
        button.add_controller(self.crumb_drop_target(&button, crumb.path.clone()));

        button
    }

    /// What a right click on a breadcrumb offers. Flat buttons, like the other menus here,
    /// for what a button has over AT-SPI and a list row does not.
    fn show_crumb_menu(&self, button: &gtk::Button, path: PathBuf) {
        let imp = self.imp();
        if let Some(previous) = imp.crumb_popover.take() {
            previous.unparent();
        }

        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&list).build();

        let open = gtk::Button::with_label(&tr!("Open in the other panel"));
        open.add_css_class("flat");
        open.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[weak]
            popover,
            #[strong]
            path,
            move |_| {
                popover.popdown();
                panel.open_in_other_panel(&path);
            }
        ));
        list.append(&open);

        let copy = gtk::Button::with_label(&tr!("Copy the path"));
        copy.add_css_class("flat");
        copy.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[weak]
            popover,
            #[strong]
            path,
            move |_| {
                popover.popdown();
                panel
                    .clipboard()
                    .set_text(&utils::format_path_for_display(&path));
            }
        ));
        list.append(&copy);

        popover.set_parent(button);
        popover.connect_closed(|popover| {
            // Not from inside the signal: the item that closed it is still being clicked.
            let popover = popover.clone();
            glib::idle_add_local_once(move || popover.unparent());
        });
        imp.crumb_popover.replace(Some(popover.clone()));
        popover.popup();
    }

    fn open_in_other_panel(&self, path: &Path) {
        if let Some(callback) = self.imp().on_open_in_other_panel_callback.borrow().as_ref() {
            callback(path);
        }
    }

    /// Scrolls the row, once it has been laid out, so that the button the panel stands at
    /// is in view — the end of the path, usually, which is the part that tells one place
    /// from another.
    ///
    /// Not at once, and not from the adjustment's `changed` either: that is emitted while
    /// the viewport is being allocated, before the buttons inside it are, so their bounds
    /// are still the old ones — or none, for buttons just built. Measured: the row stayed
    /// put and the last folder was cut off. A tick callback runs at the start of each frame
    /// and waits for one in which the button has a width.
    fn queue_scroll_to_current_crumb(&self) {
        let imp = self.imp();
        if imp.crumb_scroll_queued.replace(true) {
            return;
        }
        let frames_left = std::cell::Cell::new(10);
        imp.crumbs_box.add_tick_callback(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move |_, _| {
                frames_left.set(frames_left.get() - 1);
                if panel.scroll_to_current_crumb() || frames_left.get() == 0 {
                    panel.imp().crumb_scroll_queued.set(false);
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            }
        ));
    }

    /// Does the scrolling, if the button has been laid out; `false` if not yet.
    fn scroll_to_current_crumb(&self) -> bool {
        let imp = self.imp();
        let mut buttons = std::iter::successors(imp.crumbs_box.first_child(), |child| {
            child.next_sibling()
        })
        .filter(|child| child.is::<gtk::Button>());
        let Some(button) = buttons.nth(imp.current_crumb.get()) else { return true };
        if button.width() == 0 {
            return false;
        }
        let Some(bounds) = button.compute_bounds(&*imp.crumbs_box) else { return false };

        let adjustment = imp.crumbs_scroller.hadjustment();
        let left = f64::from(bounds.x());
        let right = f64::from(bounds.x() + bounds.width());
        if right > adjustment.value() + adjustment.page_size() {
            adjustment.set_value(right - adjustment.page_size());
        } else if left < adjustment.value() {
            adjustment.set_value(left);
        }
        true
    }
}
