// SPDX-License-Identifier: GPL-3.0-or-later

//! The wastebasket: what is in it, putting things back, and deleting them for good — for
//! a panel standing in it, and for undoing a deletion.
//!
//! **Through gvfs's `trash:///`, as Nautilus's.** gvfsd-trash says what the wastebasket
//! holds — the home trash and every disk's own that passes the specification's checks,
//! which are its to make — and it is what puts back (`g_file_move` out of `trash:///`) and
//! deletes for good (`g_file_delete`), each with its `.trashinfo`. The wastebasket used to be
//! read through the specification here, with checks of its own made by path; between a
//! check and the deletion that followed it there was a window, and the way to close it was
//! not to keep a trash of our own. F8 itself is `g_file_trash`, GLib's: it works without
//! gvfs, and only showing the wastebasket needs it. And only a local file goes to the
//! wastebasket at all: a server and a phone delete for good (see
//! [`crate::remote::deletes_permanently`]).
//!
//! **What stays here is where a path is.** An item of `trash:///` gives its file
//! (`standard::target-uri`): `$XDG_DATA_HOME/Trash/files/<name>`, or a disk's
//! `.Trash-$uid/files/<name>` or `.Trash/$uid/files/<name>`. A panel's rows hold those
//! paths, so a folder in the wastebasket is walked into and looked at as a folder is,
//! read-only; and where a path is in the wastebasket is told by its shape ([`locate`]), as
//! an archive's is by the mount's name. Where an item came from and when is read from its
//! `.trashinfo` ([`parse_info`]) — gvfs's `trash::orig-path` is a byte string, and a path
//! need not be UTF-8. A panel shows the wastebasket standing at the home trash's `files`
//! ([`root`]), so that going there, back and forth and refreshing are a folder's.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use tr::tr;

use gtk::glib;

use crate::remote::Crumb;

/// How the wastebasket's top is written: what the path entry shows, and takes back.
pub const ADDRESS: &str = "trash:///";

/// The icon the wastebasket goes by, in the volumes dropdown and at the head of its crumbs.
pub const ICON: &str = "user-trash-symbolic";

/// The home trash, `$XDG_DATA_HOME/Trash`: where F8 puts what is on the home's filesystem.
pub fn home_trash() -> PathBuf {
    glib::user_data_dir().join("Trash")
}

/// Where a panel stands to show the wastebasket: the home trash's `files`.
pub fn root() -> PathBuf {
    home_trash().join("files")
}

fn uid() -> u32 {
    // SAFETY: getuid cannot fail and touches nothing.
    unsafe { libc::getuid() }
}

/// A trash directory: `files` and `info` under it, and the top of the filesystem a
/// filesystem's own trash keeps its paths relative to — none for the home one.
#[derive(Debug, Clone, PartialEq)]
pub struct Trash {
    pub dir: PathBuf,
    pub topdir: Option<PathBuf>,
}

impl Trash {
    pub fn files(&self) -> PathBuf {
        self.dir.join("files")
    }

    /// The `.trashinfo` of the item called `name` in `files`.
    fn info_of(&self, name: &OsStr) -> PathBuf {
        let mut file = name.to_os_string();
        file.push(".trashinfo");
        self.dir.join("info").join(file)
    }

    /// Where the item called `name` came from, and when it went in.
    pub fn origin_of(&self, name: &OsStr) -> Option<(PathBuf, i64)> {
        let text = std::fs::read_to_string(self.info_of(name)).ok()?;
        parse_info(&text, self.topdir.as_deref())
    }
}

/// Where a path is in the wastebasket.
#[derive(Debug, PartialEq)]
pub struct Located {
    pub trash: Trash,
    /// The name in `files` of the item the path is, or is inside; none for `files` itself.
    pub top: Option<OsString>,
    /// The way down from that item.
    pub below: PathBuf,
}

impl Located {
    /// Whether the path is an item of the wastebasket itself, not something inside one.
    pub fn is_item(&self) -> bool {
        self.top.is_some() && self.below.as_os_str().is_empty()
    }

