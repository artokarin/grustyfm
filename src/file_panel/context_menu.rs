// SPDX-License-Identifier: GPL-3.0-or-later

//! The panel's half of the file list's context menu: which rows a right click, the Menu key
//! or Shift+F10 is about, where the cursor goes, and showing the menu.
//!
//! What the menu *offers* is the window's business ([`crate::app::context_menu`]): its
//! items are the window's actions, which act on the active panel's targets as the F-keys
//! do. The panel works out what the menu is about and holds it while the menu is up
//! (`pin_subject`), so that the items act on it — a row right-clicked beside the marks is
//! that row alone — and says where the menu goes through a callback, the same arrangement
//! as "open in the other panel", since `app` knows `file_panel` and not the other way
//! round.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::file_entry::FileEntry;

use super::FilePanel;

/// Under this key the name cell's widget holds a weak reference to its `ListItem`.
const LIST_ITEM_KEY: &str = "grustyfm-list-item";

/// Remembers which `ListItem` a name cell belongs to, so that a widget picked under the
/// pointer can be traced back to a position in the list. Called once per cell widget,
/// from the factory's `setup`: the widget keeps its `ListItem` for as long as it lives,
/// whatever item is bound to it.
pub(super) fn tag_name_cell(widget: &gtk::Widget, list_item: &gtk::ListItem) {
    // SAFETY: the key is private to this module, and it is only ever read back as the
    // same type, in `row_position` below.
    unsafe {
        widget.set_data(LIST_ITEM_KEY, list_item.downgrade());
    }
}

/// What a widget inside the file list stands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Spot {
    /// A row, by its position in the sorted list.
    Row(u32),
    /// The list itself, below the last row.
    Empty,
    /// Neither: a header, say.
    Elsewhere,
}

/// Finds the row a widget belongs to.
///
/// GTK keeps the rows to itself — `GtkColumnView` has no "row at this point" — but its
/// widget tree is plain: the list is a `GtkListView` (a subclass of it, inside the column
/// view), each child of that is a row, each child of a row a cell, and each cell holds the
/// widget our factory made. So: up from the widget to the child of the list, then across
/// that row's cells to the one tagged by [`tag_name_cell`]. A click on a cell's padding
/// works too, since only the row is needed, and no private type is named. Should a future
/// GTK arrange things otherwise, the answer is `Empty` or `Elsewhere` — the folder's menu,
/// or nothing — rather than a wrong row.
fn spot_of(widget: &gtk::Widget, column_view: &gtk::ColumnView) -> Spot {
    let mut current = widget.clone();
    loop {
        if current.is::<gtk::ListView>() {
            return Spot::Empty;
        }
        if &current == column_view.upcast_ref::<gtk::Widget>() {
            return Spot::Elsewhere;
        }
        let Some(parent) = current.parent() else {
            return Spot::Elsewhere;
        };
        if parent.is::<gtk::ListView>() {
            return row_position(&current).map_or(Spot::Empty, Spot::Row);
        }
        current = parent;
    }
}

/// The position of the row whose cells are the children of `row`.
fn row_position(row: &gtk::Widget) -> Option<u32> {
    let cells = std::iter::successors(row.first_child(), |cell| cell.next_sibling());
    for cell in cells {
        let Some(child) = cell.first_child() else { continue };
        // SAFETY: written by `tag_name_cell` as exactly this type, under a private key.
        let tagged = unsafe { child.data::<glib::WeakRef<gtk::ListItem>>(LIST_ITEM_KEY) };
        if let Some(list_item) = tagged.and_then(|weak| unsafe { weak.as_ref() }.upgrade()) {
            let position = list_item.position();
            return (position != gtk::INVALID_LIST_POSITION).then_some(position);
        }
    }
    None
}

