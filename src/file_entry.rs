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
    /// Broken symbolic links reach the list like everything else: the type comes from
    /// `DirEntry::file_type()`, which is an lstat and does not follow the link. The
    /// target is resolved separately and only for a link; failure means the link is
    /// broken, not that the entry should be dropped. This used to be
    /// `path.metadata()?`, and such entries silently vanished from the panel.
    pub fn from_dir_entry(entry: &std::fs::DirEntry) -> std::io::Result<Self> {
        let file_type = entry.file_type()?;
        let is_symlink = file_type.is_symlink();
        let path = entry.path();

        let (is_dir, is_broken) = if is_symlink {
            match path.metadata() {
                Ok(metadata) => (metadata.is_dir(), false),
                Err(_) => (false, true),
            }
        } else {
            (file_type.is_dir(), false)
        };

        let name = entry.file_name().to_string_lossy().to_string();

        Ok(Self::build(name, path, is_dir, is_symlink, is_broken, false))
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
    use std::os::unix::fs::symlink;

    /// Reads the entry with the given name out of a directory.
    fn entry_named(dir: &Path, name: &str) -> Option<FileEntry> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .find(|e| e.file_name() == name)
            .map(|e| FileEntry::from_dir_entry(&e).unwrap())
    }

    #[test]
    fn plain_file_is_not_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"hi").unwrap();

        let entry = entry_named(dir.path(), "a.txt").unwrap();
        assert_eq!(entry.name(), "a.txt");
        assert_eq!(entry.path(), dir.path().join("a.txt"));
        assert!(!entry.is_dir());
        assert!(!entry.is_symlink());
        assert!(!entry.is_broken());
        assert!(!entry.is_parent());
    }

    #[test]
    fn plain_directory_is_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();

        let entry = entry_named(dir.path(), "sub").unwrap();
        assert!(entry.is_dir());
        assert!(!entry.is_symlink());
    }

    #[test]
    fn symlink_to_directory_is_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        symlink("sub", dir.path().join("dir.link")).unwrap();

        let entry = entry_named(dir.path(), "dir.link").unwrap();
        assert!(entry.is_symlink());
        assert!(!entry.is_broken());
        // is_dir follows the link, otherwise there would be no entering it
        assert!(entry.is_dir());
    }

    #[test]
    fn symlink_to_file_is_not_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"hi").unwrap();
        symlink("a.txt", dir.path().join("file.link")).unwrap();

        let entry = entry_named(dir.path(), "file.link").unwrap();
        assert!(entry.is_symlink());
        assert!(!entry.is_broken());
        assert!(!entry.is_dir());
    }

    #[test]
    fn broken_symlink_is_kept_and_marked() {
        let dir = tempfile::TempDir::new().unwrap();
        symlink("/nonexistent_target_12345", dir.path().join("broken.link")).unwrap();

        let entry = entry_named(dir.path(), "broken.link")
            .expect("a broken link must reach the list");
        assert!(entry.is_symlink());
        assert!(entry.is_broken());
        assert!(!entry.is_dir());
        assert_eq!(entry.path(), dir.path().join("broken.link"));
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
