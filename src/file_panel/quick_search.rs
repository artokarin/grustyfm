// SPDX-License-Identifier: GPL-3.0-or-later

//! Finding a name by typing it in the list — Total Commander's quick search. The cursor
//! goes to the first row whose name begins with what has been typed, ↓ and ↑ to the next
//! and the previous such row, and the row it lands on is selected, so that F5 and the rest
//! act on it.
//!
//! The keyboard stays in the list throughout: what has been typed is shown in a field
//! under it that never takes the focus, so the found row keeps its focus ring. The price is
//! that no input method is involved — a character is the one its key gives, as for `/` and
//! `~`, which start a path — so dead keys and IMEs compose nothing here. Letters of any
//! layout do arrive.

use glib::subclass::prelude::*;
use gtk::gdk::{Key, ModifierType};
use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::file_entry::FileEntry;

use super::sorting::name_key;
use super::FilePanel;

/// Where to look for a match, from the row the search is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    /// That row, while it still matches; else the first match from the top.
    Here,
    /// The next match below it.
    Next,
    /// The nearest match above it.
    Previous,
}

/// The row a search goes to, by position.
///
/// `keys` are the rows' names as the sort compares them (`name_key`), `None` for a row no
/// search finds — "..". `typed` has been through `name_key` too, so case means the same
/// here as in the order of the list. `from` is the row the search is on, if any. Nothing
/// wraps round: past the last match is no match, as in GTK's old tree view.
pub(super) fn find(
    keys: &[Option<&str>],
    typed: &str,
    from: Option<usize>,
    look: Look,
) -> Option<usize> {
    let matches = |at: &usize| keys[*at].is_some_and(|key| key.starts_with(typed));
    match (look, from) {
        (Look::Here, Some(at)) if at < keys.len() && matches(&at) => Some(at),
        (Look::Here, _) | (Look::Next, None) => (0..keys.len()).find(matches),
        (Look::Next, Some(at)) => (at + 1..keys.len()).find(matches),
        (Look::Previous, Some(at)) => (0..at.min(keys.len())).rev().find(matches),
        (Look::Previous, None) => (0..keys.len()).rev().find(matches),
    }
}

/// A key that only changes what the next one types: Shift on the way to a capital, a switch
/// of layout halfway through a name. The event says so for the keys in the modifier map;
/// the layout switches are named as well, since how a backend reports them varies.
fn only_modifies(controller: &gtk::EventControllerKey, key: Key) -> bool {
    let flagged = controller
        .current_event()
        .and_then(|event| event.downcast::<gdk::KeyEvent>().ok())
        .is_some_and(|event| event.is_modifier());
    flagged
        || matches!(
            key,
            Key::ISO_Next_Group
                | Key::ISO_Prev_Group
                | Key::ISO_First_Group
                | Key::ISO_Last_Group
                | Key::ISO_Level3_Shift
                | Key::ISO_Level5_Shift
                | Key::Caps_Lock
                | Key::Num_Lock
        )
}

