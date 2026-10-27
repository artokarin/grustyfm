// SPDX-License-Identifier: GPL-3.0-or-later

//! Marking files, as Total Commander and Midnight Commander do: the cursor is one thing and
//! the marks another, and the operations take what is marked — or, with nothing marked, the
//! row under the cursor.
//!
//! The cursor is GTK's selection: the list's model is a `GtkSingleSelection`, so the bar a
//! click or an arrow moves is drawn and moved by GTK, and a double click and a drag start
//! from it as they always did. The marks are the rows' own ([`FileEntry::marked`]), shown
//! by the cells through an expression bound when they are set up — bold, in the colour
//! the stylesheet below gives `marked`. They outlive what a selection would not: a refresh
//! of the folder and a change made elsewhere carry them over by path, and switching panels
//! leaves both panels' marks and cursors alone. Going to another folder drops them; a
//! completed copy takes them off what it copied.
//!
//! The keys are taken in the capture phase, on the column view: the list view inside it
//! takes the arrows in the bubble phase, before a controller on the column view would see
//! them.

use glib::subclass::prelude::*;
use gtk::gdk::{Key, ModifierType};
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::collections::HashSet;
use std::path::PathBuf;
use tr::tr;

use crate::file_entry::FileEntry;

use super::FilePanel;

/// The style class a marked row's cells carry.
const MARKED: &str = "marked";

/// The mark of the row a cell is bound to, as an expression: GTK follows both which row the
/// cell is bound to and that row's mark.
fn mark_of() -> gtk::PropertyExpression {
    gtk::PropertyExpression::new(gtk::ListItem::static_type(), None::<&gtk::Expression>, "item")
        .chain_property::<FileEntry>("marked")
}

fn is_marked(values: &[glib::Value]) -> bool {
    // The first is the object the expression is evaluated for; the mark comes after it.
    values.get(1).and_then(|value| value.get::<bool>().ok()).unwrap_or(false)
}

/// Shows on `widget` whether the row `item` is bound to is marked: its style classes are
/// `classes` and, while it is, [`MARKED`]. Bound once, when the cell is set up, so binding
/// and unbinding it need nothing.
///
/// `said_by`: the name cell's label also says so to a screen reader, in its description —
/// which is how the GUI tests read the marks. On the label: GTK 4.14 carries neither a
/// cell's own `accessible-description` nor a plain box's over to AT-SPI, and a label's it
/// does.
pub(super) fn show_mark(
    item: &gtk::ListItem,
    widget: &impl IsA<gtk::Widget>,
    classes: &'static [&'static str],
    said_by: Option<&gtk::Label>,
) {
    let widget = widget.upcast_ref::<gtk::Widget>();
    let described = said_by.map(|label| label.downgrade());
    let marked_text = tr!("a row of the file list, said by a screen reader" => "marked");
    mark_of()
        .chain_closure_with_callback(move |values| {
            let marked = is_marked(values);
            if let Some(label) = described.as_ref().and_then(|label| label.upgrade()) {
                if marked {
                    label.update_property(&[gtk::accessible::Property::Description(&marked_text)]);
                } else {
                    label.reset_property(gtk::AccessibleProperty::Description);
                }
            }
            classes
                .iter()
                .copied()
                .chain(marked.then_some(MARKED))
                .map(String::from)
                .collect::<Vec<String>>()
        })
        .bind(widget, "css-classes", Some(item));
}

/// What an operation, or a menu, is about: the rows pinned for the menu that is up, else the
/// marked rows, else the one under the cursor — but never "..", which stands for no file.
pub(super) fn subject<T: Clone>(pinned: Option<&[T]>, marked: Vec<T>, cursor: Option<T>) -> Vec<T> {
    match pinned {
        Some(pinned) => pinned.to_vec(),
        None if !marked.is_empty() => marked,
        None => cursor.into_iter().collect(),
    }
}

/// A move of the cursor with Shift held, from `from` to `to` in a list of `count` rows:
/// which rows it marks. Total Commander's way — the row it leaves is marked and the row it
/// lands on is not, so that the next press goes on from there. A `jump` (Home, End, a page)
/// that reaches an end of the list takes the end row too, and so does a move with nowhere
/// left to go.
pub(super) fn passed(from: u32, to: u32, count: u32, jump: bool) -> std::ops::Range<u32> {
    let last = count.saturating_sub(1);
    let range = if to == from {
        from..from + 1
    } else if to > from {
        from..if jump && to == last { to + 1 } else { to }
    } else {
        (if jump && to == 0 { 0 } else { to + 1 })..from + 1
    };
    range.start.min(count)..range.end.min(count)
}

