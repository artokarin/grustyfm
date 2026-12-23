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
//! an archive's is by the mount's name — a disk's own trash only at a filesystem's top. Where an item came from and when is read from its
//! `.trashinfo` ([`parse_info`]) — gvfs's `trash::orig-path` is a byte string, and a path
//! need not be UTF-8. A panel shows the wastebasket standing at the home trash's `files`
//! ([`root`]), so that going there, back and forth and refreshing are a folder's.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use tr::tr;

use gtk::glib;

use crate::progress_dialog::{MultiFileProgressReporter, Steps};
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

/// Where `path` is in the wastebasket, if it is in it at all. Told by the path, and for a
/// disk's own trash by the mount table: it is asked of every path a panel shows, and nothing
/// here asks the disk.
pub fn locate(path: &Path) -> Option<Located> {
    locate_under(path, &home_trash(), uid(), &is_mount_point)
}

/// Whether a trash at `path`'s top is a trash — `path` the mount point of a filesystem whose
/// trash gvfsd-trash keeps ([`keeps_a_trash`]). Asked of GLib's mount table, the one
/// gvfsd-trash reads, and kept for a couple of seconds: a wastebasket of thousands of items
/// on a stick asks it for each. Not kept until GLib says the table changed: its
/// `g_unix_mount_entries_changed_since` answered yes at once after the table was read
/// (measured, GLib 2.88 — no mount monitor running to give it a time).
fn is_mount_point(path: &Path) -> bool {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    #[cfg(test)]
    if TEST_MOUNTS.with_borrow(|points| points.iter().any(|point| point == path)) {
        return true;
    }
    static POINTS: Mutex<Option<(Instant, Vec<PathBuf>)>> = Mutex::new(None);
    let mut points = POINTS.lock().unwrap_or_else(|poison| poison.into_inner());
    if points.as_ref().is_none_or(|(read, _)| read.elapsed() >= Duration::from_secs(2)) {
        *points = Some((Instant::now(), trash_mounts()));
    }
    points.as_ref().is_some_and(|(_, points)| points.iter().any(|point| point == path))
}

/// The mount points whose filesystems gvfsd-trash keeps a trash of: GLib's mount table, as
/// gvfsd-trash reads it, each mount judged by [`keeps_a_trash`] with its options, GLib's
/// "system internal" and the options of its line in fstab.
///
/// Through GLib's own calls — `g_unix_mounts_get` and the rest, which GLib 2.84 renamed
/// (`g_unix_mount_entries_get`) and 24.04's 2.80 has not — rather than a reading of the
/// table of our own: whether a mount is system internal goes by its path, its type, its
/// device and its root, and its options take in what libmount keeps in `/run/mount/utab`.
fn trash_mounts() -> Vec<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let (points, _) = gio_unix::MountPoint::mount_points();
    let fstab: Vec<(PathBuf, Option<String>)> = points
        .iter()
        .map(|point| (point.mount_path(), point.options().map(String::from)))
        .collect();
    let text = |pointer: *const std::ffi::c_char| {
        // SAFETY: a string an entry holds, NUL-terminated, valid while the entry is; read
        // and copied before it is freed.
        (!pointer.is_null()).then(|| unsafe { CStr::from_ptr(pointer) }.to_bytes().to_vec())
    };
    let mut kept = Vec::new();
    // SAFETY: `g_unix_mounts_get` hands over a list it allocated and the entries in it; each
    // entry is read through GLib's getters, then freed with `g_unix_mount_free`, and the list
    // with `g_list_free` once its nodes have all been read.
    unsafe {
        let list = gio_unix::ffi::g_unix_mounts_get(std::ptr::null_mut());
        let mut node = list;
        while !node.is_null() {
            let entry = (*node).data as *mut gio_unix::ffi::GUnixMountEntry;
            let path = text(gio_unix::ffi::g_unix_mount_get_mount_path(entry))
                .map(|bytes| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)));
            let options = text(gio_unix::ffi::g_unix_mount_get_options(entry))
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
            let internal = gio_unix::ffi::g_unix_mount_is_system_internal(entry) != 0;
            gio_unix::ffi::g_unix_mount_free(entry);
            if let Some(path) = path {
                let listed = fstab.iter().find(|(point, _)| *point == path);
                let in_fstab = listed.and_then(|(_, options)| options.as_deref());
                if keeps_a_trash(options.as_deref(), internal, in_fstab) {
                    kept.push(path);
                }
            }
            node = (*node).next;
        }
        glib::ffi::g_list_free(list);
    }
    kept
}

