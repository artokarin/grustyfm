// SPDX-License-Identifier: GPL-3.0-or-later

//! The wastebasket: what is in it, putting things back, and deleting them for good — for
//! a panel standing in it, and for undoing a deletion.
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
//!
//! **A filesystem's own trash is taken only once it passes the specification's checks**
//! ([`usable`]): neither it nor its `files` and `info` a link, the user's own, and the
//! administrator's `.Trash` with its sticky bit. A disk is anyone's to write: a trash on a
//! stick whose `files` led to `/home` was listed as the user's deleted files, and emptying
//! the wastebasket deleted the home through it.
//!
//! **A panel shows the wastebasket as a place**, `trash:///`, standing at the home trash's
//! `files` ([`root`]) — a real folder, so going there, back and forth, refreshing and
//! watching are a folder's. What it lists there is every trash's contents ([`all`]), each
//! item by the name it had. A folder in it can be walked into and looked at, read-only, as
//! an archive's. Where a path is in it is told by the path's shape ([`locate`]), as an
//! archive's is by the mount's name: `$XDG_DATA_HOME/Trash/files/…`, or `.Trash-$uid/files/…`
//! or `.Trash/$uid/files/…` under a filesystem's top.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use tr::tr;

use gtk::glib;

use crate::remote::Crumb;

/// Set by the GUI tests' driver, and by nothing else: the wastebasket is the home trash
/// alone. The home trash is in the test's own `XDG_DATA_HOME`, but a filesystem's own trash
/// — `/media/u/STICK/.Trash-1000` — is the developer's, and a test emptying the wastebasket
/// would empty it.
pub const TEST_HOME_ONLY: &str = "GRUSTYFM_TEST_TRASH_HOME_ONLY";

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
    fn home() -> Self {
        Trash { dir: home_trash(), topdir: None }
    }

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

/// A filesystem's own trash directories under its top `top`, as the specification names
/// them: the administrator's `.Trash/$uid`, then the user's `.Trash-$uid`.
fn own_trashes(top: &Path, uid: u32) -> [Trash; 2] {
    let topdir = Some(top.to_path_buf());
    [
        Trash { dir: top.join(".Trash").join(uid.to_string()), topdir: topdir.clone() },
        Trash { dir: top.join(format!(".Trash-{uid}")), topdir },
    ]
}

/// Every trash there is: the home one, and the own trash of every filesystem of this
/// machine's that has one — the far ones (FUSE, the network) are not asked, a `stat` there
/// waiting on a server. With [`TEST_HOME_ONLY`], the home one alone.
pub fn all() -> Vec<Trash> {
    if crate::utils::test_hook(TEST_HOME_ONLY).is_some() {
        return vec![Trash::home()];
    }
    all_from(Trash::home(), &crate::mounts::near(&crate::mounts::table()), uid())
}

/// `home`, then every own trash under `tops` that is there and [`usable`], each once: a
/// filesystem mounted twice, bound elsewhere, has its trash in both places.
fn all_from(home: Trash, tops: &[PathBuf], uid: u32) -> Vec<Trash> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    // The home one counts before anything has gone into it: a panel stands there. Its
    // `files` is followed, as it always was: the home is the user's own, and a link there is
    // one they made.
    match std::fs::metadata(home.files()) {
        Ok(meta) if meta.is_dir() => {
            seen.insert((meta.dev(), meta.ino()));
        }
        _ => {}
    }
    found.push(home);

    for trash in tops.iter().flat_map(|top| own_trashes(top, uid)) {
        // Nothing there is what nearly every disk says.
        if std::fs::symlink_metadata(&trash.dir).is_err() {
            continue;
        }
        if !usable(&trash, uid) {
            report_unusable(&trash.dir);
            continue;
        }
        match std::fs::symlink_metadata(trash.files()) {
            Ok(meta) if meta.is_dir() => {
                if seen.insert((meta.dev(), meta.ino())) {
                    found.push(trash);
                }
            }
            _ => {}
        }
    }
    found
}

