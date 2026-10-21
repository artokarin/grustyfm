// SPDX-License-Identifier: GPL-3.0-or-later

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
use tr::tr;
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

use crate::file_entry::FileEntry;
use crate::utils;

/// One directory entry, in a form that can be sent between threads.
pub(super) struct EntryData {
    /// What the row says, which is not always the last component of `path`: see
    /// `read_remote_entries`.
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
    /// Why the directory could not be read, when it could not.
    ///
    /// An empty listing used to be the only answer to a directory there was no reading:
    /// no permission, or no such path, and the panel showed the same nothing it shows for
    /// a folder that really is empty. The two have to be distinguishable, so the reason
    /// travels back with the listing and the panel says it.
    pub error: Option<String>,
}

/// Reads the directory on a worker thread and updates the model on the main one.
///
/// `generation` is the value the panel had when the read was asked for; `is_current`
/// is asked, on the main thread, whether it still is. A user walking quickly through
/// directories starts several reads, and they can finish in any order — without this
/// the slowest one would win and the panel would end up showing a directory the user
/// had already left.
pub(super) fn refresh_directory_async<F, G>(
    store: &gio::ListStore,
    path: &Path,
    show_hidden: bool,
    cancellable: gio::Cancellable,
    is_current: F,
    on_done: G,
) where
    F: Fn() -> bool + Send + 'static,
    G: FnOnce(Option<String>) + Send + 'static,
{
    let path = path.to_path_buf();
    let store = glib::thread_guard::ThreadGuard::new(store.clone());

    crate::thread_pool::spawn(move || {
        let listing = read_listing(&path, show_hidden, Some(&cancellable));

        glib::idle_add_once(move || {
            // A read that has been overtaken says nothing and reports nothing: the
            // panel, and the spinner with it, belong to the newer one.
            if !is_current() {
                return;
            }
            let error = listing.error.clone();
            // A listing that failed is not applied: an empty model would wipe the rows
            // the panel is still rightly showing, and the caller is about to put the
            // panel back where it was. A directory that is genuinely empty *is* applied,
            // which is what clears the previous one.
            if error.is_none() {
                apply_listing(store.get_ref(), listing);
            }
            on_done(error);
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
    apply_listing(store, read_listing(path, show_hidden, gio::Cancellable::NONE));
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
fn read_listing(
    path: &Path,
    show_hidden: bool,
    cancellable: Option<&gio::Cancellable>,
) -> DirectoryListing {
    // A share is read through gvfs, everything else through the filesystem. See
    // `read_remote_entries` for what that is worth — on a server, a great deal.
    //
    // The cancellable reaches the remote reader and nowhere else, which is where the
    // waiting is: a local `read_dir` is one syscall, while a listing over sftp is a
    // round trip that a dead server never answers.
    let (mut entries, error) = if crate::remote::is_remote(path) {
        let (entries, error) = read_remote_entries(path, show_hidden, cancellable);
        // So that the path entry can name the folders on the way by their titles.
        if error.is_none() {
            crate::remote::complete_titles(path, cancellable);
        }
        (entries, error)
    } else {
        read_local_entries(path, show_hidden)
    };

    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    DirectoryListing {
        entries,
        parent: crate::remote::parent_of(path),
        error,
    }
}

/// Reads a directory on this machine.
fn read_local_entries(path: &Path, show_hidden: bool) -> (Vec<EntryData>, Option<String>) {
    let mut entries = Vec::new();

    let read_dir = match std::fs::read_dir(path) {
        Ok(read_dir) => read_dir,
        Err(error) => {
            warn!(path = %path.display(), %error, "Failed to read directory contents");
            return (entries, Some(tr!("Could not open the folder: {}", error)));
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

    (entries, None)
}

/// Everything one enumeration has to bring back, so that no entry needs a query of its
/// own — which is the whole point of doing it this way.
const REMOTE_ATTRIBUTES: &str =
    "standard::name,standard::display-name,standard::type,standard::is-symlink";

/// Reads a directory on a server, asking gvfs rather than walking the FUSE mount.
///
/// The mount makes a share look like an ordinary directory, and everywhere else in this
/// application that is exactly right. Listing is the one place it is not. `readdir` over
/// FUSE hands back names and no types, so `std::fs` has to `lstat` every entry in turn and
/// each of those is a round trip to the server; asking gvfs enumerates the directory in one
/// exchange, because SFTP's own readdir already carries the attributes. Measured on the
/// three directories this was reported for:
///
/// | directory | entries | through FUSE | through gvfs |
/// |---|---|---|---|
/// | `/bin` | 2060 | 7.4 s | 0.12 s |
/// | `/home` | 1153 | 3.8 s | 0.08 s |
/// | `/mnt/storage/home` | 2359 | 10.8 s | 0.71 s |
///
/// **Symbolic links are followed, and that costs nothing**: 81 ms either way on a
/// directory of 1150 links, because the server resolves them in the same batch. So a link
/// that resolves reports its target's type — a link to a folder is a folder, which is what
/// the FUSE path showed too — and one that does not resolve comes back as a
/// `SYMBOLIC_LINK` still. That is what tells a broken link from the rest, and it is the
/// type rather than the `is-symlink` flag because the sftp backend leaves that flag unset
/// when it follows. Nothing is dropped: a broken link is listed like everything else,
/// which is the behaviour a previous fix in `read_entry` was about.
///
/// **What is shown is `standard::display-name`, not the name the path is made of.** On
/// most backends the two are the same string. On Google Drive the name is the object's
/// id — `1AbC-dEfGhIjKlMnOpQrStUvWxYz01234` — and the display name is the title, "Floor
/// plan.png"; the panel listed a column of ids. The path keeps the id: it is what
/// addresses the object, and titles need not be unique within a folder. Whether an entry
/// is hidden is read off the display name as well, since an id never starts with a dot.
fn read_remote_entries(
    path: &Path,
    show_hidden: bool,
    cancellable: Option<&gio::Cancellable>,
) -> (Vec<EntryData>, Option<String>) {
    let mut entries = Vec::new();
    let mut titles = Vec::new();

    // `for_path` maps the FUSE path back to its `sftp://` URI, so the enumeration goes
    // straight to gvfs. Cheap: 4.4 µs, measured.
    let enumerator = match gio::File::for_path(path).enumerate_children(
        REMOTE_ATTRIBUTES,
        gio::FileQueryInfoFlags::NONE,
        cancellable,
    ) {
        Ok(enumerator) => enumerator,
        Err(error) => {
            // A read the panel has walked away from is not a failure to report: the
            // listing is simply no longer wanted, and the thread is what was being
            // freed. Anything else is worth saying out loud.
            if error.matches(gio::IOErrorEnum::Cancelled) {
                debug!(path = %path.display(), "The listing was cancelled");
                return (entries, None);
            }
            warn!(path = %path.display(), %error, "Failed to list the directory on the server");
            return (entries, Some(tr!("Could not open the folder: {}", error)));
        }
    };

    for info in enumerator {
        let info = match info {
            Ok(info) => info,
            Err(error) => {
                warn!(path = %path.display(), %error, "Failed to read an entry from the server");
                continue;
            }
        };

        let name = info.name();
        let display_name = info.display_name().to_string();
        let entry_path = path.join(&name);
        // Hidden ones included: the path entry may come to stand in one.
        if name.to_str() != Some(display_name.as_str()) {
            titles.push((entry_path.clone(), display_name.clone()));
        }
        if !show_hidden && utils::is_hidden_name(&display_name) {
            continue;
        }

        let file_type = info.file_type();
        let is_broken = file_type == gio::FileType::SymbolicLink;

        entries.push(EntryData {
            name: display_name,
            path: entry_path,
            is_dir: file_type == gio::FileType::Directory,
            is_symlink: info.is_symlink() || is_broken,
            is_broken,
        });
    }

    crate::remote::learn_titles(titles);
    (entries, None)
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

        let listing = read_listing(tmp.path(), false, gio::Cancellable::NONE);
        assert_eq!(names(&listing), vec!["zzz", "a.txt"]);
    }

    #[test]
    fn sorting_ignores_case() {
        let tmp = tempfile::TempDir::new().unwrap();
        for name in ["b.txt", "A.txt", "c.txt"] {
            std::fs::write(tmp.path().join(name), b"x").unwrap();
        }

        let listing = read_listing(tmp.path(), false, gio::Cancellable::NONE);
        assert_eq!(names(&listing), vec!["A.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn hidden_files_are_left_out_unless_asked_for() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("visible.txt"), b"x").unwrap();
        std::fs::write(tmp.path().join(".hidden"), b"x").unwrap();

        assert_eq!(names(&read_listing(tmp.path(), false, gio::Cancellable::NONE)), vec!["visible.txt"]);
        assert_eq!(
            names(&read_listing(tmp.path(), true, gio::Cancellable::NONE)),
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

        let listing = read_listing(tmp.path(), false, gio::Cancellable::NONE);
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

        let listing = read_listing(tmp.path(), false, gio::Cancellable::NONE);
        assert_eq!(names(&listing), vec!["real", "zlink", "a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_is_not_a_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"hi").unwrap();
        std::os::unix::fs::symlink("a.txt", tmp.path().join("file.link")).unwrap();

        let listing = read_listing(tmp.path(), false, gio::Cancellable::NONE);
        let link = listing.entries.iter().find(|e| e.name == "file.link").unwrap();
        assert!(link.is_symlink);
        assert!(!link.is_broken);
        assert!(!link.is_dir);
    }

    #[test]
    fn a_plain_file_carries_no_flags() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"hi").unwrap();

        let listing = read_listing(tmp.path(), false, gio::Cancellable::NONE);
        let entry = &listing.entries[0];
        assert_eq!(entry.path, tmp.path().join("a.txt"));
        assert!(!entry.is_dir);
        assert!(!entry.is_symlink);
        assert!(!entry.is_broken);
    }

    /// A directory that cannot be read comes back empty **and says why**. The listing
    /// used to carry only the emptiness, which is indistinguishable from a folder that
    /// really has nothing in it — so the panel showed one and said nothing.
    #[test]
    fn an_unreadable_directory_says_why_rather_than_looking_empty() {
        let listing = read_listing(Path::new("/nonexistent_directory_12345"), false, gio::Cancellable::NONE);
        assert!(listing.entries.is_empty());
        assert!(listing.error.is_some(), "the reason was dropped");
    }

    #[test]
    fn a_readable_directory_carries_no_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();

        let listing = read_listing(tmp.path(), false, gio::Cancellable::NONE);
        assert!(listing.error.is_none());
    }

    /// Permission, not absence: the branch a user actually meets when they walk into a
    /// folder that is not theirs.
    #[cfg(unix)]
    #[test]
    fn a_directory_without_permission_says_why() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let locked = tmp.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("secret.txt"), b"secret").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let listing = read_listing(&locked, false, gio::Cancellable::NONE);
        // Restore before asserting, so a failure still leaves a removable directory.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(listing.entries.is_empty());
        assert!(listing.error.is_some(), "an unreadable folder looked like an empty one");
    }

    #[test]
    fn the_root_has_no_parent_row() {
        assert!(read_listing(Path::new("/"), false, gio::Cancellable::NONE).parent.is_none());
    }
}