impl FilePanel {
    /// A right click on the list opens its menu — on the release, as in Windows and in
    /// Total Commander.
    ///
    /// Not on the press. The menu takes the pointer the moment it is up, so the release
    /// went to it and not to the window, and the row pressed stayed `:active`: grey, until
    /// it was next clicked (seen on screen, read back from its state flags).
    ///
    /// The click is claimed on the release, in the capture phase, so that the row's own
    /// gesture, which takes any button, is called off and does nothing with it. Not on the
    /// press, as it used to be: a press claimed there is a press no drag can have, and the
    /// right button drags too (dnd.rs). Moved past the threshold, this gesture gives up by
    /// itself and the drag takes the press.
    pub(super) fn connect_context_menu(&self) {
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        click.connect_released(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |gesture, _n_press, x, y| {
                if panel.spot_at(x, y) != Spot::Elsewhere {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                }
                let shifted = gesture.current_event_state().contains(gdk::ModifierType::SHIFT_MASK);
                panel.context_menu_at(x, y, shifted)
            }
        ));
        self.imp().column_view.add_controller(click);
    }

    pub(super) fn spot_at(&self, x: f64, y: f64) -> Spot {
        let column_view = self.imp().column_view.get();
        column_view
            .pick(x, y, gtk::PickFlags::DEFAULT)
            .map_or(Spot::Elsewhere, |widget| spot_of(&widget, &column_view))
    }

    /// The row's own widget at `(x, y)` in the column view, to be marked: the child of the
    /// list that `spot_of` climbs to.
    pub(super) fn row_widget_at(&self, x: f64, y: f64) -> Option<gtk::Widget> {
        let column_view = self.imp().column_view.get();
        let mut current = column_view.pick(x, y, gtk::PickFlags::DEFAULT)?;
        loop {
            let parent = current.parent()?;
            if parent.is::<gtk::ListView>() {
                return current.is_ancestor(&column_view).then_some(current);
            }
            current = parent;
        }
    }

    /// Who builds the menu: the window, which owns what it offers. It reads what the menu
    /// is about from [`FilePanel::targets`] — none at all being the folder's menu.
    pub fn set_on_context_menu_callback<F>(&self, callback: F)
    where
        F: Fn(gdk::Rectangle, bool) + 'static,
    {
        *self.imp().on_context_menu_callback.borrow_mut() = Some(std::boxed::Box::new(callback));
    }

    /// Told when Shift is pressed or let go while the context menu is up. The menu has the
    /// keyboard then, so the window's own controller hears nothing of it.
    pub fn set_on_menu_shift_callback<F>(&self, callback: F)
    where
        F: Fn(bool) + 'static,
    {
        *self.imp().on_menu_shift_callback.borrow_mut() = Some(std::boxed::Box::new(callback));
    }

    fn report_menu_shift(&self, held: bool) {
        if let Some(callback) = self.imp().on_menu_shift_callback.borrow().as_ref() {
            callback(held);
        }
    }

    /// The right click at `(x, y)` on the column view. Nothing if it was not on the list —
    /// a header, say.
    ///
    /// The cursor goes to the row. A marked row's menu is about all the marks; a row not
    /// marked is about itself alone, and the marks stay as they are for the next F5. Empty
    /// space and ".." are about the folder.
    fn context_menu_at(&self, x: f64, y: f64, shifted: bool) {
        let imp = self.imp();
        if self.selection_style() == super::SelectionStyle::Selection {
            return self.nautilus_menu_at(x, y, shifted);
        }
        let subject = match self.spot_at(x, y) {
            Spot::Elsewhere => return,
            Spot::Row(position) if !self.is_parent_row(position) => {
                imp.column_view.scroll_to(
                    position,
                    None,
                    gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT,
                    None,
                );
                match self.row_at(position) {
                    Some(row) if row.marked() => self.marked_entries(),
                    row => row.into_iter().collect(),
                }
            }
            Spot::Row(_) | Spot::Empty => {
                imp.column_view.grab_focus();
                Vec::new()
            }
        };

        // The focus arriving makes the panel active anyway; a click on a list that had it
        // already would not.
        self.announce_activation();
        let point = gdk::Rectangle::new(x as i32, y as i32, 1, 1);
        self.request_context_menu(point, subject, shifted);
    }

    /// Nautilus's rules, for `selection-style` = `selection`: a row not yet selected becomes
    /// the whole selection, a row already selected keeps it, and empty space and ".." clear
    /// it and are about the folder.
    fn nautilus_menu_at(&self, x: f64, y: f64, shifted: bool) {
        let imp = self.imp();
        let column_view = imp.column_view.get();
        let subject = match self.spot_at(x, y) {
            Spot::Elsewhere => return,
            Spot::Row(position) if !self.is_parent_row(position) => {
                let flags = if imp.multi_model().is_selected(position) {
                    gtk::ListScrollFlags::FOCUS
                } else {
                    gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT
                };
                column_view.scroll_to(position, None, flags, None);
                self.selected_entries()
            }
            Spot::Row(_) | Spot::Empty => {
                imp.multi_model().unselect_all();
                column_view.grab_focus();
                Vec::new()
            }
        };
        self.announce_activation();
        let point = gdk::Rectangle::new(x as i32, y as i32, 1, 1);
        self.request_context_menu(point, subject, shifted);
    }

    /// The Menu key or Shift+F10 in the list: the menu of what F5 would take — the marks,
    /// or else the row under the cursor — under the cursor's row. With nothing marked and
    /// the cursor on "..", it is the folder's menu. In Nautilus's way the row the keyboard
    /// is on joins the selection first, if it is not in it: a menu over one row that acts
    /// on others would be a trap.
    pub(super) fn context_menu_from_keyboard(&self) {
        let column_view = self.imp().column_view.get();
        if self.selection_style() == super::SelectionStyle::Selection {
            if let Some(position) = self.focused_position().filter(|&at| !self.is_parent_row(at)) {
                if !self.imp().multi_model().is_selected(position) {
                    column_view.scroll_to(
                        position,
                        None,
                        gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT,
                        None,
                    );
                }
            }
        }
        let subject = self.targets();

        // Under the row, a little in from its start, as a click on the name would be; at
        // the top of the list when there is no row to point at.
        let point = self
            .focused_row()
            .and_then(|row| row.compute_bounds(&column_view))
            .map_or(gdk::Rectangle::new(24, 0, 1, 1), |bounds| {
                gdk::Rectangle::new(
                    bounds.x() as i32 + 24,
                    bounds.y() as i32,
                    1,
                    bounds.height() as i32,
                )
            });
        self.announce_activation();
        // Not shifted, Shift+F10 though it is: the Shift is the key's, and taken for the
        // deletion's it would offer "Delete permanently" until it was let go.
        self.request_context_menu(point, subject, false);
    }

    /// The position of the row the keyboard is on, while it is in this panel's list.
    pub(super) fn focused_position(&self) -> Option<u32> {
        self.focused_row().as_ref().and_then(row_position)
    }

    /// The row the keyboard is on, while it is in this panel's list. GTK keeps its focus
    /// to itself; the focused widget is in the row, so up from it to the list's child.
    fn focused_row(&self) -> Option<gtk::Widget> {
        let column_view = self.imp().column_view.get();
        let focus = self.root().and_then(|root| root.focus())?;
        let mut current = focus;
        loop {
            let parent = current.parent()?;
            if parent.is::<gtk::ListView>() {
                return current.is_ancestor(&column_view).then_some(current);
            }
            current = parent;
        }
    }

    /// Shows `model` as a menu pointing at `point`, in the column view's coordinates.
    ///
    /// One popover for the panel's whole life, given a new model each time, as Nautilus
    /// does. A popover made per menu and unparented once it had closed crashed GTK 4.14:
    /// it opens under the pointer, so the pointer was on its surface when that surface was
    /// destroyed, and the next frame asked the dead surface for motion events
    /// (`gdk_surface_request_motion`, SIGSEGV — reproduced by a right click, Escape, then
    /// Shift+Down). A popover that is only hidden keeps its surface.
    ///
    /// Parented to the panel, not to the column view the point is in. Hung from the column
    /// view, the menu came out a section short — its last section cut off, whatever it held
    /// (measured; GTK's own menu button, in the same session, was whole) — and hung from
    /// the panel, a plain box, it is whole. Unparented by hand in the panel's `dispose`.
    pub fn popup_context_menu(&self, model: &gio::MenuModel, point: gdk::Rectangle) {
        let imp = self.imp();
        let popover = imp.context_popover.borrow().clone();
        let popover = popover.unwrap_or_else(|| {
            let popover = gtk::PopoverMenu::from_model(None::<&gio::MenuModel>);
            // A context menu: no arrow, and hanging from the pointer rather than centred
            // on it.
            popover.set_has_arrow(false);
            popover.set_halign(gtk::Align::Start);
            popover.set_parent(self);
            // After the item's action has run, which is what the subject is held for:
            // an item activated closes the menu on its way.
            popover.connect_closed(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_| {
                    glib::idle_add_local_once(glib::clone!(
                        #[weak]
                        panel,
                        move || panel.unpin_subject()
                    ));
                }
            ));
            // While it is up the menu has the keyboard, and the window hears no Shift: the
            // menu passes it on, for its "Delete" to turn into "Delete permanently".
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            keys.connect_key_pressed(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, key, _code, state| {
                    let shift = matches!(key, gdk::Key::Shift_L | gdk::Key::Shift_R);
                    panel.report_menu_shift(shift || state.contains(gdk::ModifierType::SHIFT_MASK));
                    glib::Propagation::Proceed
                }
            ));
            keys.connect_key_released(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_, key, _code, _state| {
                    if matches!(key, gdk::Key::Shift_L | gdk::Key::Shift_R) {
                        panel.report_menu_shift(false);
                    }
                }
            ));
            popover.add_controller(keys);
            imp.context_popover.replace(Some(popover.clone()));
            popover
        });

        let origin = imp
            .column_view
            .compute_point(self, &gtk::graphene::Point::new(point.x() as f32, point.y() as f32))
            .map_or((point.x(), point.y()), |p| (p.x() as i32, p.y() as i32));
        popover.set_menu_model(Some(model));
        popover.set_pointing_to(Some(&gdk::Rectangle::new(
            origin.0,
            origin.1,
            point.width(),
            point.height(),
        )));
        popover.popup();
    }

    pub(super) fn is_parent_row(&self, position: u32) -> bool {
        self.imp()
            .selection_model()
            .item(position)
            .and_downcast::<FileEntry>()
            .is_some_and(|entry| entry.is_parent())
    }

    /// Tells the window that this panel is now the active one.
    pub(super) fn announce_activation(&self) {
        if let Some(callback) = self.imp().on_activate_callback.borrow().as_ref() {
            callback();
        }
    }

    fn request_context_menu(&self, point: gdk::Rectangle, subject: Vec<FileEntry>, shifted: bool) {
        self.pin_subject(subject);
        if let Some(callback) = self.imp().on_context_menu_callback.borrow().as_ref() {
            callback(point, shifted);
        }
    }
}