/// What is kept of a list while it is read again: the marked rows and the cursor's, by
/// path, the rows themselves being replaced.
pub(super) struct Kept {
    marked: HashSet<PathBuf>,
    cursor: Option<(PathBuf, u32)>,
    /// Whether the list had the keyboard: the row that had it may be among those replaced,
    /// and with it gone the focus is nowhere by the time the cursor is put back.
    focused: bool,
}

impl FilePanel {
    /// The keys that mark, and Ctrl with the keys that move, which would otherwise move
    /// GTK's focus without the cursor.
    pub(super) fn connect_marks(&self) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |controller, key, _code, modifiers| panel.marks_key(controller, key, modifiers)
        ));
        keys.connect_key_released(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, key, _, _| {
                if matches!(key, Key::Shift_L | Key::Shift_R) {
                    panel.imp().mark_run.set(None);
                }
            }
        ));
        self.imp().column_view.add_controller(keys);

        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.announce_activation()
        ));
        self.imp().column_view.add_controller(focus);

        install_marks_css();
    }

    fn marks_key(
        &self,
        controller: &gtk::EventControllerKey,
        key: Key,
        modifiers: ModifierType,
    ) -> glib::Propagation {
        let held = modifiers & gtk::accelerator_get_default_mod_mask();
        let shift = ModifierType::SHIFT_MASK;
        let ctrl = ModifierType::CONTROL_MASK;
        if !matches!(key, Key::Shift_L | Key::Shift_R) && !held.contains(shift) {
            self.imp().mark_run.set(None);
        }

        if crate::ui::is_chord(controller, Key::a, ctrl) {
            self.mark_all(true);
            return glib::Propagation::Stop;
        }
        if crate::ui::is_chord(controller, Key::a, ctrl | shift) {
            self.mark_all(false);
            return glib::Propagation::Stop;
        }

        let searching = !self.imp().quick_search.borrow().is_empty();
        match key {
            // While a name is being typed, a space is part of it.
            Key::space if held.is_empty() && !searching => self.mark_and_go_down(),
            Key::Insert | Key::KP_Insert if held.is_empty() => {
                self.end_quick_search();
                self.mark_and_go_down();
            }
            _ => {
                let Some((to, jump)) = self.destination(key) else {
                    return glib::Propagation::Proceed;
                };
                if held == shift {
                    self.mark_on_the_way(to, jump);
                } else if held == ctrl {
                    // GTK's Ctrl+arrows move the focus and leave the selection, which is
                    // the cursor: here they are plain moves.
                    self.put_cursor(to);
                } else {
                    return glib::Propagation::Proceed;
                }
            }
        }
        glib::Propagation::Stop
    }

    /// Where `key` takes the cursor from where it is, for a key that moves it; and whether
    /// that is a jump rather than a step.
    fn destination(&self, key: Key) -> Option<(u32, bool)> {
        let count = self.imp().selection_model().n_items();
        let last = count.checked_sub(1)?;
        let from = self.cursor_position().unwrap_or(0);
        let page = self.rows_per_page();
        Some(match key {
            Key::Up | Key::KP_Up => (from.saturating_sub(1), false),
            Key::Down | Key::KP_Down => ((from + 1).min(last), false),
            Key::Page_Up | Key::KP_Page_Up => (from.saturating_sub(page), true),
            Key::Page_Down | Key::KP_Page_Down => ((from + page).min(last), true),
            Key::Home | Key::KP_Home => (0, true),
            Key::End | Key::KP_End => (last, true),
            _ => return None,
        })
    }

    /// How many rows a page key moves by: as many as the list shows, less one, so that the
    /// row left is still in sight.
    fn rows_per_page(&self) -> u32 {
        let imp = self.imp();
        let adjustment = imp.list_scroller.vadjustment();
        let count = imp.selection_model().n_items().max(1);
        let row = adjustment.upper() / f64::from(count);
        if row <= 0.0 {
            return 1;
        }
        ((adjustment.page_size() / row).floor() as u32).saturating_sub(1).max(1)
    }

    /// Insert and Space: the row under the cursor is marked, or no longer, and the cursor
    /// goes down a row.
    fn mark_and_go_down(&self) {
        let Some(position) = self.cursor_position() else { return };
        if let Some(entry) = self.row_at(position).filter(|entry| !entry.is_parent()) {
            entry.set_marked(!entry.marked());
        }
        let last = self.imp().selection_model().n_items().saturating_sub(1);
        self.put_cursor((position + 1).min(last));
    }

    /// Shift with a key that moves: the rows passed over are marked, or unmarked when the
    /// run began on a marked row.
    fn mark_on_the_way(&self, to: u32, jump: bool) {
        let imp = self.imp();
        let from = self.cursor_position().unwrap_or(0);
        let marking = match imp.mark_run.get() {
            Some(marking) => marking,
            None => {
                let marking = !self.row_at(from).is_some_and(|entry| entry.marked());
                imp.mark_run.set(Some(marking));
                marking
            }
        };
        for position in passed(from, to, imp.selection_model().n_items(), jump) {
            if let Some(entry) = self.row_at(position) {
                entry.set_marked(marking);
            }
        }
        self.put_cursor(to);
    }

    /// Marks every row, or none.
    pub(super) fn mark_all(&self, marked: bool) {
        let model = self.imp().selection_model();
        for position in 0..model.n_items() {
            if let Some(entry) = model.item(position).and_downcast::<FileEntry>() {
                entry.set_marked(marked);
            }
        }
    }

    /// Takes the marks off every row.
    pub fn clear_marks(&self) {
        self.mark_all(false);
    }

    /// Takes the marks off the rows of `paths`: what a copy has copied.
    pub fn unmark_paths(&self, paths: &[PathBuf]) {
        let paths: HashSet<&PathBuf> = paths.iter().collect();
        let model = self.imp().selection_model();
        for position in 0..model.n_items() {
            if let Some(entry) = model.item(position).and_downcast::<FileEntry>() {
                if entry.marked() && paths.contains(&entry.path()) {
                    entry.set_marked(false);
                }
            }
        }
    }

    pub(super) fn row_at(&self, position: u32) -> Option<FileEntry> {
        self.imp().selection_model().item(position).and_downcast::<FileEntry>()
    }

    /// Where the cursor is: GTK's selection.
    pub(super) fn cursor_position(&self) -> Option<u32> {
        let selected = self.imp().cursor_model().selected();
        (selected != gtk::INVALID_LIST_POSITION).then_some(selected)
    }

    /// The row under the cursor, unless it is "..".
    pub fn cursor_entry(&self) -> Option<FileEntry> {
        self.cursor_position()
            .and_then(|position| self.row_at(position))
            .filter(|entry| !entry.is_parent())
    }

    /// Puts the cursor on `position`, and the keyboard with it while the list has the
    /// keyboard: GTK moves on from its focus, and a cursor apart from it would be left
    /// behind by the next arrow. Not otherwise — giving it the focus would take the focus
    /// from wherever it is.
    pub(super) fn put_cursor(&self, position: u32) {
        self.put_cursor_focused(position, self.list_has_focus());
    }

    fn put_cursor_focused(&self, position: u32, focused: bool) {
        let imp = self.imp();
        let flags = if focused {
            gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT
        } else {
            gtk::ListScrollFlags::SELECT
        };
        imp.column_view.scroll_to(position, None, flags, None);
    }

    /// Gives the list the keyboard, on the cursor's row. The focus is grabbed first: before
    /// the window is up there are no rows to give it to, and the scroll alone does nothing.
    pub fn focus_cursor(&self) {
        let column_view = &self.imp().column_view;
        column_view.grab_focus();
        if let Some(position) = self.cursor_position() {
            column_view.scroll_to(position, None, gtk::ListScrollFlags::FOCUS, None);
        }
    }

    fn list_has_focus(&self) -> bool {
        let column_view = self.imp().column_view.get();
        self.root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| focus.is_ancestor(&column_view))
    }

    /// The marked rows, in the list's order.
    pub fn marked_entries(&self) -> Vec<FileEntry> {
        let model = self.imp().selection_model();
        (0..model.n_items())
            .filter_map(|position| model.item(position).and_downcast::<FileEntry>())
            .filter(FileEntry::marked)
            .collect()
    }

    /// What the operations act on: see [`subject`].
    pub fn targets(&self) -> Vec<FileEntry> {
        let pinned = self.imp().menu_subject.borrow();
        subject(pinned.as_deref(), self.marked_entries(), self.cursor_entry())
    }

    pub fn target_paths(&self) -> Vec<PathBuf> {
        self.targets().iter().map(FileEntry::path).collect()
    }

    /// Holds what the menu now up is about, for its items to act on — a row right-clicked
    /// beside the marks is that row alone — until it closes.
    pub(super) fn pin_subject(&self, entries: Vec<FileEntry>) {
        self.imp().menu_subject.replace(Some(entries));
    }

    pub(super) fn unpin_subject(&self) {
        self.imp().menu_subject.take();
    }

    /// The marks and the cursor, by path, before the rows are replaced.
    pub(super) fn keep_place(&self) -> Kept {
        let marked = self.marked_entries().iter().map(FileEntry::path).collect();
        let cursor = self
            .cursor_position()
            .and_then(|position| Some((self.row_at(position)?.path(), position)));
        Kept { marked, cursor, focused: self.list_has_focus() }
    }

    /// Marks again the rows whose paths were marked, and puts the cursor back on its path —
    /// or, its row gone, where it was. Not when the cursor's row is the very one it was on:
    /// that would scroll the list to it, and a change elsewhere is no reason to.
    pub(super) fn restore_place(&self, kept: Kept) {
        let model = self.imp().selection_model();
        let count = model.n_items();
        let mut cursor_at = None;
        for position in 0..count {
            let Some(entry) = model.item(position).and_downcast::<FileEntry>() else {
                continue;
            };
            let path = entry.path();
            if !kept.marked.is_empty() && kept.marked.contains(&path) {
                entry.set_marked(true);
            }
            if cursor_at.is_none() && kept.cursor.as_ref().is_some_and(|(at, _)| *at == path) {
                cursor_at = Some(position);
            }
        }
        let Some((path, was)) = kept.cursor else { return };
        if self.row_at(self.cursor_position().unwrap_or(u32::MAX)).is_some_and(|row| row.path() == path) {
            return;
        }
        let position = cursor_at.unwrap_or_else(|| was.min(count.saturating_sub(1)));
        if count > 0 {
            self.put_cursor_focused(position, kept.focused);
        }
    }

    /// Says whether this panel is the active one: the other's cursor is drawn as a frame.
    pub fn set_active(&self, active: bool) {
        if active {
            self.remove_css_class("inactive");
        } else {
            self.add_css_class("inactive");
        }
    }
}

