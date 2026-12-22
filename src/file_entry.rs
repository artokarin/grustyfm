// SPDX-License-Identifier: GPL-3.0-or-later

//! A file record for a panel's list.
//!
//! [`EntryData`] is what reading a directory produces: plain values, read on a worker
//! thread, which can cross to the main one. A [`FileEntry`] is one of those wrapped in a
//! GObject, so that it can live directly in a `gio::ListStore`. The panel used to hold a
//! `StringList` of display names alongside a parallel `Vec<FileEntry>`, which meant the
//! path had to be reassembled from the interface string.

use glib::prelude::*;
use glib::subclass::prelude::*;
use std::cell::{Cell, OnceCell};
use std::path::{Path, PathBuf};

/// One directory entry, in a form that can be sent between threads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntryData {
    /// What the row says, which is not always the last component of `path`: on Google
    /// Drive the path ends in the object's id and this is its title.
    pub name: String,
    pub path: PathBuf,
    /// A link to a directory is a directory as far as the list is concerned, otherwise
    /// there would be no entering it.
    pub is_dir: bool,
    pub is_symlink: bool,
    /// A symbolic link whose target does not resolve.
    pub is_broken: bool,
    pub details: Details,
    /// What the name is sorted and found by (`sorting::SortKey`), worked out with the rest
    /// on the worker.
    pub sort_key: crate::file_panel::sorting::SortKey,
}

/// A file on its way out of the list — into a dialog, onto another panel — as its row knew it:
/// what is said of it needs no question to a disk that may not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub path: PathBuf,
    /// What the row says: see [`EntryData::name`].
    pub name: String,
    /// Whether it is a folder, a link to one being a link. `None` for a file dropped by
    /// another program, which no row of ours is about.
    pub folder: Option<bool>,
}

impl Named {
    /// A file no row says anything of: by the last component of its path.
    pub fn by_path(path: PathBuf) -> Self {
        let name =
            path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        Named { path, name, folder: None }
    }

    /// Whether it is a folder, asked of the disk where no row has said.
    pub fn is_folder(&self, cancellable: &gio::Cancellable) -> bool {
        self.folder.unwrap_or_else(|| crate::gfile::is_dir(&self.path, cancellable))
    }
}

impl From<&FileEntry> for Named {
    fn from(row: &FileEntry) -> Self {
        Named {
            path: row.path(),
            name: row.name(),
            folder: Some(row.is_dir() && !row.is_symlink()),
        }
    }
}

/// The paths alone, for what asks nothing else.
pub fn paths_of(files: &[Named]) -> Vec<PathBuf> {
    files.iter().map(|file| file.path.clone()).collect()
}

/// What the list's columns show besides the name — of the link's target, for a link
/// that resolves. Any of it may be unknown: a folder has no size worth showing, WebDAV
/// keeps no modes, a name with no extension says nothing about the type.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    /// Files only.
    pub size: Option<u64>,
    /// Unix seconds, as all three times are.
    pub modified: Option<i64>,
    pub accessed: Option<i64>,
    pub created: Option<i64>,
    /// `st_mode`, the file type bits included.
    pub mode: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
    /// The MIME type the name suggests; files only. Where it suggests none, a local file
    /// is opened once the listing has landed ([`FileEntry::learn_type`]).
    pub content_type: Option<String>,
    /// In the wastebasket: where the item was, and when it went in. The row is named by the
    /// name it had there, its own in the trash's `files` being one made unique.
    pub original: Option<PathBuf>,
    pub deleted: Option<i64>,
    /// Among the recent files: when it was last opened.
    pub used: Option<i64>,
}

impl EntryData {
    /// Whether this is a regular file, as far as is known: not a folder, not a link that
    /// leads nowhere, and — where the place keeps modes — not a FIFO, a socket or a device.
    /// Where it keeps none (WebDAV, a phone) there are none of those either.
    pub fn is_file(&self) -> bool {
        !self.is_dir
            && !self.is_broken
            && self.details.mode.is_none_or(|mode| mode & libc::S_IFMT == libc::S_IFREG)
    }

    /// Whether the type is to be found out from the contents: a regular file with
    /// something in it, whose name says nothing. Not a FIFO or a device — opening one
    /// blocks or does worse — and not an empty file, which has nothing to tell by.
    pub fn wants_sniffing(&self) -> bool {
        let regular = self.details.mode.is_some_and(|mode| mode & libc::S_IFMT == libc::S_IFREG);
        self.details.content_type.is_none()
            && !self.is_dir
            && !self.is_broken
            && regular
            && self.details.size.is_some_and(|size| size > 0)
    }
}

/// A row of the list as the columns and the sort see it: what was read, and the type, which
/// a [`FileEntry`] may learn after the listing has landed.
pub trait Row {
    fn data(&self) -> &EntryData;

    fn content_type(&self) -> Option<&str> {
        self.data().details.content_type.as_deref()
    }
}

impl Row for EntryData {
    fn data(&self) -> &EntryData {
        self
    }
}

mod imp {
    use super::*;

