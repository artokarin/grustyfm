//! Reading a directory into the panel's list model.

use gio::prelude::*;
use std::path::Path;
use tracing::warn;

use crate::file_entry::FileEntry;
use crate::utils;

/// Re-reads the directory into the panel's model.
pub(super) fn refresh_directory(store: &gio::ListStore, path: &Path, show_hidden: bool) {
    let entries = read_entries(path, show_hidden);
    store.splice(0, store.n_items(), &entries);
}

/// The directory's contents: ".." first, then directories, then files by name.
fn read_entries(path: &Path, show_hidden: bool) -> Vec<FileEntry> {
    let mut entries = Vec::new();

    let read_dir = match std::fs::read_dir(path) {
        Ok(read_dir) => read_dir,
        Err(error) => {
            warn!(path = %path.display(), %error, "Failed to read directory contents");
            return entries;
        }
    };

    for dir_entry in read_dir.flatten() {
        match FileEntry::from_dir_entry(&dir_entry) {
            Ok(entry) => {
                if !show_hidden && utils::is_hidden_file(&entry.path()) {
                    continue;
                }
                entries.push(entry);
            }
            Err(error) => warn!(
                path = %dir_entry.path().display(),
                %error,
                "Failed to determine entry type"
            ),
        }
    }

    entries.sort_by(|a, b| match (a.is_dir(), b.is_dir()) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name().to_lowercase().cmp(&b.name().to_lowercase()),
    });

    // At the root there is nowhere to go up to
    if let Some(parent) = path.parent() {
        entries.insert(0, FileEntry::parent_link(parent));
    }

    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn names(entries: &[FileEntry]) -> Vec<String> {
        entries.iter().map(|e| e.name()).collect()
    }

    #[test]
    fn parent_link_goes_first() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"").unwrap();

        let entries = read_entries(dir.path(), false);
        assert!(entries[0].is_parent());
        assert_eq!(entries[0].path(), dir.path().parent().unwrap());
    }

    #[test]
    fn directories_sort_before_files_case_insensitively() {
        let dir = tempfile::TempDir::new().unwrap();
        for name in ["b.txt", "A.txt"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        for name in ["zeta", "Alpha"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }

        let entries = read_entries(dir.path(), false);
        assert_eq!(names(&entries), ["..", "Alpha", "zeta", "A.txt", "b.txt"]);
    }

    #[test]
    fn hidden_files_respect_the_flag() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("visible.txt"), b"").unwrap();
        std::fs::write(dir.path().join(".hidden"), b"").unwrap();

        assert_eq!(names(&read_entries(dir.path(), false)), ["..", "visible.txt"]);
        assert_eq!(
            names(&read_entries(dir.path(), true)),
            ["..", ".hidden", "visible.txt"]
        );
    }

    #[test]
    fn broken_symlink_is_listed() {
        let dir = tempfile::TempDir::new().unwrap();
        symlink("/nonexistent_target_12345", dir.path().join("broken.link")).unwrap();

        let entries = read_entries(dir.path(), false);
        assert_eq!(names(&entries), ["..", "broken.link"]);
        assert!(entries[1].is_broken());
    }

    #[test]
    fn symlink_to_directory_sorts_with_directories() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("a.txt"), b"").unwrap();
        symlink("target", dir.path().join("b.link")).unwrap();

        let entries = read_entries(dir.path(), false);
        assert_eq!(names(&entries), ["..", "b.link", "target", "a.txt"]);
    }

    #[test]
    fn unreadable_directory_yields_nothing() {
        let entries = read_entries(Path::new("/nonexistent_dir_12345"), false);
        assert!(entries.is_empty());
    }
}