    /// The name the item had, or its name in `files` where its `.trashinfo` says nothing.
    fn name_of(&self, top: &OsStr) -> String {
        self.trash
            .origin_of(top)
            .and_then(|(original, _)| {
                original.file_name().map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| top.to_string_lossy().into_owned())
    }
}

/// Where `path` is in the wastebasket, if it is in it at all. Told by the path alone: it
/// is asked of every path a panel shows.
pub fn locate(path: &Path) -> Option<Located> {
    locate_under(path, &home_trash(), uid())
}

fn locate_under(path: &Path, home: &Path, uid: u32) -> Option<Located> {
    let (trash, rest) = match path.strip_prefix(home.join("files")) {
        Ok(rest) => (Trash { dir: home.to_path_buf(), topdir: None }, rest),
        Err(_) => own_trash_of(path, uid)?,
    };
    let mut parts = rest.components();
    let top = parts.next().map(|part| part.as_os_str().to_os_string());
    Some(Located { trash, top, below: parts.as_path().to_path_buf() })
}

/// The filesystem's own trash `path` is in, and the way down from its `files`.
fn own_trash_of(path: &Path, uid: u32) -> Option<(Trash, &Path)> {
    let users = format!(".Trash-{uid}");
    let uid = uid.to_string();
    let mut top = PathBuf::new();
    let mut components = path.components();
    while let Some(component) = components.next() {
        let name = component.as_os_str();
        let rest = components.as_path();
        if name == users.as_str() {
            if let Ok(below) = rest.strip_prefix("files") {
                let trash = Trash { dir: top.join(name), topdir: Some(top) };
                return Some((trash, below));
            }
        } else if name == ".Trash"
            && let Ok(below) = rest.strip_prefix(Path::new(&uid).join("files"))
        {
            let trash = Trash { dir: top.join(name).join(&uid), topdir: Some(top) };
            return Some((trash, below));
        }
        top.push(component);
    }
    None
}

/// Whether `path` is in the wastebasket: its top, an item, or inside one.
pub fn is_inside(path: &Path) -> bool {
    locate(path).is_some()
}

/// Whether `path` is the wastebasket's top: a trash's `files`, where every trash's items
/// are listed.
pub fn is_top(path: &Path) -> bool {
    locate(path).is_some_and(|located| located.top.is_none())
}

/// Whether `path` is an item of the wastebasket — what can be put back, or deleted for
/// good — rather than something inside one.
pub fn is_item(path: &Path) -> bool {
    locate(path).is_some_and(|located| located.is_item())
}

/// How a path in the wastebasket is shown: [`ADDRESS`] and the way down from it, the item
/// by the name it had. `None` outside.
pub fn display(path: &Path) -> Option<String> {
    let located = locate(path)?;
    let mut shown = String::from(ADDRESS);
    if let Some(top) = &located.top {
        shown.push_str(&located.name_of(top));
        for part in located.below.components() {
            shown.push('/');
            shown.push_str(&part.as_os_str().to_string_lossy());
        }
    }
    Some(shown)
}

/// Where ".." leads from `path` in the wastebasket: from an item to the top, where every
/// trash's items are — not to its own trash's `files` — and from the top nowhere, as from
/// the top of a share. `None` outside the wastebasket.
pub fn parent_of(path: &Path) -> Option<Option<PathBuf>> {
    let located = locate(path)?;
    Some(match located.top {
        None => None,
        Some(_) if located.below.as_os_str().is_empty() => Some(root()),
        Some(_) => path.parent().map(Path::to_path_buf),
    })
}

/// The places along `path` in the wastebasket: the wastebasket, the item by the name it
/// had, and the way down. `None` outside.
pub fn crumbs(path: &Path) -> Option<Vec<Crumb>> {
    let located = locate(path)?;
    let mut crumbs = vec![Crumb { label: tr!("Wastebasket"), path: root(), icon: Some(ICON) }];
    if let Some(top) = &located.top {
        let mut current = located.trash.files().join(top);
        crumbs.push(Crumb { label: located.name_of(top), path: current.clone(), icon: None });
        for part in located.below.components() {
            current.push(part);
            crumbs.push(Crumb {
                label: part.as_os_str().to_string_lossy().into_owned(),
                path: current.clone(),
                icon: None,
            });
        }
    }
    Some(crumbs)
}

/// What the wastebasket does not allow: what is in it is kept as it went in, to be put
/// back or deleted for good. Each with a sentence that says what to do instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// F2, F4, a link, the permissions.
    Change,
    /// F5 and F6 out of it, and a drag.
    Out,
    /// F5 and F6 into it, and a drop.
    Into,
    CreateFolder,
    /// F8 on something inside an item rather than on the item.
    DeleteInside,
    Search,
}

