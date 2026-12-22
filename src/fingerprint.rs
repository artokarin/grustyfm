// SPDX-License-Identifier: GPL-3.0-or-later

//! What a copy was like when it was made, as one number: whether undoing the copy may take
//! it away, or it has been changed since and is somebody's work now.
//!
//! The number is taken over the whole tree — every entry's path under the root, its kind,
//! a file's size and modification time, a link's target — so that a file edited three
//! folders down changes it as surely as one added at the top. What is left out is left out
//! on purpose:
//!
//! - **a folder's own modification time**: the names already tell an entry added, removed
//!   or renamed, and the time changes with no change to what is in the folder — an editor's
//!   swap file, made and removed again;
//! - **permissions and owners**: a `chmod` changes nobody's data;
//! - **access times**, which reading changes.
//!
//! A copy is given its source's dates ([`crate::copy_manager::Dates`]) before its print is
//! taken, or keeps the time it was written at where none can be set. Either way any later
//! write changes a file's time.
//!
//! A folder that cannot be listed — the copy gives a folder its source's permissions, `000`
//! included — is no failure: it goes in as unreadable, the same each time it is looked at.
//! Any other error is, and the caller says it could not tell.

use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use gio::prelude::*;

use crate::gfile;

/// What is asked of every entry. `is-volatile` is Google Drive's title path, which is
/// followed — see [`gfile::query`].
const ATTRIBUTES: &str = "standard::name,standard::type,standard::size,standard::symlink-target,\
                          standard::is-volatile,time::modified,time::modified-usec";

/// What a copy was like: whether it was a folder, and the number for all of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Print {
    pub folder: bool,
    pub value: u64,
}

/// The print of what is at `path` now. `NotFound` when nothing is.
pub fn of(path: &Path, cancellable: Option<&gio::Cancellable>) -> io::Result<Print> {
    let root = info(path, None, cancellable)?;
    let folder = root.file_type() == gio::FileType::Directory;
    let mut sum = glib::Checksum::new(glib::ChecksumType::Sha256).expect("GLib knows SHA-256");
    entry(&mut sum, Path::new(""), &root);

    // The folders still to list, by their path under the root; each folder's entries go
    // into the sum in the order of their names before any of them is listed, so the order
    // is the same every time.
    let mut stack: Vec<PathBuf> = if folder { vec![PathBuf::new()] } else { Vec::new() };
    while let Some(relative) = stack.pop() {
        let dir =
            if relative.as_os_str().is_empty() { path.to_path_buf() } else { path.join(&relative) };
        let mut children = match list(&dir, cancellable) {
            Ok(children) => children,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                unreadable(&mut sum, &relative);
                continue;
            }
            Err(error) => return Err(error),
        };
        children.sort_by_key(|child| child.name());
        let mut folders = Vec::new();
        for child in &children {
            let under = relative.join(child.name());
            entry(&mut sum, &under, child);
            if child.file_type() == gio::FileType::Directory {
                folders.push(under);
            }
        }
        stack.extend(folders.into_iter().rev());
    }

    let digest = sum.digest();
    let first: [u8; 8] = digest[..8].try_into().expect("SHA-256 is 32 bytes long");
    Ok(Print { folder, value: u64::from_le_bytes(first) })
}

