// SPDX-License-Identifier: GPL-3.0-or-later

//! How much there is under a folder: what the properties window counts while it is open.
//!
//! One walk through GIO, like the copy plan's ([`crate::copy_plan`]): a directory is one
//! enumeration with the type, the size and the id of every entry in it, so on a server it
//! is one exchange per folder rather than an `lstat` per file over FUSE. Links are not
//! followed — a link to `/` would otherwise count the whole disk — and a file with several
//! hard links is counted once, as `du` and Nautilus count it.
//!
//! The counts are atomics the window reads on a timer, so it shows them growing; the walk
//! stops when its `Cancellable` is cancelled, which closing the window does.

use gio::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const ATTRIBUTES: &str = "standard::name,standard::type,standard::size,id::file,unix::nlink";

/// What the walk has found so far.
#[derive(Debug, Default)]
pub struct Tally {
    pub files: AtomicU64,
    pub folders: AtomicU64,
    pub bytes: AtomicU64,
    /// Folders whose contents could not be listed: what was counted is then a floor.
    pub unreadable: AtomicU64,
    /// Set once the walk has ended, for whatever reason.
    pub done: AtomicBool,
}

impl Tally {
    /// Files and folders together.
    pub fn items(&self) -> u64 {
        self.files.load(Ordering::Relaxed) + self.folders.load(Ordering::Relaxed)
    }
}