impl Block {
    pub fn message(self) -> String {
        match self {
            Block::Change => tr!("Files in the wastebasket cannot be changed; restore them first"),
            Block::Out => {
                tr!("Files cannot be copied or moved out of the wastebasket; restore them first")
            }
            Block::Into => {
                tr!("Files cannot be copied or moved into the wastebasket; delete them with F8")
            }
            Block::CreateFolder => tr!("A folder cannot be created in the wastebasket"),
            Block::DeleteInside => tr!(
                "Nothing inside a folder in the wastebasket can be deleted; delete or restore the whole folder"
            ),
            Block::Search => tr!("The wastebasket cannot be searched"),
        }
    }
}

/// Why a copy or a move of `sources` into `target_dir` is refused for the wastebasket's
/// sake, if it is.
pub fn transfer_block(sources: &[PathBuf], target_dir: &Path) -> Option<Block> {
    if is_inside(target_dir) {
        Some(Block::Into)
    } else if sources.iter().any(|source| is_inside(source)) {
        Some(Block::Out)
    } else {
        None
    }
}

/// One thing in the wastebasket, as gvfsd-trash lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Its file in the trash directory it is in — `standard::target-uri` — which is what a
    /// panel's row holds, and what [`locate`] places.
    pub path: PathBuf,
    /// `trash:///…`: what it is put back and deleted for good by, through gvfs.
    pub uri: String,
    /// Where it came from and when it went in, in unix seconds — from its `.trashinfo`,
    /// read here rather than taken as gvfs's `trash::orig-path`: that is a byte string, and
    /// a path need not be UTF-8. `None` where the info says nothing usable.
    pub origin: Option<(PathBuf, i64)>,
}

/// What the wastebasket holds: every trash gvfsd-trash takes for one — the home one and
/// each disk's own that passes the specification's checks, which are gvfs's to make, as
/// for Nautilus. Blocking: a round trip to gvfsd-trash; run it off the main thread.
///
/// Without gvfs there is no `trash:///` to list, and this says so: F8 still trashes, that
/// is GLib's, but the wastebasket cannot be shown.
pub fn list(cancellable: Option<&gio::Cancellable>) -> std::io::Result<Vec<Item>> {
    use gio::prelude::*;
    let top = gio::File::for_uri(ADDRESS);
    let children = top
        .enumerate_children(
            "standard::name,standard::target-uri",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            cancellable,
        )
        .map_err(crate::gfile::to_io)?;
    let mut items = Vec::new();
    while let Some(info) = children.next_file(cancellable).map_err(crate::gfile::to_io)? {
        let Some(path) = info
            .attribute_string("standard::target-uri")
            .and_then(|uri| gio::File::for_uri(&uri).path())
        else {
            continue;
        };
        let origin = locate(&path)
            .filter(Located::is_item)
            .and_then(|located| located.trash.origin_of(located.top.as_deref()?));
        let uri = children.child(&info).uri().to_string();
        items.push(Item { path, uri, origin });
    }
    Ok(items)
}

/// Puts the item at `item` back where it came from, making the folders on the way that
/// have gone since, as Nautilus does. Where it went, or why it could not. Blocking.
pub fn restore_item(item: &Path) -> Result<PathBuf, RestoreError> {
    let items = list(None).map_err(RestoreError::Io)?;
    let found = items.iter().find(|each| each.path == item).ok_or(RestoreError::NotThere)?;
    let (original, _) = found.origin.clone().ok_or(RestoreError::NotThere)?;
    put_back(found, &original)?;
    Ok(original)
}