/// Whether a filesystem's own trash may be listed, emptied and put back from: the checks
/// the specification asks for, as GLib's `g_file_trash` makes them before it trashes
/// anything there — and the same of `files` and `info`, which nothing else stops being a
/// link.
///
/// Without them a trash was whatever a disk said it was. A stick formatted elsewhere with
/// `.Trash-1000/files` a link to `/home`, or another user's `/dev/shm/.Trash-1000`, had the
/// home folders listed as deleted items, and "Empty the Wastebasket" deleted them through
/// the link. Every check looks at the entry itself (`symlink_metadata`), never through it:
///
/// - the administrator's `.Trash` is a directory with the sticky bit, which the
///   specification requires before a `.Trash/$uid` in it may be used;
/// - `.Trash/$uid` or `.Trash-$uid` is a directory owned by the user — on this machine
///   nobody else can make one so;
/// - `files` and `info`, where they are, are directories.
///
/// The home trash is the user's own and is not asked: [`all_from`] never hands it here.
fn usable(trash: &Trash, uid: u32) -> bool {
    let Some(top) = &trash.topdir else {
        return true;
    };
    let directory =
        |path: &Path| std::fs::symlink_metadata(path).ok().filter(|meta| meta.file_type().is_dir());
    let shared = top.join(".Trash");
    if trash.dir.parent() == Some(shared.as_path())
        && directory(&shared).is_none_or(|meta| meta.mode() & libc::S_ISVTX == 0)
    {
        return false;
    }
    if directory(&trash.dir).is_none_or(|meta| meta.uid() != uid) {
        return false;
    }
    ["files", "info"].iter().all(|part| match std::fs::symlink_metadata(trash.dir.join(part)) {
        Ok(meta) => meta.file_type().is_dir(),
        // Not made yet: nothing has gone in.
        Err(_) => true,
    })
}

/// Says in the log, once a run, that the trash at `dir` failed its checks — what the
/// specification asks to be reported. Not to the user: the trash is simply not shown, and
/// the panels ask for the trashes every time they read the wastebasket.
fn report_unusable(dir: &Path) {
    static REPORTED: std::sync::LazyLock<std::sync::Mutex<HashSet<PathBuf>>> =
        std::sync::LazyLock::new(Default::default);
    let mut reported = REPORTED.lock().unwrap_or_else(|poison| poison.into_inner());
    if reported.insert(dir.to_path_buf()) {
        tracing::warn!(
            trash = %dir.display(),
            "A disk's trash is not used: it is a link, someone else's, or lacks the sticky bit the specification asks for"
        );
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

/// Every item in `trashes`: what emptying the wastebasket deletes.
pub fn items(trashes: &[Trash]) -> Vec<PathBuf> {
    trashes
        .iter()
        .filter_map(|trash| std::fs::read_dir(trash.files()).ok())
        .flat_map(|read_dir| read_dir.flatten().map(|entry| entry.path()))
        .collect()
}

/// Takes away the `.trashinfo` of the item at `item`, once the item itself has gone from
/// the wastebasket: deleted for good, or put back.
pub fn forget(item: &Path) {
    let Some(located) = locate(item).filter(Located::is_item) else { return };
    let Some(top) = &located.top else { return };
    let info = located.trash.info_of(top);
    if let Err(error) = std::fs::remove_file(&info)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(info = %info.display(), %error, "A trash info stayed");
    }
}

/// Takes away the `.trashinfo`s no item answers any more — what an emptied wastebasket
/// leaves when an item had gone some other way.
pub fn forget_strays(trashes: &[Trash]) {
    for trash in trashes {
        let Ok(infos) = std::fs::read_dir(trash.dir.join("info")) else { continue };
        for info in infos.flatten() {
            let name = info.file_name();
            let Some(item) = name.to_str().and_then(|name| name.strip_suffix(".trashinfo")) else {
                continue;
            };
            if std::fs::symlink_metadata(trash.files().join(item)).is_err() {
                let _ = std::fs::remove_file(info.path());
            }
        }
    }
}

/// Puts the item at `item` back where it came from, making the folders on the way that
/// have gone since, as Nautilus does. Where it went, or why it could not. Blocking: run it
/// off the main thread.
pub fn restore_item(item: &Path) -> Result<PathBuf, RestoreError> {
    let located = locate(item).filter(Located::is_item).ok_or(RestoreError::NotThere)?;
    let top = located.top.as_ref().ok_or(RestoreError::NotThere)?;
    let (original, _) = located.trash.origin_of(top).ok_or(RestoreError::NotThere)?;
    if std::fs::symlink_metadata(item).is_err() {
        return Err(RestoreError::NotThere);
    }
    // Looked at first, so that no folder is made on the way to a place that is taken; the
    // rename has the last word.
    if std::fs::symlink_metadata(&original).is_ok() {
        return Err(RestoreError::Occupied);
    }
    if let Some(parent) = original.parent() {
        std::fs::create_dir_all(parent).map_err(RestoreError::Io)?;
    }
    rename_noreplace(item, &original)?;
    forget(item);
    Ok(original)
}

/// Renames `from` to `to` unless something is there — in one call, `renameat2` with
/// `RENAME_NOREPLACE`. A look and then `rename(2)` left a moment between them, and what
/// turned up at `to` in it was replaced by what was put back: a file saved meanwhile under
/// the same name, gone for good.
///
/// Where the filesystem does not take the flag (`EINVAL`) or the kernel has no such call,
/// the look and the rename it is, as before.
fn rename_noreplace(from: &Path, to: &Path) -> Result<(), RestoreError> {
    use std::os::unix::ffi::OsStrExt;
    let path = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| RestoreError::Io(std::io::ErrorKind::InvalidInput.into()))
    };
    let (from_c, to_c) = (path(from)?, path(to)?);
    // SAFETY: two NUL-terminated paths that outlive the call; nothing else is handed over.
    let done = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if done == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EEXIST) => Err(RestoreError::Occupied),
        Some(libc::EINVAL | libc::ENOSYS) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(RestoreError::Occupied);
            }
            std::fs::rename(from, to).map_err(RestoreError::Io)
        }
        _ => Err(RestoreError::Io(error)),
    }
}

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