/// What `path` is — a volatile link as what it leads to. `listed` is what a listing said
/// of it already, asked again only for a volatile link.
fn info(
    path: &Path,
    listed: Option<gio::FileInfo>,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<gio::FileInfo> {
    let file = gfile::file(path);
    let info = match listed {
        Some(info) => info,
        None => file
            .query_info(ATTRIBUTES, gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, cancellable)
            .map_err(gfile::to_io)?,
    };
    if info.file_type() == gio::FileType::SymbolicLink && info.boolean("standard::is-volatile") {
        return file
            .query_info(ATTRIBUTES, gio::FileQueryInfoFlags::NONE, cancellable)
            .map_err(gfile::to_io);
    }
    Ok(info)
}

/// What is in `dir`, links not followed, volatile ones excepted.
///
/// A name no file can have — an archive's `..` — is passed over ([`gfile::listing`]): the
/// copy never had it, and nothing walks into it.
fn list(dir: &Path, cancellable: Option<&gio::Cancellable>) -> io::Result<Vec<gio::FileInfo>> {
    let listing = gfile::listing(
        &gfile::file(dir),
        ATTRIBUTES,
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        cancellable,
    )
    .map_err(gfile::to_io)?;
    let mut children = Vec::new();
    for child in listing {
        let child = child.map_err(gfile::to_io)?;
        let path = dir.join(child.name());
        children.push(info(&path, Some(child), cancellable)?);
    }
    Ok(children)
}

/// Adds one entry: its path under the root, its kind, and for a file its size and time,
/// for a link its target. Each part is preceded by its length, so that no two different
/// trees can run together into the same bytes.
fn entry(sum: &mut glib::Checksum, relative: &Path, info: &gio::FileInfo) {
    part(sum, relative.as_os_str().as_bytes());
    match info.file_type() {
        gio::FileType::Directory => part(sum, b"d"),
        gio::FileType::SymbolicLink => {
            part(sum, b"l");
            let target = info.symlink_target().unwrap_or_default();
            part(sum, target.as_os_str().as_bytes());
        }
        kind => {
            part(sum, if kind == gio::FileType::Regular { b"f" } else { b"o" });
            // A Google document has no size, and asking for one logs a CRITICAL.
            let size = if info.has_attribute("standard::size") { info.size() } else { -1 };
            part(sum, &size.to_le_bytes());
            let seconds = info.attribute_uint64("time::modified");
            let micros = info.attribute_uint32("time::modified-usec");
            part(sum, &seconds.to_le_bytes());
            part(sum, &micros.to_le_bytes());
        }
    }
}

/// Adds a folder that could not be listed.
fn unreadable(sum: &mut glib::Checksum, relative: &Path) {
    part(sum, relative.as_os_str().as_bytes());
    part(sum, b"unreadable");
}

fn part(sum: &mut glib::Checksum, bytes: &[u8]) {
    sum.update(&(bytes.len() as u64).to_le_bytes());
    sum.update(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    fn print(path: &Path) -> Print {
        of(path, None).unwrap()
    }

    /// A tree of a folder in a folder, a file in each, and a link.
    fn tree() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("Project");
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::write(root.join("README"), "read me").unwrap();
        std::fs::write(root.join("src/deep/main.rs"), "fn main() {}").unwrap();
        std::os::unix::fs::symlink("README", root.join("link")).unwrap();
        (tmp, root)
    }

    #[test]
    fn the_same_tree_gives_the_same_number() {
        let (_tmp, root) = tree();
        let first = print(&root);
        assert!(first.folder);
        assert_eq!(print(&root), first);

        let file = print(&root.join("README"));
        assert!(!file.folder);
        assert_ne!(file.value, first.value);
    }

    /// A file edited three folders down changes the number of the whole tree — by its
    /// time alone, the size the same.
    #[test]
    fn an_edit_deep_inside_changes_it() {
        let (_tmp, root) = tree();
        let before = print(&root);
        let deep = root.join("src/deep/main.rs");
        let file = std::fs::OpenOptions::new().write(true).open(&deep).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
        drop(file);
        assert_eq!(std::fs::read_to_string(&deep).unwrap(), "fn main() {}");
        assert_ne!(print(&root), before);
    }

    #[test]
    fn a_file_added_or_renamed_changes_it() {
        let (_tmp, root) = tree();
        let before = print(&root);
        std::fs::write(root.join("src/notes.txt"), "").unwrap();
        let added = print(&root);
        assert_ne!(added, before);

        std::fs::rename(root.join("src/notes.txt"), root.join("src/todo.txt")).unwrap();
        assert_ne!(print(&root), added);
    }

    #[test]
    fn a_link_pointed_elsewhere_changes_it() {
        let (_tmp, root) = tree();
        let before = print(&root);
        std::fs::remove_file(root.join("link")).unwrap();
        std::os::unix::fs::symlink("src", root.join("link")).unwrap();
        assert_ne!(print(&root), before);
    }

    /// An editor's swap file, made and removed, changes the folder's own time and nothing
    /// in it; and permissions are nobody's data.
    #[test]
    fn a_folders_own_time_and_permissions_do_not_count() {
        let (_tmp, root) = tree();
        let before = print(&root);
        let swap = root.join("src/.main.rs.swp");
        std::fs::write(&swap, "").unwrap();
        std::fs::remove_file(&swap).unwrap();
        std::fs::set_permissions(root.join("README"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
        assert_eq!(print(&root), before);
    }

    /// A folder with no read permission — a copy keeps its source's — is no failure, and
    /// gives the same number each time.
    #[test]
    fn a_folder_that_cannot_be_read_is_no_failure() {
        let (_tmp, root) = tree();
        let closed = root.join("src/deep");
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads anything, and the folder is no test of this there.
        let readable = std::fs::read_dir(&closed).is_ok();
        let first = of(&root, None);
        let second = of(&root, None);
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
        if readable {
            return;
        }
        assert_eq!(first.unwrap(), second.unwrap());
    }

    #[test]
    fn nothing_there_is_not_found() {
        let tmp = tempfile::TempDir::new().unwrap();
        let error = of(&tmp.path().join("gone"), None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
