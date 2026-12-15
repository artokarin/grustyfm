// SPDX-License-Identifier: GPL-3.0-or-later

//! The lists that are not a folder's plain listing — a search's results, the recent files,
//! the wastebasket's top — and what each shows besides: its columns, and its order.
//!
//! **The columns.** The folder column ("Folder", or "Original location" in the
//! wastebasket) is the template's; "Deleted" and "Last opened" are made here, each shown in
//! its own list only. They are the template's neighbours, at 2 and 3, and the columns the
//! preferences choose come after them.
//!
//! **The order.** The recent files and the wastebasket come newest first, as in Nautilus:
//! that is what one looks there for. Their order is their own — a click on a header changes
//! it there and is not saved — and the panel's comes back when the list goes
//! ([`FilePanel::use_list_order`]).

use glib::subclass::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use tr::tr;

use crate::file_entry::FileEntry;

use super::FilePanel;
use super::columns::{Column, format_date};
use super::sorting::{SortBy, SortOrder};

/// The folder column's width in the recent files and the wastebasket: a dozen letters of a
/// path, ellipsized in the middle, the rest by dragging.
const FOLDER_WIDTH: i32 = 170;

/// Which list the panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Listing {
    #[default]
    Folder,
    /// The results of a search.
    Found,
    Recent,
    /// The wastebasket's top, where every trash's items are listed.
    Wastebasket,
}

/// One of the columns only one list has: when an item went into the wastebasket, or when a
/// recent file was last opened.
#[derive(Clone, Copy)]
enum When {
    Deleted,
    Used,
}

impl When {
    fn of(self, entry: &FileEntry) -> Option<i64> {
        let details = &entry.data().details;
        match self {
            When::Deleted => details.deleted,
            When::Used => details.used,
        }
    }

    fn title(self) -> String {
        match self {
            When::Deleted => tr!("file list column" => "Deleted"),
            When::Used => tr!("file list column" => "Last opened"),
        }
    }
}

impl FilePanel {
    /// Makes the "Deleted" and "Last opened" columns, hidden, beside the folder column.
    pub(super) fn create_list_columns(&self) {
        let imp = self.imp();
        for (position, when) in [(2, When::Deleted), (3, When::Used)] {
            let factory = gtk::SignalListItemFactory::new();
            factory.connect_setup(|_, item| {
                let label = gtk::Label::builder()
                    .xalign(Column::Modified.xalign())
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                    item.set_child(Some(&label));
                    super::marks::show_mark(item, &label, Column::Modified.style(), None);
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
                    let text = match (when.of(&entry), panel.formats()) {
                        (Some(at), Some(formats)) => {
                            format_date(at, &formats.now, formats.full_dates)
                        }
                        _ => String::new(),
                    };
                    label.set_text(&text);
                }
            ));
            let column = gtk::ColumnViewColumn::builder()
                .title(when.title())
                .factory(&factory)
                .resizable(true)
                .visible(false)
                .build();
            imp.column_view.insert_column(position, &column);
            let cell = match when {
                When::Deleted => &imp.deleted_column,
                When::Used => &imp.used_column,
            };
            let _ = cell.set(column);
        }
    }

    /// The two columns made here, for what is done to every column: a width, a sorter, the
    /// cells bound again.
    pub(super) fn list_columns(&self) -> Vec<gtk::ColumnViewColumn> {
        let imp = self.imp();
        [imp.deleted_column.get(), imp.used_column.get()].into_iter().flatten().cloned().collect()
    }

    /// Which list the panel holds now.
    fn listing_now(&self) -> Listing {
        match self.imp().results.borrow().as_ref() {
            Some(run) if run.is_recent() => Listing::Recent,
            Some(_) => Listing::Found,
            None if crate::trash::is_top(&self.current_path()) => Listing::Wastebasket,
            None => Listing::Folder,
        }
    }

    /// Shows the columns of the list the panel holds now, in its order — when that is a
    /// list other than the one before.
    pub(super) fn sync_listing(&self) {
        let imp = self.imp();
        let now = self.listing_now();
        if imp.listing.replace(now) == now {
            return;
        }
        imp.folder_column.set_visible(now != Listing::Folder);
        // Beside a column of dates of their own, the name would be squeezed to a few
        // letters by a folder column taking half of what is left: the name takes it all,
        // the folder a width that can be dragged wider. A search's results have no dates.
        let fixed = matches!(now, Listing::Recent | Listing::Wastebasket);
        imp.folder_column.set_expand(!fixed);
        imp.folder_column.set_fixed_width(if fixed { FOLDER_WIDTH } else { -1 });
        imp.folder_column.set_title(Some(&if now == Listing::Wastebasket {
            tr!("file list column" => "Original location")
        } else {
            tr!("file list column" => "Folder")
        }));
        if let Some(column) = imp.deleted_column.get() {
            column.set_visible(now == Listing::Wastebasket);
        }
        if let Some(column) = imp.used_column.get() {
            column.set_visible(now == Listing::Recent);
        }
        match now {
            Listing::Recent => {
                self.use_list_order(SortOrder { by: SortBy::Used, descending: true })
            }
            Listing::Wastebasket => {
                self.use_list_order(SortOrder { by: SortBy::Deleted, descending: true })
            }
            Listing::Folder | Listing::Found => self.end_list_order(),
        }
        self.show_sort_in_header();
    }
}
