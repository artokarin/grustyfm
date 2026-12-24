// SPDX-License-Identifier: GPL-3.0-or-later

//! The order of a panel's list: by which column, which way round, and how two entries
//! compare.
//!
//! Each panel has an order of its own, kept between runs (`sort-left`, `sort-right`). It
//! is what the list is sorted by, and the column view's own sorter only mirrors it — the
//! arrow in a header — and passes on a click (see `FilePanel::connect_sorting`). The same
//! comparison sorts the listing on the worker and the model on the main thread, so that
//! what arrives is already in order and the model's sort is one pass over it.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use super::FilePanel;
use super::columns::{Column, short_type};
use crate::file_entry::{EntryData, FileEntry, Row};

/// Where each panel keeps its order, as `(column id, descending)`.
pub const LEFT_KEY: &str = "sort-left";
pub const RIGHT_KEY: &str = "sort-right";
/// Whether a click on a header needs Ctrl held to sort.
pub const NEEDS_CTRL_KEY: &str = "sort-needs-ctrl";

/// What a list can be sorted by: the name, or one of the other columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    Name,
    /// The folder a row is in, then its name: the results of a search grouped by where
    /// they are. In a folder's own listing every row has the same folder, so this is the
    /// name's order there — no special case for a setting kept from the results.
    Folder,
    /// When an item went into the wastebasket, and when a recent file was last opened: only
    /// those lists have the value, and elsewhere, every row lacking it, the name decides.
    Deleted,
    Used,
    Column(Column),
}

impl SortBy {
    /// What the settings call it: the column's id, or `name`.
    pub fn id(self) -> &'static str {
        match self {
            SortBy::Name => "name",
            SortBy::Folder => "folder",
            SortBy::Deleted => "deleted",
            SortBy::Used => "used",
            SortBy::Column(column) => column.id(),
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        if id == "name" {
            Some(SortBy::Name)
        } else if id == "folder" {
            Some(SortBy::Folder)
        } else if id == "deleted" {
            Some(SortBy::Deleted)
        } else if id == "used" {
            Some(SortBy::Used)
        } else {
            Column::from_id(id).map(SortBy::Column)
        }
    }

