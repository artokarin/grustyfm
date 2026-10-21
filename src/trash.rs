// SPDX-License-Identifier: GPL-3.0-or-later

//! Putting back what F8 moved into the wastebasket: undoing a deletion.
//!
//! Through the freedesktop.org trash specification directly, and not through gvfs's
//! `trash:///`. F8 trashes with `g_file_trash`, which on a local file is GIO's own code
//! running in this process: it picks the trash directory by this process's `HOME` and
//! writes the file and its `.trashinfo` there. `trash:///` is served by `gvfsd-trash`,
//! which D-Bus starts with the environment of the bus daemon, not of the application —
//! under the GUI tests it watches the developer's own trash and never sees the test's. And
//! only a local file goes to the wastebasket at all: a server and a phone delete for good
//! (see [`crate::remote::deletes_permanently`]), so local is all this has to know.
//!
//! The trash directories a file can have gone to are the home one, `$XDG_DATA_HOME/Trash`,
//! for a file on the same filesystem, and otherwise its filesystem's own, `$topdir/.Trash/
//! $uid` or `$topdir/.Trash-$uid`. Each holds `files/<name>`, and `info/<name>.trashinfo`
//! saying where it came from (`Path=`, escaped as in a URI; relative to the top in a
//! filesystem's own trash) and when (`DeletionDate=`, local time). The same path can be in
//! there several times; the one wanted is the latest deleted while the operation ran.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use tr::tr;

use gtk::glib;

/// One thing in the wastebasket.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Its name in the trash directory's `files`.
    pub name: String,
    pub original: PathBuf,
    /// When it went in, in unix seconds.
    pub deleted: i64,
}

/// Why a file could not be put back.
#[derive(Debug)]
pub enum RestoreError {
    /// Not in the wastebasket — emptied, or put back already.
    NotThere,
    /// Something is where it was.
    Occupied,
    Io(std::io::Error),
}

impl RestoreError {
    pub fn message(&self, name: &str) -> String {
        match self {
            Self::NotThere => tr!("\"{}\" is not in the wastebasket any more", name),
            Self::Occupied => tr!("Something called \"{}\" is in its place already", name),
            Self::Io(error) => tr!("\"{}\" could not be put back: {}", name, error),
        }
    }
}

/// Reads a `.trashinfo`: the path it came from — resolved against `topdir` when relative,
/// as a filesystem's own trash writes it — and when it was deleted.
pub fn parse_info(text: &str, topdir: Option<&Path>) -> Option<(PathBuf, i64)> {
    use std::os::unix::ffi::OsStrExt;

    let mut lines = text.lines().map(str::trim);
    if lines.next()? != "[Trash Info]" {
        return None;
    }
    let (mut path, mut deleted) = (None, None);
    for line in lines {
        if let Some(value) = line.strip_prefix("Path=") {
            let bytes = glib::Uri::unescape_bytes(value, None).ok()?;
            path = Some(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)));
        } else if let Some(value) = line.strip_prefix("DeletionDate=") {
            let local = glib::TimeZone::local();
            deleted = glib::DateTime::from_iso8601(value, Some(&local))
                .ok()
                .map(|at| at.to_unix());
        }
    }
    let path = path?;
    let path = match topdir {
        Some(top) if path.is_relative() => top.join(path),
        _ => path,
    };
    Some((path, deleted?))
}

/// The entry `original` became when it was deleted between `began` and `ended`: the latest,
/// if it went in more than once. A second either side, because the trash keeps whole
/// seconds and the journal reads the clock on its own.
pub fn choose<'a>(entries: &'a [Entry], original: &Path, began: i64, ended: i64) -> Option<&'a Entry> {
    entries
        .iter()
        .filter(|entry| entry.original == original)
        .filter(|entry| began - 1 <= entry.deleted && entry.deleted <= ended + 1)
        .max_by_key(|entry| entry.deleted)
}

/// The trash directories `path` could have gone to, each with the top of its filesystem
/// for a trash that keeps its paths relative to it.
fn trash_dirs(path: &Path) -> Vec<(PathBuf, Option<PathBuf>)> {
    let mut dirs = vec![(glib::user_data_dir().join("Trash"), None)];

    // The top of the filesystem: the highest ancestor still on the same device.
    let device = |path: &Path| std::fs::symlink_metadata(path).ok().map(|meta| meta.dev());
    let Some(own) = path.parent().and_then(device) else {
        return dirs;
    };
    let top = path
        .ancestors()
        .skip(1)
        .take_while(|ancestor| device(ancestor) == Some(own))
        .last()
        .map(Path::to_path_buf);
    if let Some(top) = top {
        // SAFETY: getuid cannot fail and touches nothing.
        let uid = unsafe { libc::getuid() };
        dirs.push((top.join(".Trash").join(uid.to_string()), Some(top.clone())));
        dirs.push((top.join(format!(".Trash-{uid}")), Some(top)));
    }
    dirs
}