/// The look of a mark, and of the cursor of the panel that is not active, once for the
/// whole display. A mark ([`MARKED`]) is bold and in the accent colour, as the cursor is accent-tinted
/// and the two have to be told apart on its row; the secondary columns lose their dimming,
/// or a mark would be half there. The other panel's cursor is a frame, as in Total
/// Commander: where it is still shows, and which panel the keys go to does too.
fn install_marks_css() {
    static ONCE: std::sync::Once = std::sync::Once::new();

    ONCE.call_once(|| {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let provider = gtk::CssProvider::new();
        provider.load_from_string(
            ".marked { color: @accent_color; font-weight: bold; opacity: 1; }
             .inactive columnview > listview > row:selected {
                 background-color: transparent;
                 box-shadow: inset 0 0 0 1px alpha(@accent_bg_color, .6);
             }",
        );
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_rows_come_first_then_the_marks_then_the_cursor() {
        assert_eq!(subject(Some(&["menu"]), vec!["marked"], Some("cursor")), vec!["menu"]);
        assert_eq!(subject(Some(&[] as &[&str]), vec!["marked"], Some("cursor")), Vec::<&str>::new());
        assert_eq!(subject(None, vec!["a", "b"], Some("cursor")), vec!["a", "b"]);
        assert_eq!(subject(None, vec![], Some("cursor")), vec!["cursor"]);
        assert_eq!(subject::<&str>(None, vec![], None), Vec::<&str>::new());
    }

    #[test]
    fn a_step_marks_the_row_left_and_not_the_one_landed_on() {
        assert_eq!(passed(2, 3, 10, false), 2..3);
        assert_eq!(passed(5, 4, 10, false), 5..6);
        // Onto an end row too: the next step marks it, there being nowhere further.
        assert_eq!(passed(8, 9, 10, false), 8..9);
        assert_eq!(passed(1, 0, 10, false), 1..2);
    }

    #[test]
    fn a_page_marks_the_rows_on_the_way() {
        assert_eq!(passed(2, 7, 10, true), 2..7);
        assert_eq!(passed(7, 2, 10, true), 3..8);
    }

    #[test]
    fn a_jump_to_an_end_takes_the_end_row_too() {
        // End: everything from the cursor to the last row — from the row before it as well.
        assert_eq!(passed(2, 9, 10, true), 2..10);
        assert_eq!(passed(8, 9, 10, true), 8..10);
        // Home: everything from the first row to the cursor.
        assert_eq!(passed(7, 0, 10, true), 0..8);
        assert_eq!(passed(1, 0, 10, true), 0..2);
    }

    #[test]
    fn with_nowhere_to_go_the_row_itself_is_marked() {
        assert_eq!(passed(9, 9, 10, false), 9..10);
        assert_eq!(passed(0, 0, 10, false), 0..1);
        assert_eq!(passed(9, 9, 10, true), 9..10);
    }

    #[test]
    fn an_empty_list_marks_nothing() {
        assert!(passed(0, 0, 0, false).is_empty());
    }
}