    /// Which way Total Commander starts a column: names and types A to Z, but dates and
    /// sizes with the newest and the largest on top — which is what one sorts by them to
    /// find.
    fn starts_descending(self) -> bool {
        matches!(
            self,
            SortBy::Deleted
                | SortBy::Used
                | SortBy::Column(
                    Column::Size | Column::Modified | Column::Accessed | Column::Created
                )
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortOrder {
    pub by: SortBy,
    pub descending: bool,
}

impl Default for SortOrder {
    fn default() -> Self {
        SortOrder { by: SortBy::Name, descending: false }
    }
}

impl SortOrder {
    /// From the setting's `(id, descending)`; an id this build does not know is the name.
    pub fn from_setting(id: &str, descending: bool) -> Self {
        match SortBy::from_id(id) {
            Some(by) => SortOrder { by, descending },
            None => SortOrder::default(),
        }
    }

    /// What Ctrl+F3 and its neighbours do: the column the list is sorted by already is
    /// turned around, another one starts the way Total Commander starts it.
    pub fn toggled(self, by: SortBy) -> Self {
        if self.by == by {
            SortOrder { by, descending: !self.descending }
        } else {
            SortOrder { by, descending: by.starts_descending() }
        }
    }
}

/// Where a row goes whatever the order: ".." first, then folders, then everything else.
/// Turning the order round turns each group round, never the groups.
pub fn group(is_parent: bool, is_dir: bool) -> u8 {
    match (is_parent, is_dir) {
        (true, _) => 0,
        (false, true) => 1,
        (false, false) => 2,
    }
}

/// How two entries of one group compare in `order`.
///
/// By the column's value, and by name where the values are equal — the name always A to
/// Z, which is how a tie reads naturally. An entry with no value for the column (a folder
/// has no size, WebDAV no modes) goes last whichever way round: it is not "smallest".
pub fn compare<R: Row>(order: SortOrder, a: &R, b: &R) -> Ordering {
    let directed = |ordering: Ordering| {
        if order.descending { ordering.reverse() } else { ordering }
    };
    let column = match order.by {
        SortBy::Name => return directed(compare_names(a.data(), b.data())),
        SortBy::Folder => {
            let (a, b) = (a.data(), b.data());
            return directed(compare_folders(a, b).then_with(|| compare_names(a, b)));
        }
        SortBy::Deleted | SortBy::Used => {
            let when = |row: &EntryData| match order.by {
                SortBy::Deleted => row.details.deleted,
                _ => row.details.used,
            };
            let (a, b) = (a.data(), b.data());
            return match (when(a), when(b)) {
                (Some(x), Some(y)) => directed(x.cmp(&y)).then_with(|| compare_names(a, b)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => directed(compare_names(a, b)),
            };
        }
        SortBy::Column(column) => column,
    };
    let (a_row, b_row) = (a, b);
    let (a, b) = (a.data(), b.data());
    let by_value = match column {
        Column::Size => values(a.details.size, b.details.size),
        Column::Modified => values(a.details.modified, b.details.modified),
        Column::Accessed => values(a.details.accessed, b.details.accessed),
        Column::Created => values(a.details.created, b.details.created),
        Column::Permissions => values(
            a.details.mode.map(|mode| mode & 0o7777),
            b.details.mode.map(|mode| mode & 0o7777),
        ),
        Column::Owner => texts(a.details.owner.as_deref(), b.details.owner.as_deref()),
        Column::Group => texts(a.details.group.as_deref(), b.details.group.as_deref()),
        // By what the cell shows, so the column reads in order.
        Column::Type => {
            texts(a_row.content_type().map(short_type), b_row.content_type().map(short_type))
        }
        Column::MimeType => texts(a_row.content_type(), b_row.content_type()),
    };
    match by_value {
        Some(ordering) => directed(ordering).then_with(|| compare_names(a, b)),
        // One has no value: it goes after the other, in either direction.
        None => match (has_value(column, a_row), has_value(column, b_row)) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => compare_names(a, b),
        },
    }
}

/// The two values' order, or `None` when either is missing.
fn values<T: Ord>(a: Option<T>, b: Option<T>) -> Option<Ordering> {
    Some(a?.cmp(&b?))
}

/// Text as it is: MIME types are lower case by definition, and user and group names by
/// custom — and lowering them would cost an allocation in every comparison.
fn texts(a: Option<&str>, b: Option<&str>) -> Option<Ordering> {
    Some(natural_cmp(a?, b?))
}

fn has_value(column: Column, row: &impl Row) -> bool {
    let details = &row.data().details;
    match column {
        Column::Size => details.size.is_some(),
        Column::Modified => details.modified.is_some(),
        Column::Accessed => details.accessed.is_some(),
        Column::Created => details.created.is_some(),
        Column::Permissions => details.mode.is_some(),
        Column::Owner => details.owner.is_some(),
        Column::Group => details.group.is_some(),
        Column::Type | Column::MimeType => row.content_type().is_some(),
    }
}

/// Names compare as people read them: in the order of the user's language — "ё" between
/// "е" and "ж", not after "я" — without regard to case, and with numbers by value, so
/// `file2` comes before `file10`. Two names that differ only in case — `A.txt` and
/// `a.txt` — are told apart by their exact text, so the order is total.
pub fn compare_names(a: &EntryData, b: &EntryData) -> Ordering {
    a.sort_key.order.cmp(&b.sort_key.order).then_with(|| a.name.cmp(&b.name))
}

/// What a name is sorted and found by, worked out once, on the worker, rather than in
/// every one of the comparisons a sort makes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SortKey {
    /// Its place in the order of the user's language: GLib's for file names, which
    /// Nautilus sorts by, with numbers by value. Made from the name lowered: from the name
    /// as it is, a capital outweighed a number — `File3` came after `file10`.
    order: Option<glib::FilenameCollationKey>,
    /// The name lowered ([`name_key`]), which the quick search compares what is typed with.
    pub folded: String,
}

impl SortKey {
    pub fn of(name: &str) -> Self {
        let folded = name_key(name);
        Self { order: Some(glib::FilenameCollationKey::from(&folded)), folded }
    }
}

/// The folders two entries are in, compared as names are. In a folder's own listing every
/// row has one folder, and that is the whole comparison.
fn compare_folders(a: &EntryData, b: &EntryData) -> Ordering {
    let root = Path::new("");
    let (a, b) = (a.path.parent().unwrap_or(root), b.path.parent().unwrap_or(root));
    if a == b {
        return Ordering::Equal;
    }
    // Kept rather than made in every comparison: a search's results compare their folders
    // over and over, and a path's key takes some three microseconds to make (measured).
    static ORDERS: LazyLock<Mutex<HashMap<PathBuf, glib::FilenameCollationKey>>> =
        LazyLock::new(Mutex::default);
    let mut orders = ORDERS.lock().unwrap_or_else(PoisonError::into_inner);
    if orders.len() > 10_000 {
        orders.clear();
    }
    for folder in [a, b] {
        if !orders.contains_key(folder) {
            let order = glib::FilenameCollationKey::from(name_key(&folder.to_string_lossy()));
            orders.insert(folder.to_path_buf(), order);
        }
    }
    orders[a].cmp(&orders[b])
}

/// A name lowered, in every alphabet: what the quick search, a search of the tree and the
/// masks of a group compare, so that case means the same in all of them.
pub fn name_key(name: &str) -> String {
    name.to_lowercase()
}

/// Text order with runs of digits compared as numbers: by value, and where the values are
/// equal by the number of leading zeros, fewer first. For the columns of text other than
/// the name — owners, groups, types — which are ASCII as a rule, and are compared without
/// a key made beforehand.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(ca), Some(cb)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (run_a, rest_a) = split_digits(a);
            let (run_b, rest_b) = split_digits(b);
            let (value_a, value_b) = (run_a.trim_start_matches('0'), run_b.trim_start_matches('0'));
            let ordering = value_a
                .len()
                .cmp(&value_b.len())
                .then_with(|| value_a.cmp(value_b))
                .then_with(|| run_a.len().cmp(&run_b.len()));
            if ordering != Ordering::Equal {
                return ordering;
            }
            (a, b) = (rest_a, rest_b);
        } else {
            if ca != cb {
                return ca.cmp(&cb);
            }
            (a, b) = (&a[ca.len_utf8()..], &b[cb.len_utf8()..]);
        }
    }
}

