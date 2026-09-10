//! Reading a directory into the panel's list model.
//!
//! Reading and sorting happen on a worker thread; only the model update runs on the
//! main thread. Doing all of it inline froze the window for as long as the directory
//! took to read — on a network mount or a very large folder, long enough that the
//! application looked hung, with nothing to cancel.
//!
//! The two halves are kept apart by what can cross a thread boundary: [`FileEntry`] is
//! a GObject and is not `Send`, so the worker produces plain [`EntryData`] and the
//! objects are built here, on the main thread, where making them costs nothing.

use gio::prelude::*;
use gtk::glib;
use std::path::{Path, PathBuf};
use tracing::warn;

use crate::file_entry::FileEntry;
use crate::utils;

/// One directory entry, in a form that can be sent between threads.
pub(super) struct EntryData {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_broken: bool,
}

/// The contents of a directory, ready to be turned into list items.
pub(super) struct DirectoryListing {
    pub entries: Vec<EntryData>,
    /// The parent, when there is one — the ".." row.
    pub parent: Option<PathBuf>,
}

/// Reads the directory on a worker thread and updates the model on the main one.
///
/// `generation` is the value the panel had when the read was asked for; `is_current`
/// is asked, on the main thread, whether it still is. A user walking quickly through
/// directories starts several reads, and they can finish in any order — without this
/// the slowest one would win and the panel would end up showing a directory the user
/// had already left.
pub(super) fn refresh_directory_async<F>(
    store: &gio::ListStore,
    path: &Path,
    show_hidden: bool,
    is_current: F,
) where
    F: Fn() -> bool + Send + 'static,
{
    let path = path.to_path_buf();
    let store = glib::thread_guard::ThreadGuard::new(store.clone());

    crate::thread_pool::spawn(move || {
        let listing = read_listing(&path, show_hidden);

        glib::idle_add_once(move || {
            if !is_current() {
                return;
            }
            apply_listing(store.get_ref(), listing);
        });
    });
}

/// Re-reads the directory into the panel's model, without leaving the current thread.
///
/// Used for the very first load only, where the window is not up yet and the panels
/// must hold their contents before focus is given to one of them: `grab_focus` on an
/// empty list model leaves no focused row.
pub(super) fn refresh_directory_blocking(
    store: &gio::ListStore,
    path: &Path,
    show_hidden: bool,
) {
    apply_listing(store, read_listing(path, show_hidden));
}

/// Turns a listing into list items. Main thread only — these are GObjects.
fn apply_listing(store: &gio::ListStore, listing: DirectoryListing) {
    let mut entries: Vec<FileEntry> = Vec::with_capacity(listing.entries.len() + 1);

    // At the root there is nowhere to go up to
    if let Some(parent) = listing.parent {
        entries.push(FileEntry::parent_link(&parent));
    }

    entries.extend(listing.entries.into_iter().map(|data| {
        FileEntry::from_data(
            data.name,
            data.path,
            data.is_dir,
            data.is_symlink,
            data.is_broken,
        )
    }));

    store.splice(0, store.n_items(), &entries);
}

/// The directory's contents: directories first, then files, both by name.
///
/// The ".." row does not come from `Path::parent` but from [`crate::archive::parent_of`]:
/// at the top of a mounted archive the real parent is the gvfs mount directory, which
/// lists every mount in the session and is not where the user came from.
fn read_listing(path: &Path, show_hidden: bool) -> DirectoryListing {
    let mut entries = Vec::new();

    let read_dir = match std::fs::read_dir(path) {
        Ok(read_dir) => read_dir,
        Err(error) => {
            warn!(path = %path.display(), %error, "Failed to read directory contents");
            return DirectoryListing {
                entries,
                parent: crate::archive::parent_of(path),
            };
        }
    };

    for dir_entry in read_dir.flatten() {
        match read_entry(&dir_entry) {
            Ok(entry) => {
                if !show_hidden && utils::is_hidden_file(&entry.path) {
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

    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    DirectoryListing {
        entries,
        parent: crate::archive::parent_of(path),
    }
}

/// Everything about one entry that the list needs.
///
/// Broken symbolic links reach the list like everything else: the type comes from
/// `DirEntry::file_type()`, which is an lstat and does not follow the link. The target
/// is resolved separately and only for a link; failure means the link is broken, not
/// that the entry should be dropped. This used to be `path.metadata()?`, and such
/// entries silently vanished from the panel.
fn read_entry(entry: &std::fs::DirEntry) -> std::io::Result<EntryData> {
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

    Ok(EntryData {
        name: entry.file_name().to_string_lossy().to_string(),
        path,
        is_dir,
        is_symlink,
        is_broken,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(listing: &DirectoryListing) -> Vec<String> {
        listing.entries.iter().map(|e| e.name.clone()).collect()
    }

    #[test]
    fn directories_come_before_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        std::fs::create_dir(tmp.path().join("zzz")).unwrap();

        let listing = read_listing(tmp.path(), false);
        assert_eq!(names(&listing), vec!["zzz", "a.txt"]);
    }

    #[test]
    fn sorting_ignores_case() {
        let tmp = tempfile::TempDir::new().unwrap();
        for name in ["b.txt", "A.txt", "c.txt"] {
            std::fs::write(tmp.path().join(name), b"x").unwrap();
        }

        let listing = read_listing(tmp.path(), false);
        assert_eq!(names(&listing), vec!["A.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn hidden_files_are_left_out_unless_asked_for() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("visible.txt"), b"x").unwrap();
        std::fs::write(tmp.path().join(".hidden"), b"x").unwrap();

        assert_eq!(names(&read_listing(tmp.path(), false)), vec!["visible.txt"]);
        assert_eq!(
            names(&read_listing(tmp.path(), true)),
            vec![".hidden", "visible.txt"]
        );
    }

    /// A link with no target must still be listed, and marked as broken.
    #[cfg(unix)]
    #[test]
    fn a_broken_link_is_listed_and_flagged() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::os::unix::fs::symlink("/nonexistent_target_12345", tmp.path().join("broken"))
            .unwrap();

        let listing = read_listing(tmp.path(), false);
        assert_eq!(names(&listing), vec!["broken"]);
        assert!(listing.entries[0].is_broken);
        assert!(listing.entries[0].is_symlink);
        assert!(!listing.entries[0].is_dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_directory_sorts_as_a_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("real")).unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("real"), tmp.path().join("zlink")).unwrap();

        let listing = read_listing(tmp.path(), false);
        assert_eq!(names(&listing), vec!["real", "zlink", "a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_is_not_a_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"hi").unwrap();
        std::os::unix::fs::symlink("a.txt", tmp.path().join("file.link")).unwrap();

        let listing = read_listing(tmp.path(), false);
        let link = listing.entries.iter().find(|e| e.name == "file.link").unwrap();
        assert!(link.is_symlink);
        assert!(!link.is_broken);
        assert!(!link.is_dir);
    }

    #[test]
    fn a_plain_file_carries_no_flags() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"hi").unwrap();

        let listing = read_listing(tmp.path(), false);
        let entry = &listing.entries[0];
        assert_eq!(entry.path, tmp.path().join("a.txt"));
        assert!(!entry.is_dir);
        assert!(!entry.is_symlink);
        assert!(!entry.is_broken);
    }

    #[test]
    fn an_unreadable_directory_yields_an_empty_listing_rather_than_failing() {
        let listing = read_listing(Path::new("/nonexistent_directory_12345"), false);
        assert!(listing.entries.is_empty());
    }

    #[test]
    fn the_root_has_no_parent_row() {
        assert!(read_listing(Path::new("/"), false).parent.is_none());
    }
}
