// SPDX-License-Identifier: GPL-3.0-or-later

//! The file list's columns besides the name: what each shows, and in which order.
//!
//! The set is Nautilus's — less its "Recency", which comes from the list of recently used
//! files and is empty anywhere but in its "Recent" view. Four are shown by default, the
//! ones a two-panel file manager has always had: type, size, date and permissions, the
//! last in place of Total Commander's attributes. Which are shown and in what order is two
//! settings, `visible-columns` and `column-order`, shared by both panels; the name is not
//! among them, being always there and always first.
//!
//! Everything here is a plain function of the entry and the clock, so the formats are unit
//! tests rather than screenshots.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use tr::tr;

use super::FilePanel;
use super::sorting::SortBy;
use crate::file_entry::{FileEntry, Row};
use std::collections::HashMap;
use std::path::PathBuf;

pub const ORDER_KEY: &str = "column-order";
pub const VISIBLE_KEY: &str = "visible-columns";
pub const FULL_DATES_KEY: &str = "full-dates";
pub const NUMERIC_PERMISSIONS_KEY: &str = "numeric-permissions";

/// How the cells write what they show: the settings that change it, and the time now,
/// which a relative date is relative to.
pub struct Formats {
    pub now: glib::DateTime,
    pub full_dates: bool,
    pub numeric_permissions: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Column {
    /// The MIME type, shortened: `pdf`, `rust`, `opendocument.text`.
    Type,
    Size,
    Modified,
    Permissions,
    Owner,
    Group,
    Accessed,
    Created,
    /// The MIME type as it is: Nautilus's "Detailed type".
    MimeType,
}

impl Column {
    /// Every column, in the order they come by default.
    pub const ALL: [Column; 9] = [
        Column::Type,
        Column::Size,
        Column::Modified,
        Column::Permissions,
        Column::Owner,
        Column::Group,
        Column::Accessed,
        Column::Created,
        Column::MimeType,
    ];

    /// What the settings call it.
    pub fn id(self) -> &'static str {
        match self {
            Column::Type => "type",
            Column::Size => "size",
            Column::Modified => "modified",
            Column::Permissions => "permissions",
            Column::Owner => "owner",
            Column::Group => "group",
            Column::Accessed => "accessed",
            Column::Created => "created",
            Column::MimeType => "mime-type",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|column| column.id() == id)
    }

    pub fn title(self) -> String {
        match self {
            Column::Type => tr!("file list column" => "Type"),
            Column::Size => tr!("file list column" => "Size"),
            Column::Modified => tr!("file list column" => "Modified"),
            Column::Permissions => tr!("file list column" => "Permissions"),
            Column::Owner => tr!("file list column" => "Owner"),
            Column::Group => tr!("file list column" => "Group"),
            Column::Accessed => tr!("file list column" => "Accessed"),
            Column::Created => tr!("file list column" => "Created"),
            Column::MimeType => tr!("file list column" => "Detailed Type"),
        }
    }

    /// The cell's text.
    pub fn text(self, row: &impl Row, formats: &Formats) -> String {
        let data = row.data();
        let details = &data.details;
        let date = |at: Option<i64>| {
            at.map(|at| format_date(at, &formats.now, formats.full_dates)).unwrap_or_default()
        };
        match self {
            Column::Type => row.content_type().map(short_type).unwrap_or_default().to_string(),
            Column::Size => details.size.map(crate::utils::format_file_size).unwrap_or_default(),
            Column::Modified => date(details.modified),
            Column::Permissions => details
                .mode
                .map(|mode| {
                    if formats.numeric_permissions {
                        permission_digits(mode)
                    } else {
                        permissions(mode, data.is_dir)
                    }
                })
                .unwrap_or_default(),
            Column::Owner => details.owner.clone().unwrap_or_default(),
            Column::Group => details.group.clone().unwrap_or_default(),
            Column::Accessed => date(details.accessed),
            Column::Created => date(details.created),
            Column::MimeType => row.content_type().unwrap_or_default().to_string(),
        }
    }

    pub fn is_date(self) -> bool {
        matches!(self, Column::Modified | Column::Accessed | Column::Created)
    }

    /// Numbers line up on the right, as in every file manager's size column.
    pub fn xalign(self) -> f32 {
        if self == Column::Size { 1.0 } else { 0.0 }
    }