fn split_digits(text: &str) -> (&str, &str) {
    let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    text.split_at(end)
}

// --- the panel's side: the model, the headers, the setting ---

impl FilePanel {
    /// The store, sorted in the panel's order, and the two ways of picking rows over that.
    pub(super) fn setup_sort_model(&self) {
        let imp = self.imp();
        let order = imp.sort_order.clone();
        let sorter = gtk::CustomSorter::new(move |a, b| {
            let (Some(a), Some(b)) = (a.downcast_ref::<FileEntry>(), b.downcast_ref::<FileEntry>())
            else {
                return gtk::Ordering::Equal;
            };
            group(a.is_parent(), a.is_dir())
                .cmp(&group(b.is_parent(), b.is_dir()))
                .then_with(|| compare(order.get(), a, b))
                .into()
        });
        let sort_model = gtk::SortListModel::new(Some(imp.store().clone()), Some(sorter));
        // The cursor: always on a row while there is one, and never on none.
        let cursor = gtk::SingleSelection::builder()
            .model(&sort_model)
            .autoselect(true)
            .can_unselect(false)
            .build();
        // Nautilus's: the cursor selects, and the selection is what is acted on.
        let selection = gtk::MultiSelection::new(Some(sort_model.clone()));
        let _ = imp.sort_model.set(sort_model);
        let _ = imp.cursor_model.set(cursor);
        let _ = imp.multi_model.set(selection);
    }

