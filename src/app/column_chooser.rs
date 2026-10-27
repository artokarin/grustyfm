// SPDX-License-Identifier: GPL-3.0-or-later

//! The preferences page of the file list: how dates and permissions read, whether a
//! header click needs Ctrl, and which columns are shown in what order — Nautilus's "Visible Columns", with a
//! switch per column and the order changed by dragging a row or from its menu.
//!
//! The page writes the settings and nothing else; the panels follow them on their own
//! (see `file_panel::columns`). The rows are built afresh whenever the order changes,
//! from here or from anywhere else.

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tr::tr;

use crate::file_panel::columns::{
    self, layout, Column, FULL_DATES_KEY, NUMERIC_PERMISSIONS_KEY, ORDER_KEY, VISIBLE_KEY,
};
use crate::file_panel::sorting::NEEDS_CTRL_KEY;
use crate::file_panel::{
    MarkColor, SelectionStyle, CLICK_CLEARS_MARKS_KEY, MARK_COLOR_KEY, SELECTION_STYLE_KEY,
};

/// Where a column goes from the menu of its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
    Top,
    Up,
    Down,
    Bottom,
}

/// The order with `column` put at `to`, the rest keeping theirs.
fn moved(order: &[Column], column: Column, to: usize) -> Vec<Column> {
    let mut order: Vec<Column> = order.iter().copied().filter(|other| *other != column).collect();
    order.insert(to.min(order.len()), column);
    order
}

/// Where `step` takes the column at `from` in a list of `len`, if it goes anywhere.
fn target(from: usize, len: usize, step: Move) -> Option<usize> {
    let to = match step {
        Move::Top => 0,
        Move::Up => from.checked_sub(1)?,
        Move::Down => from + 1,
        Move::Bottom => len - 1,
    };
    (to != from && to < len).then_some(to)
}

/// The page, ready to be added to the preferences window. Its handlers on `settings` go
/// when `window` does.
pub(super) fn page(settings: &gio::Settings, window: &adw::PreferencesWindow) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title(tr!("preferences page" => "File List"))
        .icon_name("view-list-symbolic")
        .build();
    page.add(&behaviour_group(settings));
    page.add(&marks_group(settings));

    // No description of how to reorder: the handles and the "⋮" say it, and a sentence
    // beside the reset button wrapped into the header.
    let group = adw::PreferencesGroup::builder()
        .title(tr!("preferences group" => "Columns"))
        .build();
    let reset = gtk::Button::builder()
        .label(tr!("Restore Defaults"))
        .valign(gtk::Align::Center)
        .build();
    reset.add_css_class("flat");
    reset.connect_clicked(glib::clone!(
        #[weak]
        settings,
        move |_| {
            settings.reset(ORDER_KEY);
            settings.reset(VISIBLE_KEY);
        }
    ));
    group.set_header_suffix(Some(&reset));
    page.add(&group);

    let chooser = Rc::new(Chooser {
        settings: settings.clone(),
        group,
        rows: RefCell::default(),
        focus_after: Cell::new(None),
    });
    chooser.rebuild();

    let handlers: Vec<glib::SignalHandlerId> = [ORDER_KEY, VISIBLE_KEY]
        .into_iter()
        .map(|key| {
            let chooser = Rc::downgrade(&chooser);
            settings.connect_changed(Some(key), move |_, _| {
                if let Some(chooser) = chooser.upgrade() {
                    chooser.rebuild();
                }
            })
        })
        .collect();
    let handlers = RefCell::new(handlers);
    window.connect_destroy(glib::clone!(
        #[weak]
        settings,
        move |_| {
            for handler in handlers.take() {
                settings.disconnect(handler);
            }
            // The chooser lives as long as this closure, which is as long as the window.
            let _ = &chooser;
        }
    ));
    page
}

/// Full dates, numeric permissions, and whether a header click needs Ctrl.
fn behaviour_group(settings: &gio::Settings) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();

    // The example is yesterday in full, which is the date the other way reads "Yesterday".
    let example = glib::DateTime::now_local()
        .ok()
        .map(|now| {
            let yesterday = now.add_days(-1).map(|day| day.to_unix()).unwrap_or_default();
            columns::format_date(yesterday, &now, true)
        })
        .unwrap_or_default();
    let full_dates = adw::SwitchRow::builder()
        .title(tr!("Full dates"))
        .subtitle(tr!("Dates such as {} rather than \"Yesterday\"", example))
        .build();
    settings.bind(FULL_DATES_KEY, &full_dates, "active").build();
    group.add(&full_dates);

    let numeric = adw::SwitchRow::builder()
        .title(tr!("Numeric permissions"))
        .subtitle(tr!("Permissions such as 644 rather than -rw-r--r--"))
        .build();
    settings.bind(NUMERIC_PERMISSIONS_KEY, &numeric, "active").build();
    group.add(&numeric);

    let needs_ctrl = adw::SwitchRow::builder()
        .title(tr!("Sort only on Ctrl+click"))
        .subtitle(tr!("A plain click on a column header leaves the order alone"))
        .build();
    settings.bind(NEEDS_CTRL_KEY, &needs_ctrl, "active").build();
    group.add(&needs_ctrl);

    group
}