/// Whether gvfsd-trash keeps the trash of a mounted filesystem: the other side of its
/// `ignore_trash_mount` (gvfs, `daemon/trashlib/trashwatcher.c`). `x-gvfs-trash` among the
/// mount's `options` takes it, `x-gvfs-notrash` leaves it out; with no options, or a mount
/// GLib calls system internal (`internal`: `/`, `/boot`, `/tmp`, `/run/user/…` here), its
/// line in fstab (`fstab`) is asked the same; and what neither settles is kept unless it is
/// system internal.
///
/// A trash at the top of any mount point was taken for one, and one gvfsd-trash does not
/// keep — `/.Trash-1000`, a disk marked `x-gvfs-notrash` — showed the real wastebasket in
/// its place, as a trash anywhere did before ([`own_trash_of`]).
fn keeps_a_trash(options: Option<&str>, internal: bool, fstab: Option<&str>) -> bool {
    let says = |options: &str| {
        if options.contains("x-gvfs-trash") {
            Some(true)
        } else if options.contains("x-gvfs-notrash") {
            Some(false)
        } else {
            None
        }
    };
    if let Some(answer) = options.and_then(says) {
        return answer;
    }
    if (options.is_none() || internal)
        && let Some(answer) = fstab.and_then(says)
    {
        return answer;
    }
    !internal
}

#[cfg(test)]
thread_local! {
    /// Folders a test takes for a filesystem's top: a temporary folder stands for a stick's.
    static TEST_MOUNTS: std::cell::RefCell<Vec<PathBuf>> = const {
        std::cell::RefCell::new(Vec::new())
    };
}

fn locate_under(
    path: &Path,
    home: &Path,
    uid: u32,
    is_mount_point: &dyn Fn(&Path) -> bool,
) -> Option<Located> {
    let (trash, rest) = match path.strip_prefix(home.join("files")) {
        Ok(rest) => (Trash { dir: home.to_path_buf(), topdir: None }, rest),
        Err(_) => own_trash_of(path, uid, is_mount_point)?,
    };
    let mut parts = rest.components();
    let top = parts.next().map(|part| part.as_os_str().to_os_string());
    Some(Located { trash, top, below: parts.as_path().to_path_buf() })
}