    /// The style classes of the cell's label: dimmed, so that the name is what the eye
    /// finds first, as in Nautilus; and digits of one width where they are compared down
    /// the column — permissions included, which can be digits too.
    pub fn style(self) -> &'static [&'static str] {
        match self {
            Column::Size
            | Column::Modified
            | Column::Accessed
            | Column::Created
            | Column::Permissions => &["dim-label", "numeric"],
            _ => &["dim-label"],
        }
    }

    /// What the column is measured by: the widest values of the kind it holds, of which
    /// the widest on screen sets the width. The width is fixed, so that it does not change
    /// as rows scroll into view and are measured.
    pub fn samples(self, formats: &Formats) -> Vec<String> {
        match self {
            // The widest a size gets: "999 bytes" or "999.9 MB" by 1000, "1023 bytes" or
            // "1023.9 MiB" by 1024. Which is wider is the language's and the font's —
            // "1023 байта" has as many letters as "1023,9 МиБ" and is narrower.
            Column::Size => {
                [999, 1023, 999_900_000, 1_073_636_966].map(crate::utils::format_file_size).into()
            }
            _ => vec![self.sample(formats)],
        }
    }

    fn sample(self, formats: &Formats) -> String {
        let now = &formats.now;
        match self {
            Column::Type => "opendocument".to_string(),
            Column::Size => crate::utils::format_file_size(999_900_000),
            // The widest date of all: two-digit day and month, and a year that is shown.
            Column::Modified | Column::Accessed | Column::Created => {
                let sample = glib::DateTime::from_local(now.year() - 1, 12, 28, 23, 58, 0.0)
                    .map(|at| at.to_unix())
                    .unwrap_or_default();
                format_date(sample, now, formats.full_dates)
            }
            Column::Permissions if formats.numeric_permissions => "7777".to_string(),
            Column::Permissions => "drwxrwxrwx".to_string(),
            Column::Owner | Column::Group => "username".to_string(),
            Column::MimeType => "application/octet-stream".to_string(),
        }
    }
}

/// The columns in the order the settings give, each with whether it is shown.
///
/// The settings are read leniently, since anyone can write them: an id this build does
/// not know is skipped, a repeated one counts once, and a column the order leaves out —
/// one a newer build added, say — comes at the end, where the default order has it.
pub fn layout<S: AsRef<str>>(order: &[S], visible: &[S]) -> Vec<(Column, bool)> {
    let mut columns: Vec<Column> = Vec::with_capacity(Column::ALL.len());
    let named = order.iter().filter_map(|id| Column::from_id(id.as_ref()));
    for column in named.chain(Column::ALL) {
        if !columns.contains(&column) {
            columns.push(column);
        }
    }
    columns
        .into_iter()
        .map(|column| (column, visible.iter().any(|id| id.as_ref() == column.id())))
        .collect()
}

/// A date as the list shows it.
///
/// Relative by default, as in Nautilus: the time for today, "Yesterday", the day and month
/// for this year, and the year as well before that. `full` is Total Commander's: date and
/// time always, in one width. A date in the future is shown in full too — "14:30" would
/// read as today. The formats are translatable: the order of day and month is the
/// language's.
pub fn format_date(at: i64, now: &glib::DateTime, full: bool) -> String {
    let Ok(then) = glib::DateTime::from_unix_local(at) else {
        return String::new();
    };
    let same_day = |a: &glib::DateTime, b: &glib::DateTime| {
        a.year() == b.year() && a.day_of_year() == b.day_of_year()
    };
    let format = if full || then > *now {
        tr!("file list date, full" => "%Y-%m-%d %R")
    } else if same_day(&then, now) {
        tr!("file list date, today" => "%R")
    } else if now.add_days(-1).is_ok_and(|yesterday| same_day(&then, &yesterday)) {
        return tr!("Yesterday");
    } else if then.year() == now.year() {
        tr!("file list date, this year" => "%b %-d")
    } else {
        tr!("file list date, an earlier year" => "%b %-d %Y")
    };
    then.format(&format).map(String::from).unwrap_or_default()
}