    /// Reads the panel's order from `setting` and makes the headers its way in: a click
    /// on one sorts, unless `sort-needs-ctrl` asks for Ctrl with it.
    ///
    /// Every column has a sorter, because without one GTK makes a header neither
    /// clickable nor able to show an arrow. None of them sorts anything: the model has a
    /// sorter of its own, which reads the panel's order. The column view's sorter is a
    /// mirror and an input — a click changes it, and the panel either takes the change
    /// or puts the mirror back, with nothing re-sorted in between.
    pub(super) fn connect_sorting(&self, settings: &gio::Settings, setting: &'static str) {
        let imp = self.imp();
        let _ = imp.sort_setting.set(setting);
        let (id, descending) = settings.value(setting).get::<(String, bool)>().unwrap_or_default();
        imp.sort_order.set(SortOrder::from_setting(&id, descending));

        let header_only = gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal);
        imp.name_column.set_sorter(Some(&header_only));
        imp.folder_column.set_sorter(Some(&header_only));
        for view_column in self.list_columns() {
            view_column.set_sorter(Some(&header_only));
        }
        for (_, view_column) in imp.columns.borrow().iter() {
            view_column.set_sorter(Some(&header_only));
        }
        self.show_sort_in_header();

        // A header's click sorts on release; whether Ctrl was down is caught on the press,
        // before anything inside the view sees it. Nothing is claimed: the press goes on
        // to resize a column or pick a row as before.
        let press = gtk::GestureClick::new();
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        press.connect_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |gesture, _, _, _| {
                let state = gesture.current_event_state();
                panel
                    .imp()
                    .pressed_with_ctrl
                    .set(state.contains(gtk::gdk::ModifierType::CONTROL_MASK));
            }
        ));
        imp.column_view.add_controller(press);

        let Some(view_sorter) = imp.column_view.sorter().and_downcast::<gtk::ColumnViewSorter>()
        else {
            return;
        };
        view_sorter.connect_changed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[weak]
            settings,
            move |view_sorter, _| {
                let imp = panel.imp();
                if imp.showing_sort.get() {
                    return;
                }
                let allowed = may_sort_on_click(
                    settings.boolean(NEEDS_CTRL_KEY),
                    imp.pressed_with_ctrl.get(),
                );
                let clicked =
                    view_sorter.primary_sort_column().and_then(|column| panel.sort_by_of(&column));
                match clicked {
                    Some(by) if allowed => panel.set_sort_order(SortOrder {
                        by,
                        descending: view_sorter.primary_sort_order() == gtk::SortType::Descending,
                    }),
                    // Refused, or a header unset: the arrow goes back where the order is.
                    _ => panel.show_sort_in_header(),
                }
            }
        ));
    }

    /// Sorts by `by`, as Ctrl+F3 and its neighbours do: see [`SortOrder::toggled`].
    pub fn sort_by(&self, by: SortBy) {
        self.set_sort_order(self.imp().sort_order.get().toggled(by));
    }

    fn set_sort_order(&self, order: SortOrder) {
        let imp = self.imp();
        imp.sort_order.set(order);
        // A list with an order of its own keeps it to itself.
        let saved = imp.panel_order.get().is_none();
        if let (true, Some(settings), Some(setting)) =
            (saved, imp.settings.get(), imp.sort_setting.get())
        {
            let value = (order.by.id(), order.descending).to_variant();
            if let Err(error) = settings.set_value(setting, &value) {
                tracing::warn!(%error, setting, "The sort order could not be saved");
            }
        }
        self.resort();
        self.show_sort_in_header();
    }

    /// Gives the list on show an order of its own, `order`, keeping the panel's to come
    /// back to: the recent files and the wastebasket, newest first.
    pub(super) fn use_list_order(&self, order: SortOrder) {
        let imp = self.imp();
        if imp.panel_order.get().is_none() {
            imp.panel_order.set(Some(imp.sort_order.get()));
        }
        imp.sort_order.set(order);
        self.resort();
    }

    /// Back to the panel's own order, once a list with one of its own has gone.
    pub(super) fn end_list_order(&self) {
        let imp = self.imp();
        if let Some(order) = imp.panel_order.take() {
            imp.sort_order.set(order);
            self.resort();
        }
    }

    /// Sorts the list again, in the order it has: after the order changed, or after the
    /// rows learnt what they are sorted by.
    pub(super) fn resort(&self) {
        if let Some(sorter) = self.imp().sort_model.get().and_then(|model| model.sorter()) {
            sorter.changed(gtk::SorterChange::Different);
        }
    }

    /// Puts the arrow in the header of the column the panel is sorted by.
    pub(super) fn show_sort_in_header(&self) {
        let imp = self.imp();
        let order = imp.sort_order.get();
        let view_column = match order.by {
            SortBy::Name => Some(imp.name_column.get()),
            // Out of the results the folder's column is hidden, and the order is the name's.
            SortBy::Folder if imp.folder_column.is_visible() => Some(imp.folder_column.get()),
            SortBy::Folder => Some(imp.name_column.get()),
            // Out of their lists they are hidden too, and the order is the name's.
            SortBy::Deleted => imp
                .deleted_column
                .get()
                .filter(|column| column.is_visible())
                .cloned()
                .or_else(|| Some(imp.name_column.get())),
            SortBy::Used => imp
                .used_column
                .get()
                .filter(|column| column.is_visible())
                .cloned()
                .or_else(|| Some(imp.name_column.get())),
            SortBy::Column(column) => imp
                .columns
                .borrow()
                .iter()
                .find(|(built, _)| *built == column)
                .map(|(_, view_column)| view_column.clone()),
        };
        let direction =
            if order.descending { gtk::SortType::Descending } else { gtk::SortType::Ascending };
        imp.showing_sort.set(true);
        imp.column_view.sort_by_column(view_column.as_ref(), direction);
        imp.showing_sort.set(false);
    }

    /// What a header stands for.
    fn sort_by_of(&self, view_column: &gtk::ColumnViewColumn) -> Option<SortBy> {
        let imp = self.imp();
        if *view_column == imp.name_column.get() {
            return Some(SortBy::Name);
        }
        if *view_column == imp.folder_column.get() {
            return Some(SortBy::Folder);
        }
        if imp.deleted_column.get() == Some(view_column) {
            return Some(SortBy::Deleted);
        }
        if imp.used_column.get() == Some(view_column) {
            return Some(SortBy::Used);
        }
        imp.columns
            .borrow()
            .iter()
            .find(|(_, built)| built == view_column)
            .map(|(column, _)| SortBy::Column(*column))
    }
}

