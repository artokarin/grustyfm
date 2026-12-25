// SPDX-License-Identifier: GPL-3.0-or-later

//! Marking files, as Total Commander and Midnight Commander do: the cursor is one thing and
//! the marks another, and the operations take what is marked — or, with nothing marked, the
//! row under the cursor.
//!
//! The cursor is GTK's selection: the list's model is a `GtkSingleSelection`, so the bar a
//! click or an arrow moves is drawn and moved by GTK, and a double click and a drag start
//! from it as they always did. The marks are the rows' own ([`FileEntry::marked`]), shown
//! by the cells through an expression bound when they are set up — bold, in the colour
//! [`mark_color`](super::mark_color) gives `marked`. They outlive what a selection would
//! not: a refresh of the folder and a change made elsewhere carry them over by path, and
//! switching panels leaves both panels' marks and cursors alone. Going to another folder drops them; a
//! completed copy takes them off what it copied.
//!
//! The keys are taken in the capture phase, on the column view: the list view inside it
//! takes the arrows in the bubble phase, before a controller on the column view would see
//! them.

use glib::subclass::prelude::*;
use gtk::gdk::{Key, ModifierType};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::collections::HashSet;
use std::path::PathBuf;
use tr::tr;

use crate::file_entry::FileEntry;
use crate::name_pattern::{Pattern, in_group, turned_by_inverting};

use super::FilePanel;
use super::mark_color::install_marks_css;

/// The style class a marked row's cells carry.
const MARKED: &str = "marked";

/// How rows are picked for an operation: [`SelectionStyle`].
pub const SELECTION_STYLE_KEY: &str = "selection-style";
/// Whether a plain click takes the marks off.
pub const CLICK_CLEARS_MARKS_KEY: &str = "click-clears-marks";

/// How rows are picked for an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionStyle {
    /// The cursor apart from the marks, as in Total Commander and Midnight Commander.
    #[default]
    Marks,
    /// The cursor selects, and the selection is acted on, as in Nautilus.
    Selection,
}

impl SelectionStyle {
    /// In the order the preferences offer them.
    pub const ALL: [SelectionStyle; 2] = [SelectionStyle::Marks, SelectionStyle::Selection];

    /// An unknown value is the default: the schema's choices keep one from being stored.
    pub fn from_setting(value: &str) -> Self {
        match value {
            "selection" => SelectionStyle::Selection,
            _ => SelectionStyle::Marks,
        }
    }

    pub fn setting(self) -> &'static str {
        match self {
            SelectionStyle::Marks => "marks",
            SelectionStyle::Selection => "selection",
        }
    }
}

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

/// The rows a move of the cursor with Shift held, from `from` to `to` in a list of `count`
/// rows, turns over — marks the unmarked and unmarks the marked, as Midnight Commander's
/// Shift does. Think of the cursor as standing at the top edge of its row: going down, it
/// passes over its own row and those below up to the one it lands on; going up, over the
/// rows above up to and with the one it lands on. So a step up takes back exactly what the
/// step down before it did, whatever came in between — Shift let go or not — and the other
/// way round. A jump down to the last row (End, a page that reaches it) takes that row too,
/// and a press against an end turns over the row the cursor is on.
pub(super) fn turned_over(from: u32, to: u32, count: u32, jump: bool) -> std::ops::Range<u32> {
    let last = count.saturating_sub(1);
    let range = if to > from {
        from..if jump && to == last { to + 1 } else { to }
    } else if to < from {
        to..from
    } else {
        from..from + 1
    };
    range.start.min(count)..range.end.min(count)
}