/// `ls`'s ten characters: the kind, then `rwx` three times, with the set-id and sticky
/// bits where they fall. A mode without its kind — a backend may send the permission bits
/// alone — is taken as a folder or a file by `is_dir`.
pub fn permissions(mode: u32, is_dir: bool) -> String {
    let kind = match mode & libc::S_IFMT {
        libc::S_IFDIR => 'd',
        libc::S_IFLNK => 'l',
        libc::S_IFCHR => 'c',
        libc::S_IFBLK => 'b',
        libc::S_IFIFO => 'p',
        libc::S_IFSOCK => 's',
        libc::S_IFREG => '-',
        _ if is_dir => 'd',
        _ => '-',
    };
    let bit = |mask: u32, set: char| if mode & mask != 0 { set } else { '-' };
    // The execute place shows the special bit too: lower case with x, upper case without.
    let special = |execute: u32, special: u32, with: char, without: char| match (
        mode & execute != 0,
        mode & special != 0,
    ) {
        (true, true) => with,
        (false, true) => without,
        (true, false) => 'x',
        (false, false) => '-',
    };
    [
        kind,
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        special(0o100, 0o4000, 's', 'S'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        special(0o010, 0o2000, 's', 'S'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        special(0o001, 0o1000, 't', 'T'),
    ]
    .into_iter()
    .collect()
}

/// The permissions as `chmod` takes them: `644`, and four digits where a set-id or the
/// sticky bit is set — `4755`, `1777`.
pub fn permission_digits(mode: u32) -> String {
    let bits = mode & 0o7777;
    if bits > 0o777 { format!("{bits:04o}") } else { format!("{bits:03o}") }
}

/// A MIME type shortened to what tells it apart: the subtype, without the `x-` of an
/// unregistered type, a vendor tree's `vnd.` and vendor, or a structured-syntax suffix.
/// `text/plain` is plain text, and says so. The whole type is the "Detailed Type" column.
pub fn short_type(content_type: &str) -> &str {
    if content_type == "text/plain" {
        return "text";
    }
    let subtype = content_type.split_once('/').map_or(content_type, |(_, subtype)| subtype);
    // Only the registered suffixes: `c++src` has a plus of its own.
    const SUFFIXES: [&str; 6] = ["xml", "json", "zip", "gzip", "yaml", "cbor"];
    let subtype = match subtype.rsplit_once('+') {
        Some((base, suffix)) if SUFFIXES.contains(&suffix) => base,
        _ => subtype,
    };
    let subtype = subtype.strip_prefix("x-").unwrap_or(subtype);
    match subtype.strip_prefix("vnd.") {
        Some(tree) => tree.split_once('.').map_or(tree, |(_vendor, rest)| rest),
        None => subtype,
    }
}

// --- the panel's side: the view columns themselves ---

impl FilePanel {
    /// A view column for each of [`Column::ALL`], hidden until `initialize` has read the
    /// settings and put them in order.
    pub(super) fn create_columns(&self) {
        let imp = self.imp();
        let mut built = Vec::with_capacity(Column::ALL.len());

        for column in Column::ALL {
            let factory = gtk::SignalListItemFactory::new();
            factory.connect_setup(move |_, item| {
                let label = gtk::Label::builder()
                    .xalign(column.xalign())
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                    item.set_child(Some(&label));
                    // The column's own style, and the row's mark.
                    super::marks::show_mark(item, &label, column.style(), None);
                }
            });
            factory.connect_bind(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_, item| {
                    let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                        return;
                    };
                    let (Some(entry), Some(label)) = (
                        item.item().and_downcast::<FileEntry>(),
                        item.child().and_downcast::<gtk::Label>(),
                    ) else {
                        return;
                    };
                    let Some(formats) = panel.formats() else {
                        return;
                    };
                    label.set_text(&column.text(&entry, &formats));
                    // The short type is a name for those who know it; the description is
                    // for everyone else.
                    if column == Column::Type {
                        let description =
                            entry.content_type().map(gio::content_type_get_description);
                        label.set_tooltip_text(description.as_deref());
                    }
                }
            ));

            let view_column = gtk::ColumnViewColumn::builder()
                .title(column.title())
                .factory(&factory)
                .resizable(true)
                .visible(false)
                .build();
            imp.column_view.append_column(&view_column);
            built.push((column, view_column));
        }
        imp.columns.replace(built);
    }

    /// Puts the columns as the settings say, and keeps them so.
    pub(super) fn connect_columns(&self, settings: &gio::Settings) {
        let imp = self.imp();
        imp.full_dates.set(settings.boolean(FULL_DATES_KEY));
        imp.numeric_permissions.set(settings.boolean(NUMERIC_PERMISSIONS_KEY));
        self.apply_column_layout();
        self.size_columns();

        for key in [ORDER_KEY, VISIBLE_KEY] {
            settings.connect_changed(
                Some(key),
                glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    move |_, _| panel.apply_column_layout()
                ),
            );
        }
        settings.connect_changed(
            Some(FULL_DATES_KEY),
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |settings, key| {
                    panel.imp().full_dates.set(settings.boolean(key));
                    panel.size_columns();
                    panel.redraw_columns(Column::is_date);
                    for view_column in panel.list_columns() {
                        let factory = view_column.factory();
                        view_column.set_factory(None::<&gtk::ListItemFactory>);
                        view_column.set_factory(factory.as_ref());
                    }
                }
            ),
        );
        // After the application's own handler, which has the sizes written the new way.
        settings.connect_changed(
            Some(crate::utils::BINARY_SIZES_KEY),
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_, _| {
                    panel.size_columns();
                    panel.redraw_columns(|column| column == Column::Size);
                }
            ),
        );
        settings.connect_changed(
            Some(NUMERIC_PERMISSIONS_KEY),
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |settings, key| {
                    panel.imp().numeric_permissions.set(settings.boolean(key));
                    panel.size_columns();
                    panel.redraw_columns(|column| column == Column::Permissions);
                }
            ),
        );
    }

    /// How the cells are to write what they show, as of now.
    pub(super) fn formats(&self) -> Option<Formats> {
        let imp = self.imp();
        Some(Formats {
            now: glib::DateTime::now_local().ok()?,
            full_dates: imp.full_dates.get(),
            numeric_permissions: imp.numeric_permissions.get(),
        })
    }

    /// Orders the columns after the name as `column-order` says and shows those
    /// `visible-columns` names.
    fn apply_column_layout(&self) {
        let imp = self.imp();
        let Some(settings) = imp.settings.get() else {
            return;
        };
        let read =
            |key| -> Vec<String> { settings.strv(key).iter().map(|id| id.to_string()).collect() };
        let wanted: Vec<(gtk::ColumnViewColumn, bool)> = {
            let columns = imp.columns.borrow();
            layout(&read(ORDER_KEY), &read(VISIBLE_KEY))
                .into_iter()
                .filter_map(|(column, shown)| {
                    let (_, view_column) = columns.iter().find(|(built, _)| *built == column)?;
                    Some((view_column.clone(), shown))
                })
                .collect()
        };

        // In another order, they are taken out and put back in it, after the name, the
        // search's folder and the wastebasket's and the recent files' own (lists.rs).
        // Moved with `insert_column` instead, GTK put the header right and the cells of the
        // rows wrong — the name last of three — once hidden columns stood before them.
        let present = imp.column_view.columns();
        let current: Vec<gtk::ColumnViewColumn> = (0..present.n_items())
            .filter_map(|i| present.item(i).and_downcast::<gtk::ColumnViewColumn>())
            .filter(|view_column| wanted.iter().any(|(column, _)| column == view_column))
            .collect();
        let in_order = current.len() == wanted.len()
            && current.iter().zip(&wanted).all(|(present, (wanted, _))| present == wanted);
        if !in_order {
            for (view_column, _) in &wanted {
                imp.column_view.remove_column(view_column);
            }
            for (view_column, _) in &wanted {
                imp.column_view.append_column(view_column);
            }
        }
        for (view_column, shown) in &wanted {
            view_column.set_visible(*shown);
        }
        if !in_order {
            // A column taken out was taken out of the view's sorter too.
            self.show_sort_in_header();
        }
    }

    /// Gives each column the width of a wide value of its kind, or of its title with the
    /// sort arrow beside it, whichever is wider.
    fn size_columns(&self) {
        // A cell's padding on either side (Adwaita's 6 px) and the 1 px of border every cell
        // after the first has; and the arrow and its spacing in a header. Without the border
        // a value exactly as wide as the widest sample — "1023,9 МиБ" — lost its last letter.
        const CELL_PADDING: i32 = 13;
        const ARROW: i32 = 22;

        let imp = self.imp();
        let Some(formats) = self.formats() else {
            return;
        };
        let width_of = |text: &str, classes: &[&str]| {
            let label = gtk::Label::new(Some(text));
            for class in classes {
                label.add_css_class(class);
            }
            label.measure(gtk::Orientation::Horizontal, -1).1
        };
        for (column, view_column) in imp.columns.borrow().iter() {
            let samples = column.samples(&formats);
            let sample = samples.iter().map(|text| width_of(text, column.style())).max();
            let sample = sample.unwrap_or_default();
            let title = width_of(&column.title(), &[]) + ARROW;
            view_column.set_fixed_width(sample.max(title) + CELL_PADDING);
        }
        // Dates, as wide as the modified column's.
        let date = Column::Modified.samples(&formats);
        let date = date.iter().map(|text| width_of(text, Column::Modified.style())).max();
        let date = date.unwrap_or_default();
        for view_column in self.list_columns() {
            let title = width_of(&view_column.title().unwrap_or_default(), &[]) + ARROW;
            view_column.set_fixed_width(date.max(title) + CELL_PADDING);
        }
    }

    /// Binds the cells of the columns `which` picks afresh: for a new way of writing dates,
    /// or for types learnt from the contents. Setting the factory again rebuilds that
    /// column's cells and touches nothing else — not the selection, not the cursor.
    fn redraw_columns(&self, which: impl Fn(Column) -> bool) {
        for (column, view_column) in self.imp().columns.borrow().iter() {
            if which(*column) {
                let factory = view_column.factory();
                view_column.set_factory(None::<&gtk::ListItemFactory>);
                view_column.set_factory(factory.as_ref());
            }
        }
    }
}