/// How rows are picked for an operation, and how a mark looks. The last two are about
/// marks alone, and greyed in Nautilus's way — on the rows themselves, which is where a
/// screen reader looks.
fn marks_group(settings: &gio::Settings) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(tr!("preferences group" => "Selection"))
        .build();

    let style = choice_row(
        settings,
        SELECTION_STYLE_KEY,
        &tr!("Picking files"),
        &[
            tr!("Marks, as in Total Commander and Midnight Commander"),
            tr!("Selection, as in Nautilus"),
        ],
        &SelectionStyle::ALL,
        SelectionStyle::from_setting,
        SelectionStyle::setting,
    );
    group.add(&style);

    let clears = adw::SwitchRow::builder()
        .title(tr!("A click takes the marks off"))
        .subtitle(tr!(
            "As in Total Commander's Windows mode and in Nautilus; otherwise only the keys and Ctrl+click do, as in Midnight Commander"
        ))
        .build();
    settings.bind(CLICK_CLEARS_MARKS_KEY, &clears, "active").build();
    group.add(&clears);

    let color = choice_row(
        settings,
        MARK_COLOR_KEY,
        &tr!("Mark colour"),
        &[tr!("Accent colour"), tr!("Yellow"), tr!("Red"), tr!("Green")],
        &MarkColor::ALL,
        MarkColor::from_setting,
        MarkColor::setting,
    );
    group.add(&color);

    for row in [clears.upcast_ref::<gtk::Widget>(), color.upcast_ref()] {
        settings
            .bind(SELECTION_STYLE_KEY, row, "sensitive")
            .get_only()
            .mapping(|value, _| {
                let style = SelectionStyle::from_setting(&value.get::<String>()?);
                Some((style == SelectionStyle::Marks).to_value())
            })
            .build();
    }
    group
}

/// A list of `labels` that sets `key` to the value of the same place in `all`, and shows
/// the one it holds.
fn choice_row<T: Copy + PartialEq + 'static>(
    settings: &gio::Settings,
    key: &str,
    title: &str,
    labels: &[String],
    all: &'static [T],
    from_setting: fn(&str) -> T,
    setting: fn(T) -> &'static str,
) -> adw::ComboRow {
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let row = adw::ComboRow::builder()
        .title(title)
        .model(&gtk::StringList::new(&labels))
        .use_subtitle(true)
        .build();
    settings
        .bind(key, &row, "selected")
        .mapping(move |value, _| {
            let chosen = from_setting(&value.get::<String>()?);
            let index = all.iter().position(|&each| each == chosen)?;
            Some((index as u32).to_value())
        })
        .set_mapping(move |value, _| {
            let chosen = all.get(value.get::<u32>().ok()? as usize)?;
            Some(setting(*chosen).to_variant())
        })
        .build();
    row
}

/// The rows of the columns group, and what builds them.
struct Chooser {
    settings: gio::Settings,
    group: adw::PreferencesGroup,
    rows: RefCell<Vec<gtk::Widget>>,
    /// The column just moved from a menu, whose row takes the keyboard once the rows are
    /// built again — or a keyboard user would start over from the top after every step.
    focus_after: Cell<Option<Column>>,
}

impl Chooser {
    fn read(&self, key: &str) -> Vec<String> {
        self.settings.strv(key).iter().map(|id| id.to_string()).collect()
    }

    fn columns(&self) -> Vec<(Column, bool)> {
        layout(&self.read(ORDER_KEY), &self.read(VISIBLE_KEY))
    }

    fn rebuild(self: &Rc<Self>) {
        for row in self.rows.take() {
            self.group.remove(&row);
        }

        // The name: always there and always first, so no switch, no handle and no menu —
        // but a row all the same, so that the list reads as the panel does.
        let name = adw::ActionRow::builder()
            .title(tr!("file list column" => "Name"))
            .subtitle(tr!("Always shown, always first"))
            .build();
        name.add_prefix(&handle_space());
        self.group.add(&name);
        let mut rows = vec![name.upcast::<gtk::Widget>()];

        let columns = self.columns();
        let order: Vec<Column> = columns.iter().map(|(column, _)| *column).collect();
        let focus = self.focus_after.take();
        for (index, (column, shown)) in columns.iter().copied().enumerate() {
            let row = self.row(column, shown, index, &order);
            self.group.add(&row);
            if focus == Some(column) {
                row.grab_focus();
            }
            rows.push(row.upcast());
        }
        self.rows.replace(rows);
    }