/// The filesystem's own trash `path` is in, and the way down from its `files`.
///
/// Only at the top of a mounted filesystem, as the specification has it, and one whose trash
/// gvfsd-trash keeps (`is_mount_point`, [`keeps_a_trash`]): a `.Trash-1000/files` anywhere
/// else is a folder like any other. Told by its shape
/// alone, the copy of a stick that `rsync -a` had made with its trash in it showed the real
/// wastebasket in its place, "Empty the Wastebasket…" and all, and its own files could be
/// neither changed nor put back. On a server or in an archive there is no such top: gvfs
/// mounts them all under one FUSE mount point, and no trash of theirs is gvfsd-trash's.
fn own_trash_of<'a>(
    path: &'a Path,
    uid: u32,
    is_mount_point: &dyn Fn(&Path) -> bool,
) -> Option<(Trash, &'a Path)> {
    let users = format!(".Trash-{uid}");
    let uid = uid.to_string();
    let mut top = PathBuf::new();
    let mut components = path.components();
    while let Some(component) = components.next() {
        let name = component.as_os_str();
        let rest = components.as_path();
        if name == users.as_str() {
            if let Ok(below) = rest.strip_prefix("files")
                && is_mount_point(&top)
            {
                let trash = Trash { dir: top.join(name), topdir: Some(top) };
                return Some((trash, below));
            }
        } else if name == ".Trash"
            && let Ok(below) = rest.strip_prefix(Path::new(&uid).join("files"))
            && is_mount_point(&top)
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
pub fn list(cancellable: &gio::Cancellable) -> std::io::Result<Vec<Item>> {
    use gio::prelude::*;
    let top = gio::File::for_uri(ADDRESS);
    let mut children = crate::gfile::listing(
        &top,
        "standard::target-uri",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        cancellable,
    )
    .map_err(crate::gfile::to_io)?;
    let mut items = Vec::new();
    while let Some(info) = children.next().transpose().map_err(crate::gfile::to_io)? {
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

/// What the wastebasket held when it was read: its items, found by where each is and by
/// where each came from. Read once for a whole operation — putting back several items,
/// undoing an F8 — and looked up from then on.
///
/// Each put back used to read it all again: `trash:///` listed and every item's
/// `.trashinfo` read, for every item put back, and once more after it ([`settle`]) — 5000
/// items restored were ten thousand listings and tens of millions of reads, with nothing on
/// screen.
pub struct Contents {
    items: Vec<Item>,
    by_path: std::collections::HashMap<PathBuf, usize>,
    by_origin: std::collections::HashMap<PathBuf, Vec<usize>>,
}

impl Contents {
    /// What gvfsd-trash lists: [`list`]. Blocking.
    pub fn read(cancellable: &gio::Cancellable) -> std::io::Result<Self> {
        list(cancellable).map(Self::of)
    }

    /// `items`, looked up by path and by origin.
    pub fn of(items: Vec<Item>) -> Self {
        let mut by_path = std::collections::HashMap::new();
        let mut by_origin: std::collections::HashMap<PathBuf, Vec<usize>> =
            std::collections::HashMap::new();
        for (index, item) in items.iter().enumerate() {
            by_path.insert(item.path.clone(), index);
            if let Some((from, _)) = &item.origin {
                by_origin.entry(from.clone()).or_default().push(index);
            }
        }
        Contents { items, by_path, by_origin }
    }

    /// The item whose file is at `path`.
    pub fn at(&self, path: &Path) -> Option<&Item> {
        self.by_path.get(path).map(|&index| &self.items[index])
    }

    /// The item `original` became when it was deleted between `began` and `ended`: see
    /// [`choose`].
    pub fn chosen(&self, original: &Path, began: i64, ended: i64) -> Option<&Item> {
        let candidates: Vec<Item> =
            self.by_origin.get(original)?.iter().map(|&index| self.items[index].clone()).collect();
        let chosen = choose(&candidates, original, began, ended)?;
        self.at(&chosen.path)
    }
}

/// Has gvfsd-trash look at the wastebasket afresh when dropped ([`settle`]): once, after
/// the last of several items put back or deleted, whatever way the loop over them ended.
pub struct Settle<'a>(pub &'a gio::Cancellable);

impl Drop for Settle<'_> {
    fn drop(&mut self) {
        settle(self.0);
    }
}

/// How putting back from the wastebasket went ([`restore_items`]).
#[derive(Debug, Default)]
pub struct Restored {
    /// Each item put back — where it was in the wastebasket — and where it went.
    pub restored: Vec<(PathBuf, PathBuf)>,
    /// Each item that was not, and why.
    pub failures: Vec<(PathBuf, RestoreError)>,
    /// Stopped by the user before the end: what is in neither list was not reached.
    pub cancelled: bool,
    /// How many were put back, and how many were asked: what the operations' list counted.
    pub done: u64,
    pub total: u64,
}

/// Puts the items at `items` back where they came from, making the folders on the way that
/// have gone since, as Nautilus does — as an operation: the wastebasket read once
/// ("Preparing..." in the operations' list), then each item counted, the pause and the
/// cancellation looked at before each, and the cancellation reaching the move in flight.
/// Blocking: on the operation's thread of its own.
pub fn restore_items(items: &[PathBuf], progress: &MultiFileProgressReporter) -> Restored {
    let mut outcome = Restored::default();
    let contents = match Contents::read(&progress.cancellable) {
        Ok(contents) => contents,
        Err(_) if progress.is_cancelled() => {
            outcome.cancelled = true;
            return outcome;
        }
        Err(error) => {
            let message = error.to_string();
            outcome.failures = items
                .iter()
                .map(|item| {
                    (item.clone(), RestoreError::Io(std::io::Error::other(message.clone())))
                })
                .collect();
            return outcome;
        }
    };
    outcome.total = items.len() as u64;
    let mut steps = Steps::new(progress, items.len());
    // After a restore that was stopped too: what it had put back is out of the wastebasket.
    let _settle = Settle(progress.patience.over());
    for path in items {
        if !steps.go_on() {
            outcome.cancelled = true;
            break;
        }
        let result = contents.at(path).ok_or(RestoreError::NotThere).and_then(|item| {
            let (original, _) = item.origin.clone().ok_or(RestoreError::NoOrigin)?;
            put_back(item, &original, &progress.cancellable).map(|()| original)
        });
        match result {
            Ok(original) => {
                outcome.done += 1;
                steps.done();
                outcome.restored.push((path.clone(), original));
            }
            Err(RestoreError::Io(error)) if progress.is_cancelled() => {
                tracing::debug!(%error, "Putting back called off");
                outcome.cancelled = true;
                break;
            }
            Err(error) => outcome.failures.push((path.clone(), error)),
        }
    }
    outcome
}

/// How long after an F8 gvfsd-trash may not yet list what it put in: it learns of a new
/// item through inotify, a moment after. A toast's "Undo" pressed at once found nothing.
const JUST_DELETED: i64 = 5;

/// Puts each of `originals` back where it was, from the wastebasket it went into between
/// `began` and `ended` — undoing F8, as an operation — and says how each went, in the same
/// order: `None` for one that was not reached before it was called off. Blocking.
///
/// The wastebasket is read once. What is not in it is looked for again, for a couple of
/// seconds, only where the F8 ended a moment ago: gvfsd-trash may not list it yet. An F8 of
/// long ago whose items have gone since — the wastebasket emptied — is told so at once; it
/// used to wait two seconds an item, reading the wastebasket twenty times for each.
pub fn restore_all(
    originals: &[PathBuf],
    began: i64,
    ended: i64,
    progress: &MultiFileProgressReporter,
) -> Vec<Option<Result<(), RestoreError>>> {
    let mut results: Vec<Option<Result<(), RestoreError>>> =
        originals.iter().map(|_| None).collect();
    let mut steps = Steps::new(progress, originals.len());
    // Called off too: what it had put back is out of the wastebasket.
    let _settle = Settle(progress.patience.over());
    let mut tries = 0;
    loop {
        let contents = match Contents::read(&progress.cancellable) {
            Ok(contents) => contents,
            Err(_) if progress.is_cancelled() => return results,
            Err(error) => {
                let message = error.to_string();
                let failed = || Err(RestoreError::Io(std::io::Error::other(message.clone())));
                return results
                    .into_iter()
                    .map(|result| result.or_else(|| Some(failed())))
                    .collect();
            }
        };
        for (original, result) in originals.iter().zip(results.iter_mut()) {
            if result.is_some() {
                continue;
            }
            let Some(item) = contents.chosen(original, began, ended) else { continue };
            if !steps.go_on() {
                return results;
            }
            match put_back(item, original, &progress.cancellable) {
                Err(RestoreError::Io(_)) if progress.is_cancelled() => return results,
                back => {
                    if back.is_ok() {
                        steps.done();
                    }
                    *result = Some(back);
                }
            }
        }
        tries += 1;
        let missing = results.iter().any(Option::is_none);
        let recent = crate::utils::now() <= ended + JUST_DELETED;
        if !missing || !recent || tries == 20 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    results.into_iter().map(|result| result.or(Some(Err(RestoreError::NotThere)))).collect()
}

/// Moves `item` out of the wastebasket to `original`, through gvfs: `g_file_move` from its
/// `trash:///` file, which takes its `.trashinfo` along. Never over what is there — no
/// `OVERWRITE`, and the backend answers `Exists`; that look and the move are gvfs's, two
/// steps as in Nautilus, where a rename of our own was one (`renameat2`) before the
/// wastebasket went to gvfs. gvfsd-trash is to look again afterwards: the caller's
/// [`Settle`], once for all it puts back.
#[allow(clippy::disallowed_methods)] // Of an address, not a path, and through `gfile::reach`.
fn put_back(
    item: &Item,
    original: &Path,
    cancellable: &gio::Cancellable,
) -> Result<(), RestoreError> {
    use gio::prelude::*;
    if let Some(top) = locate(&item.path).and_then(|located| located.trash.topdir)
        && leads_off(&top, original, cancellable).map_err(RestoreError::Io)?
    {
        return Err(RestoreError::LeadsOff);
    }
    if let Some(parent) = original.parent() {
        crate::gfile::make_dir_all(parent, cancellable).map_err(RestoreError::Io)?;
    }
    let (from, to) = (gio::File::for_uri(&item.uri), gio::File::for_path(original));
    let flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS;
    let moved = crate::gfile::reach(true, cancellable, move |cancellable| {
        from.move_(&to, flags, Some(cancellable), None).map_err(crate::gfile::to_io)
    });
    moved.map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => RestoreError::Occupied,
        std::io::ErrorKind::NotFound if crate::gfile::absent(&item.path, cancellable) => {
            RestoreError::NotThere
        }
        _ => RestoreError::Io(error),
    })
}

/// Whether a link on the way to `original` leads off the disk with its top at `top`, whose own
/// trash it is to go back out of: asked of the folder nearest to it that is there, before any
/// is made. [`parse_info`] sees to what a disk's trash writes; a disk brought from elsewhere may
/// hold a link as well, `photos` leading to `~/.config`, and `photos/autostart/x.desktop` in its
/// trash went among the programs that start with the session.
fn leads_off(top: &Path, original: &Path, cancellable: &gio::Cancellable) -> std::io::Result<bool> {
    let far = crate::mounts::is_far(original);
    let (top, original) = (top.to_path_buf(), original.to_path_buf());
    crate::gfile::reach(far, cancellable, move |_| {
        let top = top.canonicalize()?;
        for folder in original.ancestors().skip(1) {
            match folder.canonicalize() {
                Ok(real) => return Ok(!real.starts_with(&top)),
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                // A link that leads nowhere yet: nobody can say it stays on the disk.
                Err(_) if folder.symlink_metadata().is_ok() => return Ok(true),
                Err(_) => {}
            }
        }
        Ok(true)
    })
}

/// Has gvfsd-trash look at the wastebasket afresh — after something went out of it through
/// gvfs, put back or deleted for good. Until something lists it again, gvfsd-trash takes
/// no notice of a new item of the same name: a file put back and deleted again was not in
/// the wastebasket at all (measured, gvfs 1.58 — `gio list` in between, and it was). Errors
/// are of no matter here. Blocking.
pub fn settle(cancellable: &gio::Cancellable) {
    let _ = crate::gfile::listing(
        &gio::File::for_uri(ADDRESS),
        "",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        cancellable,
    );
}

/// Deletes `item` for good, with everything in it and its `.trashinfo`, through gvfs —
/// [`settle`] after the last of several. Blocking.
#[allow(clippy::disallowed_methods)] // Of an address, not a path, and through `gfile::reach`.
pub fn delete(item: &Item, cancellable: &gio::Cancellable) -> std::io::Result<()> {
    use gio::prelude::*;
    let file = gio::File::for_uri(&item.uri);
    crate::gfile::reach(true, cancellable, move |cancellable| {
        file.delete(Some(cancellable)).map_err(crate::gfile::to_io)
    })
}

/// Why a file could not be put back.
#[derive(Debug)]
pub enum RestoreError {
    /// Not in the wastebasket — emptied, or put back already.
    NotThere,
    /// It is there, and nothing says where it was before: its `.trashinfo` is damaged, or names
    /// a place it cannot be ([`parse_info`]).
    NoOrigin,
    /// The folder it was in is reached through a link that leads off the disk its trash is on
    /// ([`leads_off`]).
    LeadsOff,
    /// Something is where it was.
    Occupied,
    Io(std::io::Error),
}

impl RestoreError {
    pub fn message(&self, name: &str) -> String {
        match self {
            Self::NotThere => tr!("\"{}\" is not in the wastebasket any more", name),
            Self::NoOrigin => {
                tr!("\"{}\" stays in the wastebasket: where it was before is not known", name)
            }
            Self::LeadsOff => tr!(
                "\"{}\" stays in the wastebasket: a link on the way to where it was leads to another place, off its disk",
                name
            ),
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
/// of its filesystem's top. Nor is a whole path in such a trash that leads outside that top,
/// which the specification leaves to the home trash: a stick brought from elsewhere put a file
/// of its own among the programs that start with the session. Such an item is listed with no
/// original place, and is not put back.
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
        Some(top) => Some(top.join(path)).filter(|path| path.starts_with(top)),
        None => Some(path).filter(|path| path.is_absolute()),
    };
    Some((path?, deleted?))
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

    fn item(path: &str, from: Option<&str>, deleted: i64) -> Item {
        Item {
            path: PathBuf::from(path),
            uri: format!("trash:///{}", Path::new(path).file_name().unwrap().to_string_lossy()),
            origin: from.map(|from| (PathBuf::from(from), deleted)),
        }
    }

    /// The wastebasket read once answers every look after: an item by where its file is,
    /// and what F8 made of a path — the latest of those deleted in the time asked about,
    /// none from another path and none outside it.
    #[test]
    fn the_wastebasket_read_once_is_looked_up_by_path_and_by_origin() {
        let contents = Contents::of(vec![
            item("/t/files/a.txt", Some("/home/u/a.txt"), 100),
            item("/t/files/a.2.txt", Some("/home/u/a.txt"), 200),
            item("/t/files/b.txt", Some("/home/u/b.txt"), 150),
            item("/t/files/lost", None, 0),
        ]);

        assert_eq!(
            contents.at(Path::new("/t/files/b.txt")).map(|found| found.uri.as_str()),
            Some("trash:///b.txt")
        );
        assert!(contents.at(Path::new("/t/files/lost")).is_some());
        assert!(contents.at(Path::new("/t/files/none")).is_none());

        let chosen = |original: &str, began, ended| {
            contents.chosen(Path::new(original), began, ended).map(|found| found.path.clone())
        };
        assert_eq!(chosen("/home/u/a.txt", 90, 250), Some(PathBuf::from("/t/files/a.2.txt")));
        assert_eq!(chosen("/home/u/a.txt", 90, 120), Some(PathBuf::from("/t/files/a.txt")));
        assert_eq!(chosen("/home/u/a.txt", 300, 400), None);
        assert_eq!(chosen("/home/u/c.txt", 0, 1000), None);
    }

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
        TEST_MOUNTS.with_borrow_mut(|points| points.push(top.clone()));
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

    /// The mount points of the tests of placing a path: a stick, a disk, a backup disk, and
    /// gvfs's one FUSE mount.
    fn mounted(path: &Path) -> bool {
        ["/", "/media/u/STICK", "/mnt/disk", "/mnt/backup", "/run/user/1000/gvfs"]
            .iter()
            .any(|point| Path::new(point) == path)
    }

    #[test]
    fn a_path_is_placed_in_the_wastebasket_by_its_shape() {
        let home = Path::new("/home/u/.local/share/Trash");
        let at = |path: &str| locate_under(Path::new(path), home, 1000, &mounted);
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

    /// Through GLib's own table: the root and the kernel's own filesystems are system
    /// internal on any machine, and keep no trash; what is kept is mounted.
    #[test]
    fn the_mount_table_is_read_as_gvfsd_trash_reads_it() {
        let kept = trash_mounts();
        for internal in ["/", "/proc", "/sys", "/dev"] {
            assert!(!kept.contains(&PathBuf::from(internal)), "{internal} keeps a trash");
        }
        let table = crate::mounts::table();
        let table = String::from_utf8_lossy(&table);
        for point in &kept {
            let point = point.to_string_lossy().replace(' ', "\\040");
            assert!(table.lines().any(|line| line.split(' ').nth(1) == Some(&point)), "{point}");
        }
    }

    /// The mounts whose trash gvfsd-trash keeps: its options settle it, then fstab's for one
    /// with none or one GLib calls system internal, and failing both, all but those.
    #[test]
    fn a_trash_is_kept_where_gvfsd_trash_keeps_one() {
        let stick = "rw,nosuid,nodev,relatime,uid=1000,uhelper=udisks2";
        assert!(keeps_a_trash(Some(stick), false, None));
        assert!(!keeps_a_trash(Some("rw,relatime"), true, None), "the root, /tmp, /boot");
        assert!(!keeps_a_trash(Some("rw,x-gvfs-notrash"), false, None));
        assert!(keeps_a_trash(Some("rw,x-gvfs-trash"), true, None));
        // Said in fstab only: asked there for an internal mount, or one with no options.
        assert!(keeps_a_trash(Some("rw,relatime"), true, Some("defaults,x-gvfs-trash")));
        assert!(!keeps_a_trash(None, false, Some("defaults,x-gvfs-notrash")));
        assert!(keeps_a_trash(Some("rw"), false, Some("defaults,x-gvfs-notrash")));
        assert!(keeps_a_trash(None, false, None));
    }

    /// A disk's trash is at the top of a mounted filesystem, and nowhere else: the copy of a
    /// stick on a backup disk, trash and all, is a folder; so is one on a server or in an
    /// archive, which gvfs mounts under its one FUSE mount point.
    #[test]
    fn a_trash_shaped_folder_away_from_a_filesystems_top_is_a_folder() {
        let home = Path::new("/home/u/.local/share/Trash");
        let at = |path: &str| locate_under(Path::new(path), home, 1000, &mounted);
        for path in [
            "/mnt/backup/stick/.Trash-1000/files",
            "/mnt/backup/stick/.Trash-1000/files/x.jpg",
            "/mnt/backup/stick/.Trash/1000/files/x",
            "/run/user/1000/gvfs/sftp:host=example-server/.Trash-1000/files/x",
            "/run/user/1000/gvfs/archive:host=file%253A%252F%252F%252Fa.zip/.Trash-1000/files",
        ] {
            assert_eq!(at(path), None, "{path}");
        }
        let backup = at("/mnt/backup/.Trash-1000/files/x.jpg").unwrap();
        assert_eq!(backup.trash.topdir.as_deref(), Some(Path::new("/mnt/backup")));
        // A trash at a disk's top, inside a folder copied there, is still that disk's.
        let nested = at("/mnt/backup/.Trash-1000/files/stick/.Trash-1000/files/y").unwrap();
        assert_eq!(nested.top.as_deref(), Some(OsStr::new("stick")));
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

    /// A stick's own trash puts back onto the stick and nowhere else, and the home one knows
    /// whole paths only.
    #[test]
    fn a_sticks_trash_names_no_place_outside_the_stick() {
        let from = |path: &str, top: Option<&str>| {
            let text = format!("[Trash Info]\nPath={path}\nDeletionDate=2026-10-21T18:44:05\n");
            parse_info(&text, top.map(Path::new)).map(|(path, _)| path)
        };
        let stick = Some("/media/stick");
        assert_eq!(from("/home/u/.config/autostart/x.desktop", stick), None);
        assert_eq!(from("/media/stick2/a.txt", stick), None);
        assert_eq!(from("/media/stick/a.txt", stick), Some("/media/stick/a.txt".into()));
        assert_eq!(from("a.txt", None), None);
    }

    /// Nor does a link on the stick lead what it puts back off it: the folder it was in is
    /// asked about with the links followed, and nothing is made on the other side of one.
    #[test]
    fn a_link_on_a_stick_leads_nothing_put_back_off_it() {
        use std::os::unix::fs::symlink;
        let config = tempfile::TempDir::new().unwrap();
        let was = "photos/autostart/x.desktop";
        let (tmp, trash) = top_with(&[("x.desktop", was, false)]);
        let top = tmp.path();
        symlink(config.path(), top.join("photos")).unwrap();
        let item = Item {
            path: trash.files().join("x.desktop"),
            uri: format!("{ADDRESS}no-such-item-of-a-test"),
            origin: trash.origin_of(OsStr::new("x.desktop")),
        };
        let original = item.origin.clone().unwrap().0;
        assert_eq!(original, top.join(was));

        let back = put_back(&item, &original, &crate::gfile::never());

        assert!(matches!(back, Err(RestoreError::LeadsOff)), "{back:?}");
        assert!(!config.path().join("autostart").exists(), "a folder was made off the stick");

        // Links within the stick, a folder that has gone, and one that leads nowhere.
        std::fs::create_dir(top.join("2026")).unwrap();
        symlink("2026", top.join("latest")).unwrap();
        symlink("/no/such/place", top.join("nowhere")).unwrap();
        let off = |was: &str| leads_off(top, &top.join(was), &crate::gfile::never()).unwrap();
        assert!(!off("latest/a.jpg") && !off("gone/deeper/a.jpg") && !off("a.jpg"));
        assert!(off("photos/a.jpg") && off("nowhere/a.jpg") && off("nowhere/deeper/a.jpg"));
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
