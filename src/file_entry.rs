// SPDX-License-Identifier: GPL-3.0-or-later

//! A file record for a panel's list.
//!
//! [`EntryData`] is what reading a directory produces: plain values, read on a worker
//! thread, which can cross to the main one. A [`FileEntry`] is one of those wrapped in a
//! GObject, so that it can live directly in a `gio::ListStore`. The panel used to hold a
//! `StringList` of display names alongside a parallel `Vec<FileEntry>`, which meant the
//! path had to be reassembled from the interface string.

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
    /// What the name is compared by when the list is sorted (`sorting::name_key`), worked
    /// out with the rest on the worker.
    pub sort_key: String,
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
    /// The MIME type, guessed from the name; files only.
    pub content_type: Option<String>,
}

mod imp {
    use super::*;

    /// The fields never change after construction, hence `OnceCell` and not `RefCell`.
    #[derive(Default)]
    pub struct FileEntry {
        pub data: OnceCell<EntryData>,
        pub is_parent: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FileEntry {
        const NAME: &'static str = "GrustyFmFileEntry";
        type Type = super::FileEntry;
    }

    impl ObjectImpl for FileEntry {}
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
            details: Details {
                size: Some(3),
                ..Details::default()
            },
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
    fn parent_link_points_at_parent() {
        let entry = FileEntry::parent_link(Path::new("/home"));
        assert!(entry.is_parent());
        assert!(entry.is_dir());
        assert_eq!(entry.name(), "..");
        assert_eq!(entry.path(), PathBuf::from("/home"));
        assert_eq!(entry.data().details, Details::default());
    }
}