    fn row(self: &Rc<Self>, column: Column, shown: bool, index: usize, order: &[Column]) -> adw::SwitchRow {
        let row = adw::SwitchRow::builder()
            .title(column.title())
            .active(shown)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("list-drag-handle-symbolic"));
        row.connect_active_notify(glib::clone!(
            #[weak(rename_to = chooser)]
            self,
            move |row| chooser.show(column, row.is_active())
        ));
        row.add_suffix(&self.menu(column, index, order));
        self.make_draggable(&row, column);
        row
    }

    /// The "⋮" button and its menu: a box of flat buttons, as the network menu is, since
    /// the items of a `GtkPopoverMenu` have no accessible name and no test could reach one.
    fn menu(self: &Rc<Self>, column: Column, index: usize, order: &[Column]) -> gtk::MenuButton {
        let items = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&items).build();
        for (step, label) in [
            (Move::Top, tr!("Move to Top")),
            (Move::Up, tr!("Move Up")),
            (Move::Down, tr!("Move Down")),
            (Move::Bottom, tr!("Move to Bottom")),
        ] {
            let item = gtk::Button::builder().label(label).build();
            item.add_css_class("flat");
            item.child().and_downcast::<gtk::Label>().inspect(|label| label.set_xalign(0.0));
            let to = target(index, order.len(), step);
            item.set_sensitive(to.is_some());
            item.connect_clicked(glib::clone!(
                #[weak(rename_to = chooser)]
                self,
                #[weak]
                popover,
                move |_| {
                    popover.popdown();
                    if let Some(to) = to {
                        chooser.focus_after.set(Some(column));
                        chooser.move_to(column, to);
                    }
                }
            ));
            items.append(&item);
        }

        let name = tr!("Move the column \"{}\"", column.title());
        let button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .valign(gtk::Align::Center)
            .popover(&popover)
            .tooltip_text(&name)
            .build();
        button.add_css_class("flat");
        // Pinned, or the button is named after everything its menu holds.
        button.update_property(&[gtk::accessible::Property::Label(&name)]);
        button
    }

    /// Drag the row onto another and the column takes that one's place.
    fn make_draggable(self: &Rc<Self>, row: &adw::SwitchRow, column: Column) {
        let source = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        source.connect_prepare(move |_, _, _| {
            Some(gdk::ContentProvider::for_value(&column.id().to_value()))
        });
        source.connect_drag_begin(glib::clone!(
            #[weak]
            row,
            move |source, _| {
                // The row itself under the pointer, as libadwaita's own lists do.
                let icon = gtk::WidgetPaintable::new(Some(&row));
                source.set_icon(Some(&icon), 0, 0);
            }
        ));
        row.add_controller(source);

        let drop = gtk::DropTarget::new(glib::Type::STRING, gdk::DragAction::MOVE);
        drop.connect_drop(glib::clone!(
            #[weak(rename_to = chooser)]
            self,
            #[upgrade_or]
            false,
            move |_, value, _, _| {
                let Some(dragged) = value.get::<String>().ok().and_then(|id| Column::from_id(&id))
                else {
                    return false;
                };
                let order: Vec<Column> = chooser.columns().into_iter().map(|(c, _)| c).collect();
                match order.iter().position(|other| *other == column) {
                    Some(to) if dragged != column => {
                        chooser.move_to(dragged, to);
                        true
                    }
                    _ => false,
                }
            }
        ));
        row.add_controller(drop);
    }

    fn move_to(&self, column: Column, to: usize) {
        let order: Vec<Column> = self.columns().into_iter().map(|(c, _)| c).collect();
        let ids: Vec<&str> = moved(&order, column, to).into_iter().map(Column::id).collect();
        if let Err(error) = self.settings.set_strv(ORDER_KEY, ids) {
            tracing::warn!(%error, "The column order could not be saved");
        }
    }

    fn show(&self, column: Column, shown: bool) {
        let ids: Vec<&str> = self
            .columns()
            .into_iter()
            .filter(|(other, visible)| if *other == column { shown } else { *visible })
            .map(|(other, _)| other.id())
            .collect();
        if let Err(error) = self.settings.set_strv(VISIBLE_KEY, ids) {
            tracing::warn!(%error, "The visible columns could not be saved");
        }
    }
}

/// Room for a drag handle that is not there, so the name lines up with the rest.
fn handle_space() -> gtk::Image {
    let space = gtk::Image::new();
    space.set_pixel_size(16);
    space
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_column_moves_and_the_rest_keep_their_order() {
        let order = [Column::Type, Column::Size, Column::Modified, Column::Permissions];
        assert_eq!(
            moved(&order, Column::Permissions, 0),
            [Column::Permissions, Column::Type, Column::Size, Column::Modified]
        );
        assert_eq!(
            moved(&order, Column::Type, 2),
            [Column::Size, Column::Modified, Column::Type, Column::Permissions]
        );
        assert_eq!(moved(&order, Column::Size, 99).last(), Some(&Column::Size));
    }

    #[test]
    fn a_step_that_goes_nowhere_is_no_step() {
        assert_eq!(target(0, 4, Move::Up), None);
        assert_eq!(target(0, 4, Move::Top), None);
        assert_eq!(target(3, 4, Move::Down), None);
        assert_eq!(target(3, 4, Move::Bottom), None);
        assert_eq!(target(2, 4, Move::Up), Some(1));
        assert_eq!(target(2, 4, Move::Down), Some(3));
        assert_eq!(target(2, 4, Move::Top), Some(0));
        assert_eq!(target(1, 4, Move::Bottom), Some(3));
    }
}