impl FilePanel {
    /// Wires the search to the list: its keys, and what ends it.
    pub(super) fn connect_quick_search(&self) {
        let imp = self.imp();

        // Capture: the list view takes ↑, ↓ and Enter in the bubble phase, before a
        // controller on the column view would see them.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |controller, key, _, modifier| panel.quick_search_key(controller, key, modifier)
        ));
        imp.column_view.add_controller(keys);

        // Tab, Ctrl+L, a dialog: the keyboard is elsewhere, and so is the user.
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.end_quick_search()
        ));
        imp.column_view.add_controller(focus);

        // A click puts the cursor somewhere of its own. Claims nothing, so the click goes on.
        let click = gtk::GestureClick::new();
        click.set_button(0);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, _n_press, _x, _y| panel.end_quick_search()
        ));
        imp.column_view.add_controller(click);
    }

    /// A key pressed in the list, as the search sees it.
    ///
    /// A character starts a search or goes on with it; while one is on, Backspace, ↓, ↑ and
    /// Escape are its own, and any other key ends it and then does what it always does —
    /// Enter opens the row found.
    fn quick_search_key(
        &self,
        controller: &gtk::EventControllerKey,
        key: Key,
        modifier: ModifierType,
    ) -> glib::Propagation {
        if only_modifies(controller, key) {
            return glib::Propagation::Proceed;
        }
        let imp = self.imp();
        let searching = !imp.quick_search.borrow().is_empty();
        let held = modifier & gtk::accelerator_get_default_mod_mask();

        // Shift is how a capital is typed; Ctrl, Alt and Super make a shortcut.
        let shortcut = !(held & !ModifierType::SHIFT_MASK).is_empty();
        let character = key.to_unicode().filter(|c| !c.is_control() && !shortcut);
        if let Some(character) = character {
            match character {
                // A path, which the list's other controller starts: no name has a slash.
                '/' => {
                    self.end_quick_search();
                    return glib::Propagation::Proceed;
                }
                // A path too, unless a name is under way — "~$report.docx". No name
                // begins with a space.
                '~' | ' ' if !searching => return glib::Propagation::Proceed,
                _ => {
                    imp.quick_search.borrow_mut().push(character);
                    self.quick_search_go(Look::Here);
                    return glib::Propagation::Stop;
                }
            }
        }
        if !searching {
            return glib::Propagation::Proceed;
        }

        match key {
            Key::BackSpace if held.is_empty() => {
                let emptied = {
                    let mut typed = imp.quick_search.borrow_mut();
                    typed.pop();
                    typed.is_empty()
                };
                if emptied {
                    self.end_quick_search();
                } else {
                    self.quick_search_go(Look::Here);
                }
            }
            Key::Down | Key::KP_Down if held.is_empty() => self.quick_search_go(Look::Next),
            Key::Up | Key::KP_Up if held.is_empty() => self.quick_search_go(Look::Previous),
            Key::Escape => self.end_quick_search(),
            _ => {
                self.end_quick_search();
                return glib::Propagation::Proceed;
            }
        }
        glib::Propagation::Stop
    }

    /// Puts the cursor on the match `look` names, selected, and shows what has been typed —
    /// marked when nothing matches, the cursor then staying where it is.
    fn quick_search_go(&self, look: Look) {
        let imp = self.imp();
        let model = imp.selection_model();
        let rows: Vec<Option<FileEntry>> = (0..model.n_items())
            .map(|i| model.item(i).and_downcast::<FileEntry>())
            .collect();
        let keys: Vec<Option<&str>> = rows
            .iter()
            .map(|row| {
                row.as_ref()
                    .filter(|entry| !entry.is_parent())
                    .map(|entry| entry.data().sort_key.as_str())
            })
            .collect();
        // Held as the row itself, not its position: a list sorted by type is sorted again
        // when the types learnt from the contents arrive, and that can be mid-search.
        let from = imp
            .quick_search_at
            .borrow()
            .as_ref()
            .and_then(|at| rows.iter().position(|row| row.as_ref() == Some(at)));
        let typed = name_key(&imp.quick_search.borrow());

        let found = find(&keys, &typed, from, look);
        if let Some(position) = found {
            imp.column_view.scroll_to(
                position as u32,
                None,
                gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT,
                None,
            );
            imp.quick_search_at.replace(rows[position].clone());
        }

        let field = &imp.quick_search_field;
        field.set_text(&imp.quick_search.borrow());
        field.set_visible(true);
        let invalid = if found.is_some() {
            field.remove_css_class("error");
            gtk::AccessibleInvalidState::False
        } else {
            field.add_css_class("error");
            gtk::AccessibleInvalidState::True
        };
        field.update_state(&[gtk::accessible::State::Invalid(invalid)]);
    }

    /// Ends the search, if one is on; the cursor and the selection stay where it left them.
    pub(super) fn end_quick_search(&self) {
        let imp = self.imp();
        imp.quick_search.borrow_mut().clear();
        imp.quick_search_at.replace(None);
        imp.quick_search_field.set_visible(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of a listing as `find` sees them: ".." first, then the names' keys.
    fn listing(names: &[&str]) -> Vec<Option<String>> {
        std::iter::once(None)
            .chain(names.iter().map(|name| Some(name_key(name))))
            .collect()
    }

    fn find_in(
        rows: &[Option<String>],
        typed: &str,
        from: Option<usize>,
        look: Look,
    ) -> Option<usize> {
        let keys: Vec<Option<&str>> = rows.iter().map(Option::as_deref).collect();
        find(&keys, &name_key(typed), from, look)
    }

    #[test]
    fn the_first_name_that_begins_so_from_the_top() {
        let rows = listing(&["bin", "box", "alpha.txt", "beta.txt"]);
        assert_eq!(find_in(&rows, "b", None, Look::Here), Some(1));
        assert_eq!(find_in(&rows, "be", None, Look::Here), Some(4));
        assert_eq!(find_in(&rows, "a", None, Look::Here), Some(3));
    }

    #[test]
    fn only_the_beginning_counts() {
        let rows = listing(&["2024-report.pdf", "report.txt"]);
        assert_eq!(find_in(&rows, "rep", None, Look::Here), Some(2));
        assert_eq!(find_in(&rows, "port", None, Look::Here), None);
    }

    #[test]
    fn the_parent_row_is_never_found() {
        let rows = listing(&["...hidden"]);
        assert_eq!(find_in(&rows, ".", None, Look::Here), Some(1));
        assert_eq!(find_in(&listing(&[]), ".", None, Look::Here), None);
    }

    #[test]
    fn case_does_not_matter_in_any_alphabet() {
        let rows = listing(&["Beta2.log", "Отчёт.odt"]);
        assert_eq!(find_in(&rows, "beta", None, Look::Here), Some(1));
        assert_eq!(find_in(&rows, "BETA", None, Look::Here), Some(1));
        assert_eq!(find_in(&rows, "от", None, Look::Here), Some(2));
        assert_eq!(find_in(&rows, "ОТЧЁ", None, Look::Here), Some(2));
    }

    #[test]
    fn the_row_it_is_on_stays_while_it_still_matches() {
        let rows = listing(&["bin", "box", "beta.txt"]);
        // ↓ took it from "bin" to "beta.txt"; "be" still fits there.
        assert_eq!(find_in(&rows, "be", Some(3), Look::Here), Some(3));
        // "bo" does not: back to the first that does.
        assert_eq!(find_in(&rows, "bo", Some(3), Look::Here), Some(2));
    }

    #[test]
    fn down_and_up_walk_the_matches_and_stop_at_the_ends() {
        let rows = listing(&["bin", "alpha.txt", "box", "beta.txt"]);
        assert_eq!(find_in(&rows, "b", Some(1), Look::Next), Some(3));
        assert_eq!(find_in(&rows, "b", Some(3), Look::Next), Some(4));
        assert_eq!(find_in(&rows, "b", Some(4), Look::Next), None);
        assert_eq!(find_in(&rows, "b", Some(4), Look::Previous), Some(3));
        assert_eq!(find_in(&rows, "b", Some(1), Look::Previous), None);
    }

    #[test]
    fn a_row_gone_from_the_list_starts_from_an_end() {
        let rows = listing(&["bin", "box"]);
        assert_eq!(find_in(&rows, "b", None, Look::Next), Some(1));
        assert_eq!(find_in(&rows, "b", None, Look::Previous), Some(2));
    }

    #[test]
    fn nothing_matches() {
        let rows = listing(&["bin", "box"]);
        assert_eq!(find_in(&rows, "bz", None, Look::Here), None);
        assert_eq!(find_in(&rows, "bz", Some(1), Look::Here), None);
        assert_eq!(find_in(&rows, "bz", Some(1), Look::Next), None);
    }
}