/// Puts `original` back where it was, from the wastebasket it went into between `began`
/// and `ended` — undoing F8. Blocking.
///
/// gvfsd-trash learns of what went in through inotify, a moment after: a toast's "Undo"
/// pressed at once found nothing. So it is asked again, for a couple of seconds, before
/// the item is taken to be gone.
pub fn restore(original: &Path, began: i64, ended: i64) -> Result<(), RestoreError> {
    let mut tries = 0;
    loop {
        let items = list(None).map_err(RestoreError::Io)?;
        if let Some(found) = choose(&items, original, began, ended) {
            return put_back(found, original);
        }
        tries += 1;
        if tries == 20 {
            return Err(RestoreError::NotThere);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Moves `item` out of the wastebasket to `original`, through gvfs: `g_file_move` from its
/// `trash:///` file, which takes its `.trashinfo` along. Never over what is there — no
/// `OVERWRITE`, and the backend answers `Exists`; that look and the move are gvfs's, two
/// steps as in Nautilus, where a rename of our own was one (`renameat2`) before the
/// wastebasket went to gvfs.
fn put_back(item: &Item, original: &Path) -> Result<(), RestoreError> {
    use gio::prelude::*;
    if let Some(parent) = original.parent() {
        crate::gfile::make_dir_all(parent, None).map_err(RestoreError::Io)?;
    }
    let moved = gio::File::for_uri(&item.uri).move_(
        &gio::File::for_path(original),
        gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
        gio::Cancellable::NONE,
        None,
    );
    settle();
    moved.map_err(|error| {
        if error.matches(gio::IOErrorEnum::Exists) {
            RestoreError::Occupied
        } else if error.matches(gio::IOErrorEnum::NotFound) && !crate::gfile::exists(&item.path) {
            RestoreError::NotThere
        } else {
            RestoreError::Io(crate::gfile::to_io(error))
        }
    })
}

/// Has gvfsd-trash look at the wastebasket afresh — after something went out of it through
/// gvfs, put back or deleted for good. Until something lists it again, gvfsd-trash takes
/// no notice of a new item of the same name: a file put back and deleted again was not in
/// the wastebasket at all (measured, gvfs 1.58 — `gio list` in between, and it was). Errors
/// are of no matter here. Blocking.
pub fn settle() {
    use gio::prelude::*;
    let _ = gio::File::for_uri(ADDRESS).enumerate_children(
        "standard::name",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        gio::Cancellable::NONE,
    );
}

/// Deletes `item` for good, with everything in it and its `.trashinfo`, through gvfs —
/// [`settle`] after the last of several. Blocking.
pub fn delete(item: &Item, cancellable: Option<&gio::Cancellable>) -> std::io::Result<()> {
    use gio::prelude::*;
    gio::File::for_uri(&item.uri).delete(cancellable).map_err(crate::gfile::to_io)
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
///
/// A path with a `..` in it is no place of origin: the specification forbids one, GLib and
/// Nautilus never write one, and it is how a trash made elsewhere would lead a restore out
/// of its filesystem's top. Such an item is listed with no original place, and is not put
/// back.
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
            deleted = glib::DateTime::from_iso8601(value, Some(&local)).ok().map(|at| at.to_unix());
        }
    }
    let path = path?;
    if path.components().any(|part| part == std::path::Component::ParentDir) {
        return None;
    }
    let path = match topdir {
        Some(top) if path.is_relative() => top.join(path),
        _ => path,
    };
    Some((path, deleted?))
}

/// The item `original` became when it was deleted between `began` and `ended`: the latest,
/// if it went in more than once. A second either side, because the trash keeps whole
/// seconds and the journal reads the clock on its own.
pub fn choose<'a>(items: &'a [Item], original: &Path, began: i64, ended: i64) -> Option<&'a Item> {
    items
        .iter()
        .filter_map(|item| item.origin.as_ref().map(|(from, deleted)| (item, from, *deleted)))
        .filter(|(_, from, _)| *from == original)
        .filter(|(_, _, deleted)| began - 1 <= *deleted && *deleted <= ended + 1)
        .max_by_key(|(_, _, deleted)| *deleted)
        .map(|(item, _, _)| item)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> i64 {
        glib::DateTime::from_iso8601(text, Some(&glib::TimeZone::local())).unwrap().to_unix()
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
        let entry = |name: &str, original: &str, deleted| Item {
            path: PathBuf::from(format!("/t/files/{name}")),
            uri: format!("trash:///{name}"),
            origin: Some((PathBuf::from(original), deleted)),
        };
        let entries = [
            entry("a.txt", "/home/u/a.txt", 100),
            entry("a.2.txt", "/home/u/a.txt", 200),
            entry("a.3.txt", "/home/u/a.txt", 201),
            entry("b.txt", "/home/u/b.txt", 200),
            entry("a.4.txt", "/home/u/a.txt", 300),
        ];
        let original = Path::new("/home/u/a.txt");
        let name =
            |item: Option<&Item>| item.map(|item| item.uri.trim_start_matches(ADDRESS).to_owned());
        assert_eq!(name(choose(&entries, original, 199, 202)).as_deref(), Some("a.3.txt"));
        // A second of slack either side.
        assert_eq!(name(choose(&entries, original, 101, 101)).as_deref(), Some("a.txt"));
        assert_eq!(choose(&entries, original, 150, 160), None);
    }

    /// A filesystem's top under a temporary folder, with its own trash holding `items`:
    /// `(name in files, where it was below the top, is a folder)`.
    fn top_with(items: &[(&str, &str, bool)]) -> (tempfile::TempDir, Trash) {
        let tmp = tempfile::TempDir::new().unwrap();
        let top = tmp.path().to_path_buf();
        let trash = Trash { dir: top.join(format!(".Trash-{}", uid())), topdir: Some(top) };
        std::fs::create_dir_all(trash.files()).unwrap();
        std::fs::create_dir_all(trash.dir.join("info")).unwrap();
        for (name, was, folder) in items {
            let item = trash.files().join(name);
            if *folder {
                std::fs::create_dir_all(item.join("inner")).unwrap();
            } else {
                std::fs::write(&item, "data").unwrap();
            }
            let info = format!("[Trash Info]\nPath={was}\nDeletionDate=2026-10-21T18:44:05\n");
            std::fs::write(trash.info_of(OsStr::new(name)), info).unwrap();
        }
        (tmp, trash)
    }

    #[test]
    fn a_path_is_placed_in_the_wastebasket_by_its_shape() {
        let home = Path::new("/home/u/.local/share/Trash");
        let at = |path: &str| locate_under(Path::new(path), home, 1000);
        let top = at("/home/u/.local/share/Trash/files").unwrap();
        assert_eq!((top.top, top.trash.topdir), (None, None));
        let inner = at("/home/u/.local/share/Trash/files/docs.2/a/b").unwrap();
        assert_eq!(inner.top.as_deref(), Some(OsStr::new("docs.2")));
        assert_eq!(inner.below, Path::new("a/b"));
        let own = at("/media/u/STICK/.Trash-1000/files/x.jpg").unwrap();
        assert_eq!(own.trash.dir, Path::new("/media/u/STICK/.Trash-1000"));
        assert_eq!(own.trash.topdir.as_deref(), Some(Path::new("/media/u/STICK")));
        assert!(own.is_item());
        let admins = at("/mnt/disk/.Trash/1000/files/x").unwrap();
        assert_eq!(admins.trash.dir, Path::new("/mnt/disk/.Trash/1000"));
        // Not the trash itself, nor another user's, nor anything else.
        for path in [
            "/home/u/.local/share/Trash",
            "/home/u/.local/share/Trash/info/x.trashinfo",
            "/media/u/STICK/.Trash-1001/files/x",
            "/media/u/STICK/.Trash/1001/files/x",
            "/home/u/files",
        ] {
            assert_eq!(at(path), None, "{path}");
        }
    }

    #[test]
    fn an_item_is_shown_by_the_name_it_had() {
        let (_tmp, trash) =
            top_with(&[("report.2.odt", "docs/report.odt", false), ("docs", "docs", true)]);
        let item = trash.files().join("report.2.odt");
        assert_eq!(display(&item).as_deref(), Some("trash:///report.odt"));
        assert_eq!(display(&trash.files()).as_deref(), Some("trash:///"));
        assert_eq!(
            display(&trash.files().join("docs/inner")).as_deref(),
            Some("trash:///docs/inner")
        );
        let labels: Vec<String> = crumbs(&trash.files().join("docs/inner"))
            .unwrap()
            .into_iter()
            .map(|crumb| crumb.label)
            .collect();
        assert_eq!(labels[1..], ["docs", "inner"]);
    }

    #[test]
    fn up_from_an_item_is_the_top_where_every_trash_is_and_up_from_the_top_nothing() {
        let (_tmp, trash) = top_with(&[("docs", "docs", true)]);
        assert_eq!(parent_of(&trash.files().join("docs")), Some(Some(root())));
        assert_eq!(
            parent_of(&trash.files().join("docs/inner")),
            Some(Some(trash.files().join("docs")))
        );
        assert_eq!(parent_of(&trash.files()), Some(None));
        assert_eq!(parent_of(Path::new("/etc")), None);
    }

    #[test]
    fn a_path_that_climbs_out_is_no_place_of_origin() {
        for path in ["../../home/u/.bashrc", "photos/../../x", "/home/u/../../etc/x"] {
            let text = format!("[Trash Info]\nPath={path}\nDeletionDate=2026-10-21T18:44:05\n");
            assert_eq!(parse_info(&text, Some(Path::new("/media/stick"))), None, "{path}");
        }
    }

    #[test]
    fn the_wastebasket_turns_away_copies_and_moves_both_ways() {
        let (_tmp, trash) = top_with(&[("a.txt", "a.txt", false)]);
        let item = trash.files().join("a.txt");
        assert_eq!(transfer_block(&[PathBuf::from("/etc/x")], &trash.files()), Some(Block::Into));
        assert_eq!(transfer_block(&[item], Path::new("/tmp")), Some(Block::Out));
        assert_eq!(transfer_block(&[PathBuf::from("/etc/x")], Path::new("/tmp")), None);
    }
}