/// What one trash directory holds, as far as it can be read.
fn entries_in(trash: &Path, topdir: Option<&Path>) -> Vec<Entry> {
    let Ok(infos) = std::fs::read_dir(trash.join("info")) else {
        return Vec::new();
    };
    infos
        .flatten()
        .filter_map(|info| {
            let file_name = info.file_name();
            let name = file_name.to_str()?.strip_suffix(".trashinfo")?.to_owned();
            let text = std::fs::read_to_string(info.path()).ok()?;
            let (original, deleted) = parse_info(&text, topdir)?;
            Some(Entry {
                name,
                original,
                deleted,
            })
        })
        .collect()
}

/// Puts `original` back where it was, from the wastebasket it went into between `began`
/// and `ended`. Blocking: run it off the main thread.
pub fn restore(original: &Path, began: i64, ended: i64) -> Result<(), RestoreError> {
    for (trash, topdir) in trash_dirs(original) {
        let entries = entries_in(&trash, topdir.as_deref());
        let Some(entry) = choose(&entries, original, began, ended) else {
            continue;
        };
        if std::fs::symlink_metadata(original).is_ok() {
            return Err(RestoreError::Occupied);
        }
        // The same filesystem by construction: that is how the trash directory was chosen.
        std::fs::rename(trash.join("files").join(&entry.name), original)
            .map_err(RestoreError::Io)?;
        let info = trash.join("info").join(format!("{}.trashinfo", entry.name));
        if let Err(error) = std::fs::remove_file(&info) {
            tracing::warn!(info = %info.display(), %error, "A restored file's trash info stayed");
        }
        return Ok(());
    }
    Err(RestoreError::NotThere)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> i64 {
        glib::DateTime::from_iso8601(text, Some(&glib::TimeZone::local()))
            .unwrap()
            .to_unix()
    }

    #[test]
    fn an_info_file_says_where_from_and_when() {
        let text = "[Trash Info]\nPath=/home/u/%D0%9F%D1%80%D0%BE%D0%B5%D0%BA%D1%82%20a.txt\n\
                    DeletionDate=2026-10-21T18:44:05\n";
        assert_eq!(
            parse_info(text, None),
            Some((PathBuf::from("/home/u/Проект a.txt"), at("2026-10-21T18:44:05")))
        );
    }

    #[test]
    fn a_filesystems_own_trash_keeps_paths_relative_to_its_top() {
        let text = "[Trash Info]\nPath=photos/x.jpg\nDeletionDate=2026-10-21T18:44:05\n";
        assert_eq!(
            parse_info(text, Some(Path::new("/media/stick"))).map(|(path, _)| path),
            Some(PathBuf::from("/media/stick/photos/x.jpg"))
        );
    }

    #[test]
    fn a_broken_info_file_is_no_entry() {
        assert_eq!(parse_info("Path=/a\nDeletionDate=2026-10-21T18:44:05\n", None), None);
        assert_eq!(parse_info("[Trash Info]\nPath=/a\n", None), None);
        assert_eq!(parse_info("[Trash Info]\nDeletionDate=2026-10-21T18:44:05\n", None), None);
    }

    #[test]
    fn the_entry_is_the_latest_one_deleted_while_the_operation_ran() {
        let entry = |name: &str, original: &str, deleted| Entry {
            name: name.to_owned(),
            original: PathBuf::from(original),
            deleted,
        };
        let entries = [
            entry("a.txt", "/home/u/a.txt", 100),
            entry("a.2.txt", "/home/u/a.txt", 200),
            entry("a.3.txt", "/home/u/a.txt", 201),
            entry("b.txt", "/home/u/b.txt", 200),
            entry("a.4.txt", "/home/u/a.txt", 300),
        ];
        let original = Path::new("/home/u/a.txt");
        assert_eq!(choose(&entries, original, 199, 202).map(|e| e.name.as_str()), Some("a.3.txt"));
        // A second of slack either side.
        assert_eq!(choose(&entries, original, 101, 101).map(|e| e.name.as_str()), Some("a.txt"));
        assert_eq!(choose(&entries, original, 150, 160), None);
    }
}