impl FilePanel {
    /// Finds out, from the contents, the types of the files whose names say nothing — once
    /// the listing is on screen, which is the point: see `directory::sniff_types_async`.
    /// What the next read cancels is the read just done, so going elsewhere stops it.
    pub(super) fn learn_unclaimed_types(&self) {
        let imp = self.imp();
        let store = imp.store();
        let files: Vec<(PathBuf, String)> = (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<FileEntry>())
            // A row the folder's watch kept has learnt its type already.
            .filter(|entry| {
                !entry.is_parent()
                    && entry.data().wants_sniffing()
                    && entry.content_type().is_none()
            })
            .map(|entry| (entry.path(), entry.name()))
            .collect();
        if files.is_empty() {
            return;
        }
        let cancellable =
            imp.listing_cancellable.borrow_mut().get_or_insert_with(gio::Cancellable::new).clone();
        let panel = glib::SendWeakRef::from(self.downgrade());
        super::directory::sniff_types_async(files, cancellable, move |found| {
            if let Some(panel) = panel.upgrade() {
                panel.take_learnt_types(found);
            }
        });
    }

    fn take_learnt_types(&self, found: Vec<(PathBuf, String)>) {
        let imp = self.imp();
        let mut found: HashMap<PathBuf, String> = found.into_iter().collect();
        let store = imp.store();
        for entry in (0..store.n_items()).filter_map(|i| store.item(i).and_downcast::<FileEntry>())
        {
            if let Some(content_type) = found.remove(&entry.path()) {
                entry.learn_type(content_type);
            }
        }
        let is_type = |column| matches!(column, Column::Type | Column::MimeType);
        if matches!(imp.sort_order.get().by, SortBy::Column(column) if is_type(column)) {
            self.resort();
        }
        self.redraw_columns(is_type);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_entry::{Details, EntryData};

    fn local(y: i32, mo: i32, d: i32, h: i32, mi: i32) -> glib::DateTime {
        glib::DateTime::from_local(y, mo, d, h, mi, 0.0).unwrap()
    }

    /// The unit tests run in the C locale and see the msgids: English formats.
    #[test]
    fn a_date_is_relative_unless_asked_for_in_full() {
        let now = local(2026, 10, 21, 15, 0);
        let at = |y, mo, d, h, mi| local(y, mo, d, h, mi).to_unix();

        assert_eq!(format_date(at(2026, 10, 21, 9, 5), &now, false), "09:05");
        assert_eq!(format_date(at(2026, 10, 20, 23, 59), &now, false), "Yesterday");
        assert_eq!(format_date(at(2026, 8, 7, 9, 41), &now, false), "Aug 7");
        assert_eq!(format_date(at(2025, 12, 31, 9, 41), &now, false), "Dec 31 2025");

        assert_eq!(format_date(at(2026, 10, 21, 9, 5), &now, true), "2026-10-21 09:05");
        assert_eq!(format_date(at(2025, 12, 31, 9, 41), &now, true), "2025-12-31 09:41");
    }

    #[test]
    fn a_date_in_the_future_is_shown_in_full() {
        let now = local(2026, 10, 21, 15, 0);
        let later_today = local(2026, 10, 21, 18, 0).to_unix();
        assert_eq!(format_date(later_today, &now, false), "2026-10-21 18:00");
    }

    #[test]
    fn yesterday_is_the_calendar_day_not_the_last_24_hours() {
        let now = local(2026, 1, 1, 0, 30);
        assert_eq!(format_date(local(2025, 12, 31, 23, 0).to_unix(), &now, false), "Yesterday");
        assert_eq!(format_date(local(2025, 12, 30, 23, 0).to_unix(), &now, false), "Dec 30 2025");
    }

    #[test]
    fn permissions_read_as_ls_writes_them() {
        assert_eq!(permissions(libc::S_IFREG | 0o644, false), "-rw-r--r--");
        assert_eq!(permissions(libc::S_IFDIR | 0o755, true), "drwxr-xr-x");
        assert_eq!(permissions(libc::S_IFLNK | 0o777, false), "lrwxrwxrwx");
        assert_eq!(permissions(libc::S_IFREG | 0o4755, false), "-rwsr-xr-x");
        assert_eq!(permissions(libc::S_IFREG | 0o2644, false), "-rw-r-Sr--");
        assert_eq!(permissions(libc::S_IFDIR | 0o1777, true), "drwxrwxrwt");
        assert_eq!(permissions(libc::S_IFDIR | 0o1770, true), "drwxrwx--T");
    }

    /// A backend may send the permission bits alone; the row knows what the entry is.
    #[test]
    fn a_mode_without_its_kind_takes_it_from_the_entry() {
        assert_eq!(permissions(0o755, true), "drwxr-xr-x");
        assert_eq!(permissions(0o600, false), "-rw-------");
    }

    #[test]
    fn permissions_read_as_chmod_takes_them_when_asked_for_numbers() {
        assert_eq!(permission_digits(libc::S_IFREG | 0o644), "644");
        assert_eq!(permission_digits(libc::S_IFDIR | 0o750), "750");
        assert_eq!(permission_digits(0o600), "600");
        assert_eq!(permission_digits(libc::S_IFREG | 0o4755), "4755");
        assert_eq!(permission_digits(libc::S_IFDIR | 0o1777), "1777");
        assert_eq!(permission_digits(0), "000");
    }

    #[test]
    fn a_type_is_shortened_to_what_tells_it_apart() {
        for (full, short) in [
            ("application/pdf", "pdf"),
            ("text/x-rust", "rust"),
            ("application/toml", "toml"),
            ("image/svg+xml", "svg"),
            ("application/x-compressed-tar", "compressed-tar"),
            ("application/vnd.oasis.opendocument.text", "opendocument.text"),
            ("application/vnd.ms-excel", "ms-excel"),
            ("application/vnd.google-apps.document", "document"),
            ("text/x-c++src", "c++src"),
            ("text/plain", "text"),
            ("image/png", "png"),
        ] {
            assert_eq!(short_type(full), short, "{full}");
        }
    }

    #[test]
    fn the_settings_are_read_leniently() {
        let all = |visible: &[&str]| layout(&["size", "bogus", "type", "size"], visible);
        let columns = all(&["size", "owner", "bogus"]);
        let ids: Vec<&str> = columns.iter().map(|(column, _)| column.id()).collect();
        // The named ones first, once each; the rest in their default order.
        assert_eq!(
            ids,
            [
                "size",
                "type",
                "modified",
                "permissions",
                "owner",
                "group",
                "accessed",
                "created",
                "mime-type"
            ]
        );
        let shown: Vec<&str> =
            columns.iter().filter(|(_, shown)| *shown).map(|(column, _)| column.id()).collect();
        assert_eq!(shown, ["size", "owner"]);
    }

    #[test]
    fn every_column_has_an_id_that_leads_back_to_it() {
        for column in Column::ALL {
            assert_eq!(Column::from_id(column.id()), Some(column));
        }
    }

    #[test]
    fn a_folder_shows_neither_size_nor_type() {
        let formats = |numeric_permissions| Formats {
            now: local(2026, 10, 21, 15, 0),
            full_dates: false,
            numeric_permissions,
        };
        let folder = EntryData {
            is_dir: true,
            details: Details { mode: Some(libc::S_IFDIR | 0o755), ..Details::default() },
            ..EntryData::default()
        };
        assert_eq!(Column::Size.text(&folder, &formats(false)), "");
        assert_eq!(Column::Type.text(&folder, &formats(false)), "");
        assert_eq!(Column::Permissions.text(&folder, &formats(false)), "drwxr-xr-x");
        assert_eq!(Column::Permissions.text(&folder, &formats(true)), "755");
    }
}
