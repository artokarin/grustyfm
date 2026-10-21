// SPDX-License-Identifier: GPL-3.0-or-later

//! A file record for a panel's list.
//!
//! It is a GObject so that it can live directly in a `gio::ListStore`. The panel used
//! to hold a `StringList` of display names alongside a parallel `Vec<FileEntry>`,
//! which meant the path had to be reassembled from the interface string.

use glib::subclass::prelude::*;
use std::cell::{Cell, OnceCell};
use std::path::{Path, PathBuf};

mod imp {
    use super::*;

    /// The fields never change after construction, hence `OnceCell` and not `RefCell`.
    #[derive(Default)]
    pub struct FileEntry {
        pub name: OnceCell<String>,
        pub path: OnceCell<PathBuf>,
        pub is_dir: Cell<bool>,
        pub is_symlink: Cell<bool>,
        pub is_broken: Cell<bool>,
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
    /// A record for one entry of a directory.
    ///
    /// The values are read on a worker thread and this runs on the main one: a
    /// `FileEntry` is a GObject and cannot cross a thread boundary, whereas the plain
    /// values it is made of can. See `file_panel::directory`.
    pub fn from_data(
        name: String,
        path: PathBuf,
        is_dir: bool,
        is_symlink: bool,
        is_broken: bool,
    ) -> Self {
        Self::build(name, path, is_dir, is_symlink, is_broken, false)
    }

    /// The ".." row: its path leads to the parent directory, so entering it is no
    /// different from entering an ordinary folder.
    pub fn parent_link(parent: &Path) -> Self {
        Self::build("..".to_string(), parent.to_path_buf(), true, false, false, true)
    }

    fn build(
        name: String,
        path: PathBuf,
        is_dir: bool,
        is_symlink: bool,
        is_broken: bool,
        is_parent: bool,
    ) -> Self {
        let object: Self = glib::Object::new();
        let imp = object.imp();

        imp.name.set(name).expect("the object was just created");
        imp.path.set(path).expect("the object was just created");
        imp.is_dir.set(is_dir);
        imp.is_symlink.set(is_symlink);
        imp.is_broken.set(is_broken);
        imp.is_parent.set(is_parent);

        object
    }

    pub fn name(&self) -> String {
        self.imp().name.get().cloned().unwrap_or_default()
    }

    pub fn path(&self) -> PathBuf {
        self.imp().path.get().cloned().unwrap_or_default()
    }

    pub fn is_dir(&self) -> bool {
        self.imp().is_dir.get()
    }

    pub fn is_symlink(&self) -> bool {
        self.imp().is_symlink.get()
    }

    /// A symbolic link whose target does not resolve.
    pub fn is_broken(&self) -> bool {
        self.imp().is_broken.get()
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
        let entry = FileEntry::from_data(
            "a.txt".to_string(),
            PathBuf::from("/tmp/a.txt"),
            false,
            false,
            false,
        );

        assert_eq!(entry.name(), "a.txt");
        assert_eq!(entry.path(), PathBuf::from("/tmp/a.txt"));
        assert!(!entry.is_dir());
        assert!(!entry.is_symlink());
        assert!(!entry.is_broken());
        assert!(!entry.is_parent());
    }

    #[test]
    fn from_data_carries_the_link_flags() {
        let entry = FileEntry::from_data(
            "broken.link".to_string(),
            PathBuf::from("/tmp/broken.link"),
            false,
            true,
            true,
        );

        assert!(entry.is_symlink());
        assert!(entry.is_broken());
        assert!(!entry.is_parent());
    }

    /// A link to a directory is a directory as far as the list is concerned, otherwise
    /// there would be no entering it.
    #[test]
    fn a_directory_link_is_a_directory_to_the_list() {
        let entry = FileEntry::from_data(
            "dir.link".to_string(),
            PathBuf::from("/tmp/dir.link"),
            true,
            true,
            false,
        );

        assert!(entry.is_dir());
        assert!(entry.is_symlink());
    }

    #[test]
    fn parent_link_points_at_parent() {
        let entry = FileEntry::parent_link(Path::new("/home"));
        assert!(entry.is_parent());
        assert!(entry.is_dir());
        assert_eq!(entry.name(), "..");
        assert_eq!(entry.path(), PathBuf::from("/home"));
    }
}