/// The entry `original` became when it was deleted between `began` and `ended`: the latest,
/// if it went in more than once. A second either side, because the trash keeps whole
/// seconds and the journal reads the clock on its own.
pub fn choose<'a>(
    entries: &'a [Entry],
    original: &Path,
    began: i64,
    ended: i64,
) -> Option<&'a Entry> {
    entries
        .iter()
        .filter(|entry| entry.original == original)
        .filter(|entry| began - 1 <= entry.deleted && entry.deleted <= ended + 1)
        .max_by_key(|entry| entry.deleted)
}

/// The trash directories `path` could have gone to, each with the top of its filesystem
/// for a trash that keeps its paths relative to it — a filesystem's own only where it is
/// [`usable`], as when the wastebasket is listed.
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
        let uid = uid();
        dirs.extend(
            own_trashes(&top, uid)
                .into_iter()
                .filter(|trash| usable(trash, uid))
                .map(|trash| (trash.dir, trash.topdir)),
        );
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
            Some(Entry { name, original, deleted })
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
        rename_noreplace(&trash.join("files").join(&entry.name), original)?;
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

    /// What is put back never replaces what is there — however late it turned up: the
    /// rename itself refuses, not only the look before it.
    #[test]
    fn putting_back_replaces_nothing_that_is_there() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (item, place) = (tmp.path().join("item"), tmp.path().join("place"));
        std::fs::write(&item, "deleted").unwrap();
        std::fs::write(&place, "saved since").unwrap();
        assert!(matches!(rename_noreplace(&item, &place), Err(RestoreError::Occupied)));
        assert_eq!(std::fs::read_to_string(&place).unwrap(), "saved since");
        assert!(item.exists());

        std::fs::remove_file(&place).unwrap();
        assert!(rename_noreplace(&item, &place).is_ok());
        assert_eq!(std::fs::read_to_string(&place).unwrap(), "deleted");

        // A folder too, and a folder in the way of one.
        let (folder, back) = (tmp.path().join("folder"), tmp.path().join("back"));
        std::fs::create_dir_all(folder.join("inside")).unwrap();
        std::fs::create_dir(&back).unwrap();
        assert!(matches!(rename_noreplace(&folder, &back), Err(RestoreError::Occupied)));
        std::fs::remove_dir(&back).unwrap();
        assert!(rename_noreplace(&folder, &back).is_ok());
        assert!(back.join("inside").is_dir());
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
    fn every_trash_is_found_once_and_the_homes_even_when_empty() {
        let (tmp, own) = top_with(&[]);
        let home = Trash { dir: tmp.path().join("no-home-trash-yet"), topdir: None };
        let tops =
            [tmp.path().to_path_buf(), tmp.path().to_path_buf(), PathBuf::from("/nonexistent")];
        let found = all_from(home.clone(), &tops, uid());
        assert_eq!(found, [home, own]);
    }

    /// What a stick formatted elsewhere can hold: a trash whose `files` leads to the home.
    /// Listed, the home's folders were the wastebasket's items, and emptying it deleted them.
    #[test]
    fn a_trash_whose_files_is_a_link_is_not_used() {
        let tmp = tempfile::TempDir::new().unwrap();
        let precious = tmp.path().join("precious");
        std::fs::create_dir(&precious).unwrap();
        std::fs::write(precious.join("thesis.odt"), "years of work").unwrap();
        let top = tmp.path().join("stick");
        let dir = top.join(format!(".Trash-{}", uid()));
        std::fs::create_dir_all(dir.join("info")).unwrap();
        std::os::unix::fs::symlink(&precious, dir.join("files")).unwrap();

        let home = Trash { dir: tmp.path().join("no-home-trash-yet"), topdir: None };
        let found = all_from(home.clone(), &[top], uid());
        assert_eq!(found, [home]);
        assert!(items(&found).is_empty());
        assert!(precious.join("thesis.odt").exists());
    }

    #[test]
    fn a_trash_that_is_a_link_itself_is_not_used() {
        let (tmp, real) = top_with(&[("a.txt", "a.txt", false)]);
        let top = tmp.path().join("elsewhere");
        std::fs::create_dir(&top).unwrap();
        std::os::unix::fs::symlink(&real.dir, top.join(format!(".Trash-{}", uid()))).unwrap();
        let info_link_top = tmp.path().join("info-elsewhere");
        let dir = info_link_top.join(format!(".Trash-{}", uid()));
        std::fs::create_dir_all(dir.join("files")).unwrap();
        std::os::unix::fs::symlink(real.dir.join("info"), dir.join("info")).unwrap();

        let home = Trash { dir: tmp.path().join("no-home-trash-yet"), topdir: None };
        assert_eq!(all_from(home.clone(), &[top, info_link_top], uid()), [home]);
    }

    /// Made by this user, asked for as somebody else's: on this machine only that somebody
    /// could have made it so, and anyone else's is not to be emptied.
    #[test]
    fn a_trash_owned_by_someone_else_is_not_used() {
        let tmp = tempfile::TempDir::new().unwrap();
        let other = uid() + 1;
        std::fs::create_dir_all(tmp.path().join(format!(".Trash-{other}")).join("files")).unwrap();
        let home = Trash { dir: tmp.path().join("no-home-trash-yet"), topdir: None };
        assert_eq!(all_from(home.clone(), &[tmp.path().to_path_buf()], other), [home]);
    }

    #[test]
    fn the_administrators_trash_is_used_only_with_its_sticky_bit() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let top = tmp.path().to_path_buf();
        let shared = top.join(".Trash");
        std::fs::create_dir_all(shared.join(uid().to_string()).join("files")).unwrap();
        let home = Trash { dir: top.join("no-home-trash-yet"), topdir: None };

        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        let alone = all_from(home.clone(), std::slice::from_ref(&top), uid());
        assert_eq!(alone, std::slice::from_ref(&home));

        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777)).unwrap();
        let found = all_from(home.clone(), std::slice::from_ref(&top), uid());
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[1].dir, shared.join(uid().to_string()));
    }

    #[test]
    fn a_path_that_climbs_out_is_no_place_of_origin() {
        for path in ["../../home/u/.bashrc", "photos/../../x", "/home/u/../../etc/x"] {
            let text = format!("[Trash Info]\nPath={path}\nDeletionDate=2026-10-21T18:44:05\n");
            assert_eq!(parse_info(&text, Some(Path::new("/media/stick"))), None, "{path}");
        }
    }

    #[test]
    fn an_item_put_back_goes_where_it_was_folders_and_all_and_its_info_with_it() {
        let (tmp, trash) = top_with(&[("a.2.txt", "gone/deeper/a.txt", false)]);
        let item = trash.files().join("a.2.txt");
        let original = tmp.path().join("gone/deeper/a.txt");
        assert_eq!(restore_item(&item).ok(), Some(original.clone()));
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "data");
        assert!(!trash.info_of(OsStr::new("a.2.txt")).exists());
        // Put back already: not there.
        assert!(matches!(restore_item(&item), Err(RestoreError::NotThere)));
    }

    #[test]
    fn an_item_whose_place_is_taken_stays_in_the_wastebasket() {
        let (tmp, trash) = top_with(&[("a.txt", "a.txt", false)]);
        std::fs::write(tmp.path().join("a.txt"), "another").unwrap();
        let item = trash.files().join("a.txt");
        assert!(matches!(restore_item(&item), Err(RestoreError::Occupied)));
        assert!(item.exists());
        // Something inside an item cannot be put back on its own.
        assert!(matches!(
            restore_item(&trash.files().join("a.txt/x")),
            Err(RestoreError::NotThere)
        ));
    }

    #[test]
    fn an_item_deleted_for_good_takes_its_info_and_strays_go_too() {
        let (_tmp, trash) = top_with(&[("a.txt", "a.txt", false), ("b.txt", "b.txt", false)]);
        assert_eq!(items(std::slice::from_ref(&trash)).len(), 2);
        let a = trash.files().join("a.txt");
        std::fs::remove_file(&a).unwrap();
        forget(&a);
        assert!(!trash.info_of(OsStr::new("a.txt")).exists());
        // b went some other way: its info is a stray.
        std::fs::remove_file(trash.files().join("b.txt")).unwrap();
        forget_strays(std::slice::from_ref(&trash));
        assert!(!trash.info_of(OsStr::new("b.txt")).exists());
        assert!(items(std::slice::from_ref(&trash)).is_empty());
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