/// What is kept of a list while it is read again: the marked rows and the cursor's, by
/// path, the rows themselves being replaced.
pub(super) struct Kept {
    marked: HashSet<PathBuf>,
    /// The cursor's row — the object itself, not only its path — and its position.
    cursor: Option<(FileEntry, u32)>,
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
        self.imp().column_view.add_controller(keys);

        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.announce_activation()
        ));
        self.imp().column_view.add_controller(focus);

        self.connect_mark_clicks();
    }

    /// The mouse: Ctrl and Shift with the left button mark — Shift unmarks, begun on a marked
    /// row, as with the keys — as in Total Commander; a plain
    /// click takes the marks off, with `click-clears-marks`; the middle button marks.
    ///
    /// The left button's gesture acts on the release, and claims nothing: the row's own
    /// gesture still moves the cursor on the press, and a press that becomes a drag never
    /// releases here at all — the drag has it. Where the cursor was is taken on the press,
    /// before the row's gesture moves it, for Shift to mark from. The middle button's is
    /// claimed on the press, in the capture phase: the row's own gesture takes any button,
    /// and in Nautilus's way would select the row alone.
    fn connect_mark_clicks(&self) {
        let imp = self.imp();
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, _, _, _| panel.imp().cursor_at_press.set(panel.cursor_position())
        ));
        click.connect_released(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |gesture, n_press, x, y| {
                let held = gesture.current_event_state() & gtk::accelerator_get_default_mod_mask();
                panel.marking_click(held, n_press, x, y);
            }
        ));
        imp.column_view.add_controller(click);

        let middle = gtk::GestureClick::new();
        middle.set_button(gdk::BUTTON_MIDDLE);
        middle.set_propagation_phase(gtk::PropagationPhase::Capture);
        middle.connect_pressed(|gesture, _, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
        });
        middle.connect_released(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, _, x, y| panel.toggle_at(x, y)
        ));
        imp.column_view.add_controller(middle);
    }

    /// A left click let go at `(x, y)` with `held` down.
    fn marking_click(&self, held: ModifierType, n_press: i32, x: f64, y: f64) {
        if self.selection_style() != SelectionStyle::Marks {
            return;
        }
        let spot = self.spot_at(x, y);
        let ctrl = ModifierType::CONTROL_MASK;
        let shift = ModifierType::SHIFT_MASK;
        if held == ctrl {
            self.toggle_at(x, y);
        } else if held == shift {
            if let super::context_menu::Spot::Row(to) = spot {
                let from = self.imp().cursor_at_press.get().unwrap_or(to);
                // As Shift with the keys that move: begun on a marked row, it unmarks.
                let marking = !self.row_at(from).is_some_and(|entry| entry.marked());
                for position in from.min(to)..=from.max(to) {
                    if let Some(entry) = self.row_at(position) {
                        entry.set_marked(marking);
                    }
                }
                self.put_cursor(to);
            }
        } else if held.is_empty() && n_press == 1 && self.click_clears_marks() {
            self.clear_marks();
        }
    }

    /// Marks the row at `(x, y)`, or no longer, and puts the cursor on it — or, in
    /// Nautilus's way, adds it to the selection or takes it out. Not "..", nor empty space.
    fn toggle_at(&self, x: f64, y: f64) {
        let super::context_menu::Spot::Row(position) = self.spot_at(x, y) else {
            return;
        };
        let Some(entry) = self.row_at(position).filter(|entry| !entry.is_parent()) else {
            return;
        };
        match self.selection_style() {
            SelectionStyle::Marks => {
                entry.set_marked(!entry.marked());
                self.imp().column_view.scroll_to(
                    position,
                    None,
                    gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT,
                    None,
                );
            }
            SelectionStyle::Selection => {
                let model = self.imp().multi_model();
                if model.is_selected(position) {
                    model.unselect_item(position);
                } else {
                    model.select_item(position, false);
                }
                self.imp().column_view.scroll_to(position, None, gtk::ListScrollFlags::FOCUS, None);
            }
        }
    }

    fn click_clears_marks(&self) -> bool {
        self.imp().settings.get().is_some_and(|settings| settings.boolean(CLICK_CLEARS_MARKS_KEY))
    }

    pub(super) fn selection_style(&self) -> SelectionStyle {
        self.imp().selection_style.get()
    }

    /// Follows `selection-style`, and the look of a mark follows `mark-color`.
    pub(super) fn connect_selection_style(&self, settings: &gio::Settings) {
        self.apply_selection_style(SelectionStyle::from_setting(
            &settings.string(SELECTION_STYLE_KEY),
        ));
        settings.connect_changed(
            Some(SELECTION_STYLE_KEY),
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |settings, key| {
                    panel
                        .apply_selection_style(SelectionStyle::from_setting(&settings.string(key)));
                }
            ),
        );
        install_marks_css(settings);
    }

    /// Hands the view the model `style` asks for. Nothing marked or selected survives the
    /// change: what one way picked means nothing to the other.
    fn apply_selection_style(&self, style: SelectionStyle) {
        let imp = self.imp();
        let had_focus = self.list_has_focus();
        self.clear_marks();
        imp.multi_model().unselect_all();
        imp.selection_style.set(style);
        imp.column_view.set_model(Some(&imp.selection_model()));
        if had_focus {
            self.focus_cursor();
        }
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
        // Nautilus's way keeps GTK's keys, Insert aside: select, and on to the next row.
        if self.selection_style() == SelectionStyle::Selection {
            if matches!(key, Key::Insert | Key::KP_Insert) && held.is_empty() {
                self.end_quick_search();
                self.select_and_go_down();
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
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

    /// Insert in Nautilus's way: the row the keyboard is on joins the selection, and the
    /// keyboard goes down a row, the selection staying as it is. Joins, not toggles: an
    /// arrow there selects the row it arrives on, and a toggle would take off the very row
    /// the user came to add. Ctrl+click takes one off.
    fn select_and_go_down(&self) {
        let imp = self.imp();
        let Some(position) = self.focused_position() else { return };
        let model = imp.multi_model();
        if !self.row_at(position).is_some_and(|entry| entry.is_parent()) {
            model.select_item(position, false);
        }
        let last = model.n_items().saturating_sub(1);
        imp.column_view.scroll_to(
            (position + 1).min(last),
            None,
            gtk::ListScrollFlags::FOCUS,
            None,
        );
    }

    /// Shift with a key that moves: the rows passed over are turned over (see
    /// [`turned_over`]), and the cursor moves on.
    fn mark_on_the_way(&self, to: u32, jump: bool) {
        let count = self.imp().selection_model().n_items();
        let from = self.cursor_position().unwrap_or(0);
        for position in turned_over(from, to, count, jump) {
            if let Some(entry) = self.row_at(position) {
                entry.set_marked(!entry.marked());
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

    /// How many rows the group `pattern` makes takes: the count under the group dialog's
    /// field. The names are in memory, so this is a walk of the list and nothing more.
    pub fn count_group(&self, pattern: &Pattern, files_only: bool) -> u32 {
        let model = self.imp().selection_model();
        let count = (0..model.n_items())
            .filter_map(|position| model.item(position).and_downcast::<FileEntry>())
            .filter(|entry| {
                in_group(&entry.name(), entry.is_dir(), entry.is_parent(), files_only, pattern)
            })
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// Num+ and Num−: the group `pattern` makes is marked, or its marks taken off; the
    /// other rows keep theirs, as in Total Commander. The cursor stays where it is.
    pub fn mark_group(&self, pattern: &Pattern, files_only: bool, mark: bool) {
        self.change_rows(|entry, _| {
            in_group(&entry.name(), entry.is_dir(), entry.is_parent(), files_only, pattern)
                .then_some(mark)
        });
    }

    /// Num*: every row a group could take is turned over — with `files_only`, the folders'
    /// marks stay as they are.
    pub fn invert_marks(&self, files_only: bool) {
        self.change_rows(|entry, now| {
            turned_by_inverting(entry.is_dir(), entry.is_parent(), files_only).then_some(!now)
        });
    }

    /// Sets each row as `decide` says, from the row and whether it is picked now; `None`
    /// leaves it. In Nautilus's way the picking is the selection, changed in one go: a
    /// row at a time, each change would be a signal and a redraw of its own.
    fn change_rows(&self, decide: impl Fn(&FileEntry, bool) -> Option<bool>) {
        let imp = self.imp();
        if self.selection_style() == SelectionStyle::Selection {
            let model = imp.multi_model();
            let selected = gtk::Bitset::new_empty();
            let mask = gtk::Bitset::new_empty();
            for position in 0..model.n_items() {
                let Some(entry) = model.item(position).and_downcast::<FileEntry>() else {
                    continue;
                };
                if let Some(picked) = decide(&entry, model.is_selected(position)) {
                    mask.add(position);
                    if picked {
                        selected.add(position);
                    }
                }
            }
            model.set_selection(&selected, &mask);
            return;
        }
        let model = imp.selection_model();
        for position in 0..model.n_items() {
            if let Some(entry) = model.item(position).and_downcast::<FileEntry>()
                && let Some(marked) = decide(&entry, entry.marked())
            {
                entry.set_marked(marked);
            }
        }
    }

    /// Marks the rows of `paths`, leaving the others as they are.
    pub fn mark_paths(&self, paths: &[PathBuf]) {
        let paths: HashSet<&PathBuf> = paths.iter().collect();
        self.change_rows(|entry, _| {
            (!entry.is_parent() && paths.contains(&entry.path())).then_some(true)
        });
    }

    /// Takes the marks off the rows of `paths`: what a copy has copied.
    pub fn unmark_paths(&self, paths: &[PathBuf]) {
        let paths: HashSet<&PathBuf> = paths.iter().collect();
        let model = self.imp().selection_model();
        for position in 0..model.n_items() {
            if let Some(entry) = model.item(position).and_downcast::<FileEntry>()
                && entry.marked()
                && paths.contains(&entry.path())
            {
                entry.set_marked(false);
            }
        }
    }

    pub(super) fn row_at(&self, position: u32) -> Option<FileEntry> {
        self.imp().selection_model().item(position).and_downcast::<FileEntry>()
    }

    /// Where the cursor is: GTK's selection — in Nautilus's way, the keyboard's row, while
    /// the list has it.
    pub(super) fn cursor_position(&self) -> Option<u32> {
        match self.selection_style() {
            SelectionStyle::Marks => {
                let selected = self.imp().cursor_model().selected();
                (selected != gtk::INVALID_LIST_POSITION).then_some(selected)
            }
            SelectionStyle::Selection => self.focused_position(),
        }
    }

    /// The row F3, F4 and F2 take: the one under the cursor, unless it is ".." — in
    /// Nautilus's way, the first one selected.
    pub fn cursor_entry(&self) -> Option<FileEntry> {
        match self.selection_style() {
            SelectionStyle::Marks => self
                .cursor_position()
                .and_then(|position| self.row_at(position))
                .filter(|entry| !entry.is_parent()),
            SelectionStyle::Selection => self.selected_entries().into_iter().next(),
        }
    }

    /// Nautilus's selection, in the list's order, without "..".
    pub(super) fn selected_entries(&self) -> Vec<FileEntry> {
        let model = self.imp().multi_model();
        let selection = model.selection();
        (0..model.n_items())
            .filter(|&position| selection.contains(position))
            .filter_map(|position| self.row_at(position))
            .filter(|entry| !entry.is_parent())
            .collect()
    }

    /// Puts the cursor on `position`, and the keyboard with it while the list has the
    /// keyboard: GTK moves on from its focus, and a cursor apart from it would be left
    /// behind by the next arrow. Not otherwise — giving it the focus would take the focus
    /// from wherever it is.
    pub(super) fn put_cursor(&self, position: u32) {
        self.put_cursor_focused(position, self.list_has_focus());
    }

    fn put_cursor_focused(&self, position: u32, focused: bool) {
        if focused {
            self.put_keyboard(position, gtk::ListScrollFlags::SELECT);
        } else {
            let column_view = &self.imp().column_view;
            column_view.scroll_to(position, None, gtk::ListScrollFlags::SELECT, None);
        }
    }

    /// Puts the keyboard on the row at `position`, with whatever else `flags` ask for.
    ///
    /// The scroll moves the keyboard only while the list holds it in an active window, and
    /// it may hold neither: the row it was on may be one just replaced, and the window not
    /// active — another of the application's has the keyboard, or is closing and has not
    /// handed it back yet. The keyboard then came back to the first widget that takes it,
    /// the volumes dropdown, and no arrow moved the cursor any more. The scroll puts the
    /// list's own focus on the row all the same, and the grab after it gives the row the
    /// window's, which is not the same as taking the keyboard from another window.
    pub(super) fn put_keyboard(&self, position: u32, flags: gtk::ListScrollFlags) {
        let column_view = &self.imp().column_view;
        column_view.scroll_to(position, None, flags | gtk::ListScrollFlags::FOCUS, None);
        column_view.grab_focus();
    }

    /// Has a menu of the panel's, hanging from the button `owner`, give the keyboard back to
    /// the list when it is closed: see [`crate::ui::keyboard_back`]. This panel's, whichever
    /// had it before: a button of a panel pressed is that panel turned to, as in Total
    /// Commander.
    pub(super) fn keyboard_back_from(
        &self,
        popover: &impl IsA<gtk::Popover>,
        owner: &impl IsA<gtk::Widget>,
    ) {
        crate::ui::keyboard_back(
            popover,
            owner,
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move || panel.focus_cursor()
            ),
        );
    }

    /// Gives the list the keyboard, on the cursor's row. The focus is grabbed first: before
    /// the window is up there are no rows to give it to, and the scroll alone does nothing.
    /// In Nautilus's way a panel arrived in with nothing selected selects its first row, as
    /// Tab always did there: that is what shows which panel the keys go to.
    pub fn focus_cursor(&self) {
        let imp = self.imp();
        imp.column_view.grab_focus();
        match self.selection_style() {
            SelectionStyle::Marks => {
                if let Some(position) = self.cursor_position() {
                    imp.column_view.scroll_to(position, None, gtk::ListScrollFlags::FOCUS, None);
                }
            }
            SelectionStyle::Selection => {
                let model = imp.multi_model();
                if model.selection().is_empty() && model.n_items() > 0 {
                    model.select_item(0, false);
                }
            }
        }
    }

    /// Gives the list the keyboard as its first rows come in after the window: given before that
    /// (`AppWindow::new`), it went nowhere, and GTK handed it to a button as the window came up.
    /// Not if the user has put it somewhere since — into a field, a menu, the other panel.
    pub(super) fn take_keyboard_for_the_first_rows(&self) {
        let taken = self.root().and_then(|root| root.focus()).is_some_and(|focus| {
            focus.is::<gtk::Editable>() || focus.ancestor(gtk::Popover::static_type()).is_some()
        });
        if !taken && !self.has_css_class("inactive") {
            self.focus_cursor();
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

    /// What the operations act on: see [`subject`]. In Nautilus's way, the selection.
    pub fn targets(&self) -> Vec<FileEntry> {
        let pinned = self.imp().menu_subject.borrow();
        match self.selection_style() {
            SelectionStyle::Marks => {
                subject(pinned.as_deref(), self.marked_entries(), self.cursor_entry())
            }
            SelectionStyle::Selection => subject(pinned.as_deref(), self.selected_entries(), None),
        }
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

    /// The marks — or Nautilus's selection — and the cursor, by path, before the rows are
    /// replaced.
    pub(super) fn keep_place(&self) -> Kept {
        let picked = match self.selection_style() {
            SelectionStyle::Marks => self.marked_entries(),
            SelectionStyle::Selection => self.selected_entries(),
        };
        let marked = picked.iter().map(FileEntry::path).collect();
        let cursor =
            self.cursor_position().and_then(|position| Some((self.row_at(position)?, position)));
        Kept { marked, cursor, focused: self.list_has_focus() }
    }

    /// Marks again the rows whose paths were marked, and puts the cursor back on its path —
    /// or, its row gone, where it was. Not when the cursor's row is the very one it was on,
    /// the same object: that would scroll the list to it, and a change elsewhere is no
    /// reason to. A row read afresh is a new object even at the same path and position, and
    /// the keyboard did not stay on it: with every row replaced, GTK's selection kept its
    /// position while its focus went to the first row, "..", and the arrows went on from
    /// there.
    pub(super) fn restore_place(&self, kept: Kept) {
        let model = self.imp().selection_model();
        let count = model.n_items();
        let cursor_path = kept.cursor.as_ref().map(|(row, _)| row.path());
        let mut cursor_at = None;
        for position in 0..count {
            let Some(entry) = model.item(position).and_downcast::<FileEntry>() else {
                continue;
            };
            let path = entry.path();
            if !kept.marked.is_empty() && kept.marked.contains(&path) {
                match self.selection_style() {
                    SelectionStyle::Marks => entry.set_marked(true),
                    SelectionStyle::Selection => {
                        self.imp().multi_model().select_item(position, false);
                    }
                }
            }
            if cursor_at.is_none() && cursor_path.as_ref() == Some(&path) {
                cursor_at = Some(position);
            }
        }
        let Some((row, was)) = kept.cursor else { return };
        // A list without the keyboard has no focus to lose: a row of the same path will do.
        let in_place = |now: FileEntry| now == row || (!kept.focused && now.path() == row.path());
        if self.row_at(self.cursor_position().unwrap_or(u32::MAX)).is_some_and(in_place) {
            return;
        }
        let position = cursor_at.unwrap_or_else(|| was.min(count.saturating_sub(1)));
        if count == 0 {
            return;
        }
        match self.selection_style() {
            SelectionStyle::Marks => self.put_cursor_focused(position, kept.focused),
            // GTK's cursor is its focus there, and putting it back takes the keyboard.
            SelectionStyle::Selection if kept.focused => {
                self.put_keyboard(position, gtk::ListScrollFlags::empty());
            }
            SelectionStyle::Selection => {}
        }
    }

    /// Says whether this panel is the active one: the other's cursor is drawn as a frame. In
    /// Nautilus's way the other's selection goes, as it always did there — it is what tells
    /// the panels apart.
    pub fn set_active(&self, active: bool) {
        if active {
            self.remove_css_class("inactive");
        } else {
            self.add_css_class("inactive");
            if self.selection_style() == SelectionStyle::Selection {
                self.imp().multi_model().unselect_all();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_rows_come_first_then_the_marks_then_the_cursor() {
        assert_eq!(subject(Some(&["menu"]), vec!["marked"], Some("cursor")), vec!["menu"]);
        assert_eq!(
            subject(Some(&[] as &[&str]), vec!["marked"], Some("cursor")),
            Vec::<&str>::new()
        );
        assert_eq!(subject(None, vec!["a", "b"], Some("cursor")), vec!["a", "b"]);
        assert_eq!(subject(None, vec![], Some("cursor")), vec!["cursor"]);
        assert_eq!(subject::<&str>(None, vec![], None), Vec::<&str>::new());
    }

    #[test]
    fn a_step_down_turns_over_the_row_left_and_a_step_up_the_row_landed_on() {
        assert_eq!(turned_over(1, 2, 10, false), 1..2);
        assert_eq!(turned_over(2, 1, 10, false), 1..2);
    }

    #[test]
    fn a_step_back_turns_over_what_the_step_before_did() {
        // Down three from row 1: rows 1, 2 and 3, the cursor on 4 — then up: row 3 again.
        let down: Vec<u32> =
            (1..4).flat_map(|from| turned_over(from, from + 1, 10, false)).collect();
        assert_eq!(down, vec![1, 2, 3]);
        assert_eq!(turned_over(4, 3, 10, false), 3..4);
        // And up first, then down: the same rows back.
        assert_eq!(turned_over(5, 4, 10, false), 4..5);
        assert_eq!(turned_over(4, 5, 10, false), 4..5);
    }

    #[test]
    fn a_page_turns_over_the_rows_on_the_way() {
        assert_eq!(turned_over(2, 7, 10, true), 2..7);
        assert_eq!(turned_over(7, 2, 10, true), 2..7);
    }

    #[test]
    fn the_ends_of_the_list() {
        // End: from the cursor's row to the last, that one too.
        assert_eq!(turned_over(2, 9, 10, true), 2..10);
        // A step down onto the last row is a step like any other.
        assert_eq!(turned_over(8, 9, 10, false), 8..9);
        // Home: every row above the cursor's.
        assert_eq!(turned_over(7, 0, 10, true), 0..7);
        // Pressed against an end: the row the cursor is on.
        assert_eq!(turned_over(9, 9, 10, false), 9..10);
        assert_eq!(turned_over(0, 0, 10, false), 0..1);
    }

    #[test]
    fn the_settings_read_back_as_they_were_written() {
        for style in SelectionStyle::ALL {
            assert_eq!(SelectionStyle::from_setting(style.setting()), style);
        }
        assert_eq!(SelectionStyle::from_setting("whatever"), SelectionStyle::Marks);
    }

    #[test]
    fn an_empty_list_marks_nothing() {
        assert!(turned_over(0, 0, 0, true).is_empty());
    }
}