/// Counts what is under `roots` into `tally`, then marks it done.
///
/// A folder among the roots counts what is in it; anything else counts itself. With
/// `count_roots`, a folder root is one of the items too — what several selected rows want;
/// a single folder's "contents" do not include the folder.
pub fn count(roots: &[PathBuf], count_roots: bool, tally: &Tally, cancellable: &gio::Cancellable) {
    let _over = crate::thread_pool::Over(&tally.done);
    let mut seen = HashSet::new();
    for root in roots {
        if cancellable.is_cancelled() {
            break;
        }
        match crate::gfile::info(root, false, ATTRIBUTES, cancellable) {
            Ok(info) if info.file_type() == gio::FileType::Directory => {
                if count_roots {
                    tally.folders.fetch_add(1, Ordering::Relaxed);
                }
                walk(root, tally, &mut seen, cancellable);
            }
            Ok(info) => add_item(&info, tally, &mut seen),
            Err(_) => {
                tally.unreadable.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Counts what is under `root`, folder by folder: a loop over a stack of its own, not a
/// call for each — a tree some thousands of folders deep overflowed the thread's stack.
fn walk(root: &Path, tally: &Tally, seen: &mut HashSet<String>, cancellable: &gio::Cancellable) {
    let mut folders = vec![root.to_path_buf()];
    while let Some(dir) = folders.pop() {
        if cancellable.is_cancelled() {
            return;
        }
        let mut listing = match crate::gfile::listing(
            &crate::gfile::file(&dir),
            ATTRIBUTES,
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            cancellable,
        ) {
            Ok(listing) => listing,
            Err(_) => {
                tally.unreadable.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        // Each listing is done with before the next folder is opened, so a deep tree does
        // not hold one open directory per level.
        for info in &mut listing {
            match info {
                // Of a folder that may be listed and not entered: a name, and nothing known of it.
                Ok(info) if !crate::gfile::may_be_known(&info) => {
                    tally.unreadable.fetch_add(1, Ordering::Relaxed);
                }
                Ok(info) => {
                    if info.file_type() == gio::FileType::Directory {
                        tally.folders.fetch_add(1, Ordering::Relaxed);
                        folders.push(dir.join(info.name()));
                    } else {
                        add_item(&info, tally, seen);
                    }
                }
                Err(_) => {
                    // Halfway through a listing: what was read is counted, the rest is not.
                    tally.unreadable.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
        }
        // A name no file can have — an archive's `..` — is something there that could not
        // be read either.
        let passed_over = listing.passed_over().len() as u64;
        tally.unreadable.fetch_add(passed_over, Ordering::Relaxed);
    }
}

/// Counts a file — or a link, a device, a socket: everything that is not a folder — and
/// its size, unless it is a hard link to one already counted.
fn add_item(info: &gio::FileInfo, tally: &Tally, seen: &mut HashSet<String>) {
    // Only files with more than one name are remembered: everything else is counted once
    // anyway, and remembering every file of a large tree would cost its size in memory.
    let linked = info.has_attribute("unix::nlink")
        && info.attribute_uint32("unix::nlink") > 1
        && info.has_attribute("id::file");
    if linked
        && let Some(id) = info.attribute_string("id::file")
        && !seen.insert(id.to_string())
    {
        return;
    }
    tally.files.fetch_add(1, Ordering::Relaxed);
    if info.has_attribute("standard::size") {
        tally.bytes.fetch_add(info.size().max(0) as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_of_any_depth_is_counted() {
        use crate::utils::deep;
        let tmp = tempfile::TempDir::new().unwrap();
        let top = deep::tree(tmp.path());
        let (files, folders) = deep::on_a_small_stack(move || {
            let tally = Tally::default();
            count(&[top], false, &tally, &gio::Cancellable::new());
            (tally.files.into_inner(), tally.folders.into_inner())
        });
        assert_eq!((files, folders), (1, deep::DEPTH as u64 - 1));
    }
    use std::fs;

    fn counted(roots: &[PathBuf], count_roots: bool) -> (u64, u64, u64, u64) {
        let tally = Tally::default();
        count(roots, count_roots, &tally, &gio::Cancellable::new());
        assert!(tally.done.load(Ordering::Acquire));
        (
            tally.files.load(Ordering::Relaxed),
            tally.folders.load(Ordering::Relaxed),
            tally.bytes.load(Ordering::Relaxed),
            tally.unreadable.load(Ordering::Relaxed),
        )
    }

    #[test]
    fn a_folder_counts_what_is_in_it_at_every_depth() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::write(tmp.path().join("a"), b"12345").unwrap();
        fs::create_dir_all(tmp.path().join("sub/deeper")).unwrap();
        fs::write(tmp.path().join("sub/b"), b"123").unwrap();
        fs::write(tmp.path().join("sub/deeper/c"), b"1").unwrap();

        // Two folders inside — sub and deeper — and the root itself is not one of them.
        assert_eq!(counted(&[tmp.path().to_path_buf()], false), (3, 2, 9, 0));
        assert_eq!(counted(&[tmp.path().to_path_buf()], true), (3, 3, 9, 0));
    }

    #[test]
    fn a_link_is_counted_and_not_followed() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("big")).unwrap();
        fs::write(tmp.path().join("big/data"), vec![0u8; 1000]).unwrap();
        let shown = tmp.path().join("shown");
        fs::create_dir(&shown).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("big"), shown.join("to-big")).unwrap();

        let (files, folders, bytes, _) = counted(&[shown], false);
        assert_eq!((files, folders), (1, 0), "the link is one item, and nothing behind it");
        assert!(bytes < 1000, "the link's target was counted: {bytes}");
    }

    #[test]
    fn a_hard_link_is_counted_once() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::write(tmp.path().join("one"), b"0123456789").unwrap();
        fs::hard_link(tmp.path().join("one"), tmp.path().join("two")).unwrap();
        assert_eq!(counted(&[tmp.path().to_path_buf()], false), (1, 0, 10, 0));
    }

    #[test]
    fn files_among_the_roots_count_themselves() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::write(tmp.path().join("a"), b"12").unwrap();
        fs::create_dir(tmp.path().join("d")).unwrap();
        fs::write(tmp.path().join("d/b"), b"345").unwrap();
        let roots = [tmp.path().join("a"), tmp.path().join("d")];
        assert_eq!(counted(&roots, true), (2, 1, 5, 0));
    }

    #[test]
    fn a_folder_that_cannot_be_read_is_reported() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let locked = tmp.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("secret"), b"x").unwrap();
        // One that cannot be listed, and one that can, though nothing in it may be looked at.
        for mode in [0o000, 0o444] {
            fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
            // Root looks at it anyway, and then there is nothing to report.
            let as_root = fs::metadata(locked.join("secret")).is_ok();
            let (_, folders, _, unreadable) = counted(&[tmp.path().to_path_buf()], false);
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(folders, 1);
            assert_eq!(unreadable, u64::from(!as_root), "{mode:o}");
        }
    }

    #[test]
    fn a_cancelled_count_stops_and_says_it_is_done() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::write(tmp.path().join("a"), b"1").unwrap();
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        let tally = Tally::default();
        count(&[tmp.path().to_path_buf()], false, &tally, &cancellable);
        assert!(tally.done.load(Ordering::Acquire));
        assert_eq!(tally.items(), 0);
    }
}