    /// What was read never changes after construction, hence `OnceCell` and not
    /// `RefCell`; only the mark does.
    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::FileEntry)]
    pub struct FileEntry {
        pub data: OnceCell<EntryData>,
        pub is_parent: Cell<bool>,
        /// The type found out from the contents, for a name that says nothing.
        pub learned_type: OnceCell<String>,
        /// Marked, as Total Commander and Midnight Commander mark a file: what the
        /// operations take (`file_panel::marks`). A property, so that the cells follow it.
        #[property(get, set = Self::set_marked, explicit_notify)]
        pub marked: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FileEntry {
        const NAME: &'static str = "GrustyFmFileEntry";
        type Type = super::FileEntry;
    }

    #[glib::derived_properties]
    impl ObjectImpl for FileEntry {}

    impl FileEntry {
        /// Notifies only a change: marking all of a long list would otherwise wake every
        /// cell bound to it. ".." is never marked — it is no file to act on.
        fn set_marked(&self, marked: bool) {
            if marked && self.is_parent.get() {
                return;
            }
            if self.marked.replace(marked) != marked {
                self.obj().notify_marked();
            }
        }
    }
}

glib::wrapper! {
    pub struct FileEntry(ObjectSubclass<imp::FileEntry>);
}

impl FileEntry {
    /// A record for one entry of a directory. Main thread only, being a GObject; see
    /// `file_panel::directory`.
    pub fn from_data(data: EntryData) -> Self {
        Self::build(data, false)
    }

    /// The ".." row: its path leads to the parent directory, so entering it is no
    /// different from entering an ordinary folder.
    pub fn parent_link(parent: &Path) -> Self {
        let data = EntryData {
            name: "..".to_string(),
            path: parent.to_path_buf(),
            is_dir: true,
            ..EntryData::default()
        };
        Self::build(data, true)
    }

    fn build(data: EntryData, is_parent: bool) -> Self {
        let object: Self = glib::Object::new();
        let imp = object.imp();
        imp.data.set(data).expect("the object was just created");
        imp.is_parent.set(is_parent);
        object
    }

    /// Everything the row knows.
    pub fn data(&self) -> &EntryData {
        self.imp().data.get().expect("set at construction")
    }

    pub fn name(&self) -> String {
        self.data().name.clone()
    }

    pub fn path(&self) -> PathBuf {
        self.data().path.clone()
    }

    pub fn is_dir(&self) -> bool {
        self.data().is_dir
    }

    pub fn is_symlink(&self) -> bool {
        self.data().is_symlink
    }

    /// A symbolic link whose target does not resolve.
    pub fn is_broken(&self) -> bool {
        self.data().is_broken
    }

    /// The ".." row rather than a real directory entry.
    pub fn is_parent(&self) -> bool {
        self.imp().is_parent.get()
    }

    /// The MIME type: the one the name suggests, or the one learnt from the contents.
    pub fn content_type(&self) -> Option<&str> {
        self.data()
            .details
            .content_type
            .as_deref()
            .or_else(|| self.imp().learned_type.get().map(String::as_str))
    }

    /// Records the type found out from the contents. Once: a type does not change while
    /// the row lives, and a new listing brings new rows.
    pub fn learn_type(&self, content_type: String) {
        let _ = self.imp().learned_type.set(content_type);
    }
}

impl Row for FileEntry {
    fn data(&self) -> &EntryData {
        FileEntry::data(self)
    }

    fn content_type(&self) -> Option<&str> {
        FileEntry::content_type(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How a directory entry is classified is decided in `file_panel::directory`, and
    /// tested there. What is left here is the object itself: that it keeps what it was
    /// given, and that the ".." row behaves like the directory it stands for.

    #[test]
    fn from_data_keeps_every_field() {
        let data = EntryData {
            name: "a.txt".to_string(),
            path: PathBuf::from("/tmp/a.txt"),
            is_symlink: true,
            is_broken: true,
            details: Details { size: Some(3), ..Details::default() },
            ..EntryData::default()
        };
        let entry = FileEntry::from_data(data.clone());

        assert_eq!(entry.data(), &data);
        assert_eq!(entry.name(), "a.txt");
        assert_eq!(entry.path(), PathBuf::from("/tmp/a.txt"));
        assert!(!entry.is_dir());
        assert!(entry.is_symlink());
        assert!(entry.is_broken());
        assert!(!entry.is_parent());
    }

    #[test]
    fn a_learnt_type_stands_in_for_the_one_the_name_did_not_give() {
        let entry = FileEntry::from_data(EntryData::default());
        assert_eq!(entry.content_type(), None);
        entry.learn_type("text/plain".to_string());
        assert_eq!(entry.content_type(), Some("text/plain"));
    }

    #[test]
    fn only_a_regular_file_with_contents_and_no_type_wants_sniffing() {
        let file = |mode, size, content_type: Option<&str>| EntryData {
            details: Details {
                mode: Some(mode),
                size,
                content_type: content_type.map(String::from),
                ..Details::default()
            },
            ..EntryData::default()
        };
        assert!(file(libc::S_IFREG | 0o644, Some(3), None).wants_sniffing());
        assert!(!file(libc::S_IFREG | 0o644, Some(3), Some("text/plain")).wants_sniffing());
        assert!(!file(libc::S_IFREG | 0o644, Some(0), None).wants_sniffing());
        assert!(!file(libc::S_IFIFO | 0o644, Some(3), None).wants_sniffing());
    }

    #[test]
    fn parent_link_points_at_parent() {
        let entry = FileEntry::parent_link(Path::new("/home"));
        assert!(entry.is_parent());
        assert!(entry.is_dir());
        assert_eq!(entry.name(), "..");
        assert_eq!(entry.path(), PathBuf::from("/home"));
        assert_eq!(entry.data().details, Details::default());
    }
}