/// Whether a click on a header may change the order: always, unless the setting asks for
/// Ctrl with it — for those who click a header to resize a column and keep re-sorting the
/// list by accident.
pub fn may_sort_on_click(needs_ctrl: bool, ctrl_held: bool) -> bool {
    !needs_ctrl || ctrl_held
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_entry::Details;

    #[test]
    fn a_header_click_sorts_unless_ctrl_is_asked_for_and_not_held() {
        assert!(may_sort_on_click(false, false));
        assert!(may_sort_on_click(false, true));
        assert!(!may_sort_on_click(true, false));
        assert!(may_sort_on_click(true, true));
    }

    fn named(name: &str) -> EntryData {
        EntryData { name: name.to_string(), sort_key: SortKey::of(name), ..EntryData::default() }
    }

    fn sized(name: &str, size: Option<u64>) -> EntryData {
        EntryData { details: Details { size, ..Details::default() }, ..named(name) }
    }

    fn sorted(mut entries: Vec<EntryData>, order: SortOrder) -> Vec<String> {
        entries.sort_by(|a, b| compare(order, a, b));
        entries.into_iter().map(|entry| entry.name).collect()
    }

    fn by(by: SortBy, descending: bool) -> SortOrder {
        SortOrder { by, descending }
    }

    #[test]
    fn names_compare_as_people_read_them() {
        let names = ["file10.txt", "File2.txt", "file1.txt", "b", "A", "a"];
        let entries = names.iter().map(|name| named(name)).collect();
        assert_eq!(
            sorted(entries, SortOrder::default()),
            ["A", "a", "b", "file1.txt", "File2.txt", "file10.txt"]
        );
    }

    // The order of a language is the locale's, and the tests run in C: that "é" comes
    // between "e" and "f" is a GUI test's, in a locale it builds. What holds in every one
    // is here.
    #[test]
    fn a_capital_does_not_outweigh_a_number() {
        let entries = ["file10", "File3", "file2"].iter().map(|name| named(name)).collect();
        assert_eq!(sorted(entries, SortOrder::default()), ["file2", "File3", "file10"]);
    }

    #[test]
    fn a_name_with_more_zeros_comes_after_the_same_number_with_fewer() {
        let names = ["v010", "v9", "v01", "v1"];
        let entries = names.iter().map(|name| named(name)).collect();
        assert_eq!(sorted(entries, SortOrder::default()), ["v1", "v01", "v9", "v010"]);
    }

    #[test]
    fn numbers_are_compared_by_value_then_by_their_zeros() {
        assert_eq!(natural_cmp("v9", "v10"), Ordering::Less);
        assert_eq!(natural_cmp("v010", "v9"), Ordering::Greater);
        assert_eq!(natural_cmp("v1", "v01"), Ordering::Less);
        assert_eq!(natural_cmp("v1a", "v1b"), Ordering::Less);
        assert_eq!(natural_cmp("v1", "v1.0"), Ordering::Less);
        assert_eq!(natural_cmp("я2", "я10"), Ordering::Less);
    }

    #[test]
    fn a_tie_is_settled_by_name_a_to_z_either_way_round() {
        let entries = || vec![sized("b", Some(5)), sized("a", Some(5)), sized("c", Some(9))];
        let size = SortBy::Column(Column::Size);
        assert_eq!(sorted(entries(), by(size, false)), ["a", "b", "c"]);
        assert_eq!(sorted(entries(), by(size, true)), ["c", "a", "b"]);
    }

    #[test]
    fn what_has_no_value_goes_last_either_way_round() {
        let entries = || vec![sized("none", None), sized("big", Some(9)), sized("small", Some(1))];
        let size = SortBy::Column(Column::Size);
        assert_eq!(sorted(entries(), by(size, false)), ["small", "big", "none"]);
        assert_eq!(sorted(entries(), by(size, true)), ["big", "small", "none"]);
    }

    #[test]
    fn the_type_is_sorted_by_what_the_cell_shows() {
        let typed = |name: &str, content_type: &str| EntryData {
            details: Details { content_type: Some(content_type.to_string()), ..Details::default() },
            ..named(name)
        };
        let entries = vec![
            typed("t", "text/plain"),
            typed("r", "text/x-rust"),
            typed("p", "application/pdf"),
        ];
        // pdf, rust, text — not application/…, text/plain, text/x-…
        assert_eq!(sorted(entries, by(SortBy::Column(Column::Type), false)), ["p", "r", "t"]);
    }

    #[test]
    fn the_groups_never_turn_round() {
        assert!(group(true, true) < group(false, true));
        assert!(group(false, true) < group(false, false));
    }

    #[test]
    fn a_hotkey_turns_its_column_round_or_starts_it_as_total_commander_does() {
        let name = SortOrder::default();
        assert_eq!(name.toggled(SortBy::Name), by(SortBy::Name, true));
        let size = name.toggled(SortBy::Column(Column::Size));
        assert_eq!(size, by(SortBy::Column(Column::Size), true));
        assert_eq!(
            size.toggled(SortBy::Column(Column::Size)),
            by(SortBy::Column(Column::Size), false)
        );
        assert_eq!(
            size.toggled(SortBy::Column(Column::Type)),
            by(SortBy::Column(Column::Type), false)
        );
        assert_eq!(
            size.toggled(SortBy::Column(Column::Modified)),
            by(SortBy::Column(Column::Modified), true)
        );
    }

    #[test]
    fn by_folder_groups_the_rows_by_where_they_are_then_by_name() {
        let at = |path: &str| EntryData { path: std::path::PathBuf::from(path), ..named(path) };
        let entries = || {
            vec![
                at("/r/src/b.rs"),
                at("/r/a.rs"),
                at("/r/Src2/a.rs"),
                at("/r/src/a.rs"),
                at("/r/doc/z.md"),
            ]
        };
        assert_eq!(
            sorted(entries(), by(SortBy::Folder, false)),
            ["/r/a.rs", "/r/doc/z.md", "/r/src/a.rs", "/r/src/b.rs", "/r/Src2/a.rs"]
        );
        // Turned round as a whole, as the name is.
        assert_eq!(
            sorted(entries(), by(SortBy::Folder, true)),
            ["/r/Src2/a.rs", "/r/src/b.rs", "/r/src/a.rs", "/r/doc/z.md", "/r/a.rs"]
        );
        // One folder: the name's order.
        let one = vec![at("/r/b"), at("/r/c"), at("/r/a")];
        assert_eq!(sorted(one, by(SortBy::Folder, false)), ["/r/a", "/r/b", "/r/c"]);
    }

    #[test]
    fn deletion_and_use_sort_their_lists_newest_first_and_a_folder_by_name() {
        let when = |name: &str, deleted: Option<i64>, used: Option<i64>| EntryData {
            details: Details { deleted, used, ..Details::default() },
            ..named(name)
        };
        let trash =
            vec![when("a", Some(1), None), when("b", Some(3), None), when("c", Some(2), None)];
        assert_eq!(sorted(trash, by(SortBy::Deleted, true)), ["b", "c", "a"]);
        let recent = vec![when("a", None, Some(5)), when("b", None, Some(9))];
        assert_eq!(sorted(recent, by(SortBy::Used, true)), ["b", "a"]);
        // Kept from such a list, in a folder: the name's order, as asked round.
        let folder = vec![when("b", None, None), when("a", None, None)];
        assert_eq!(sorted(folder.clone(), by(SortBy::Deleted, false)), ["a", "b"]);
        assert_eq!(sorted(folder, by(SortBy::Used, true)), ["b", "a"]);
        assert_eq!(SortOrder::from_setting("deleted", true), by(SortBy::Deleted, true));
        assert_eq!(SortOrder::from_setting("used", false), by(SortBy::Used, false));
    }

    #[test]
    fn the_setting_is_read_leniently() {
        assert_eq!(SortOrder::from_setting("folder", true), by(SortBy::Folder, true));
        assert_eq!(SortOrder::from_setting("size", true), by(SortBy::Column(Column::Size), true));
        assert_eq!(SortOrder::from_setting("name", false), SortOrder::default());
        assert_eq!(SortOrder::from_setting("bogus", true), SortOrder::default());
        for column in Column::ALL {
            assert_eq!(SortBy::from_id(SortBy::Column(column).id()), Some(SortBy::Column(column)));
        }
    }
}
