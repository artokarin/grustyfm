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
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tr::tr;
use tracing::{debug, warn};

use super::sorting::{self, SortOrder};
use crate::file_entry::{Details, EntryData, FileEntry};
use crate::in_turn::Asked;
use crate::utils;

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
    /// Whether the files whose names say nothing may be opened to tell their type: on a
    /// disk of this machine only. In a far away place ([`crate::gfile::is_far`]) — an archive,
    /// a share, rclone, sshfs, NFS — every open is a request to a daemon and often across the
    /// network: there the type is told by the name alone.
    pub sniff: bool,
    /// Whether the error is the user's want of permission, on this machine: what the
    /// administrator could open.
    pub denied: bool,
    /// What of the entries is there by its name alone, its server not having answered yet.
    pub unanswered: Vec<Unanswered>,
}

/// Entries of a folder of this machine's that are far away — a server's mount point, a link to
/// what is on one — and were asked about ([`crate::in_turn`]) and not heard of in time.
pub(super) struct Unanswered {
    pub paths: HashSet<PathBuf>,
    /// The entries as they answer: none for one that is not there any more.
    pub asked: Asked<Vec<EntryData>>,
}

/// How long a folder of this machine's waits for what is far away in it. A server that is well
/// answers in a few milliseconds, or tens; past this the folder shows what is known, and the
/// rest once it comes. The first reading waits so on the main thread.
const FAR_ENTRIES_WAIT: Duration = Duration::from_millis(300);

impl DirectoryListing {
    /// Has the entries nothing was heard of stay as `known` has them, by path: what they were
    /// the last time they answered says more than their names.
    pub(super) fn keep_known(&mut self, known: impl Fn(&Path) -> Option<EntryData>) {
        if self.unanswered.is_empty() {
            return;
        }
        for entry in &mut self.entries {
            if self.unanswered.iter().any(|unanswered| unanswered.paths.contains(&entry.path))
                && let Some(before) = known(&entry.path)
            {
                *entry = before;
            }
        }
    }
}

/// Reads the directory on a worker thread — a server's on one of its own
/// ([`crate::thread_pool::spawn_for`]) — and hands the listing over on the main one, for
/// the panel to apply ([`apply_listing`]) — it keeps the marks and the cursor across it
/// when the folder is the one it shows.
///
/// `generation` is the value the panel had when the read was asked for; `is_current`
/// is asked, on the main thread, whether it still is. A user walking quickly through
/// directories starts several reads, and they can finish in any order — without this
/// the slowest one would win and the panel would end up showing a directory the user
/// had already left.
pub(super) fn refresh_directory_async<F, G>(
    path: &Path,
    show_hidden: bool,
    order: SortOrder,
    cancellable: gio::Cancellable,
    is_current: F,
    on_done: G,
) where
    F: Fn() -> bool + Send + 'static,
    G: FnOnce(DirectoryListing) + Send + 'static,
{
    let folder = path.to_path_buf();

    crate::thread_pool::spawn_for(path, "listing", move || {
        let listing = read_listing(&folder, show_hidden, order, &cancellable);

        glib::idle_add_once(move || {
            // A read that has been overtaken says nothing and reports nothing: the
            // panel, and the spinner with it, belong to the newer one.
            if is_current() {
                on_done(listing);
            }
        });
    });
}

/// Re-reads the directory into the panel's model, without leaving the current thread.
///
/// Used for the very first load only, and only of a folder on this machine's disks, where the
/// window is not up yet and the panels must hold their contents before focus is given to one of
/// them: `grab_focus` on an empty list model leaves no focused row. What a server has is not
/// waited for here ([`FilePanel::initialize`](super::FilePanel::initialize)).
///
/// What is far away in the folder it waits for no longer than a moment ([`FAR_ENTRIES_WAIT`]):
/// with a server mounted in the home folder that said nothing the window never came up.
///
/// Says whether the files whose names say nothing may be opened to tell their type, and gives
/// what has not answered.
pub(super) fn refresh_directory_blocking(
    store: &gio::ListStore,
    path: &Path,
    show_hidden: bool,
    order: SortOrder,
) -> (bool, Vec<Unanswered>) {
    let mut listing = read_listing(path, show_hidden, order, &gio::Cancellable::new());
    let (sniff, unanswered) = (listing.sniff, std::mem::take(&mut listing.unanswered));
    apply_listing(store, listing);
    (sniff, unanswered)
}

/// Turns a listing into list items. Main thread only — these are GObjects.
pub(super) fn apply_listing(store: &gio::ListStore, listing: DirectoryListing) {
    let mut entries: Vec<FileEntry> = Vec::with_capacity(listing.entries.len() + 1);

    // At the root there is nowhere to go up to
    if let Some(parent) = listing.parent {
        entries.push(FileEntry::parent_link(&parent));
    }

    entries.extend(listing.entries.into_iter().map(FileEntry::from_data));

    store.splice(0, store.n_items(), &entries);
}

/// The directory's contents: directories first, then files, both in `order`.
///
/// The ".." row does not come from `Path::parent` but from [`crate::archive::parent_of`]:
/// at the top of a mounted archive the real parent is the gvfs mount directory, which
/// lists every mount in the session and is not where the user came from.
pub(super) fn read_listing(
    path: &Path,
    show_hidden: bool,
    order: SortOrder,
    cancellable: &gio::Cancellable,
) -> DirectoryListing {
    // A share is read through gvfs, everything else through the filesystem. See
    // `read_remote_entries` for what that is worth — on a server, a great deal.
    //
    // The cancellable reaches the remote reader and the wastebasket's, which is where the
    // waiting is: a local `read_dir` is one syscall, while a listing over sftp is a
    // round trip that a dead server never answers, and the wastebasket's is gvfsd-trash's.
    let mut unanswered = Vec::new();
    let (mut entries, error, sniff, denied) = if crate::trash::is_top(path) {
        match read_trash_entries(show_hidden, cancellable) {
            Ok(entries) => (entries, None, true, false),
            Err(error) => (Vec::new(), Some(error), false, false),
        }
    } else if crate::remote::is_remote(path) {
        let (entries, error) = read_remote_entries(path, show_hidden, cancellable);
        // So that the path entry can name the folders on the way by their titles. Not as
        // the administrator: the names there are this machine's, and their own titles.
        if error.is_none() && !crate::admin::is_admin(path) {
            crate::remote::complete_titles(path, cancellable);
        }
        (entries, error, false, false)
    } else {
        let far = crate::gfile::is_far(path);
        let (mut entries, error, denied) =
            read_mounted_entries(path, show_hidden, far, cancellable);
        unanswered = ask_far_entries(std::mem::take(&mut entries.far), &mut entries.read);
        (entries.read, error, !far, denied)
    };

    // In the order the panel will show them, so that the model's own sort — a TimSort,
    // on the main thread — finds runs already in place. Measured on 10 000 files: the
    // listing landed in ~90 ms sorted here, in ~180 ms not.
    entries.sort_by(|a, b| {
        sorting::group(false, a.is_dir)
            .cmp(&sorting::group(false, b.is_dir))
            .then_with(|| sorting::compare(order, a, b))
    });

    let parent = crate::remote::parent_of(path);
    DirectoryListing { entries, parent, error, sniff, denied, unanswered }
}

/// What a folder of the system's has in it.
#[derive(Debug, Default)]
struct Entries {
    read: Vec<EntryData>,
    /// Those that are far away, not asked about: each by its name, with the mount point of the
    /// place that would answer.
    far: Vec<(PathBuf, EntryData)>,
}

/// Asks about the entries in `far` and puts them into `read`, those not heard of in time by
/// their names: these come back.
fn ask_far_entries(far: Vec<(PathBuf, EntryData)>, read: &mut Vec<EntryData>) -> Vec<Unanswered> {
    let mut places: HashMap<PathBuf, Vec<EntryData>> = HashMap::new();
    for (point, entry) in far {
        places.entry(point).or_default().push(entry);
    }
    // All of them first, and then the waiting: one silent place takes no time from the others.
    let asked: Vec<_> = places
        .into_iter()
        .map(|(point, by_name)| {
            let entries = by_name.clone();
            (crate::in_turn::ask(&point, move || far_entries(entries)), by_name)
        })
        .collect();
    let mut unanswered = Vec::new();
    for (asked, by_name) in asked {
        match asked.wait(FAR_ENTRIES_WAIT) {
            Some(entries) => read.extend(entries),
            None => {
                let paths = by_name.iter().map(|entry| entry.path.clone()).collect();
                read.extend(by_name);
                unanswered.push(Unanswered { paths, asked });
            }
        }
    }
    unanswered
}

/// What the entries known by their names are, asked one by one of the place they lead to: on its
/// own thread. One that is gone is left out.
fn far_entries(by_name: Vec<EntryData>) -> Vec<EntryData> {
    let ask = |entry: EntryData| match read_far_entry(&entry.path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(entry),
        Ok(entry) => Some(entry),
    };
    by_name.into_iter().filter_map(ask).collect()
}

/// The names in a folder the system has mounted, no more than `count` of them, each with whether
/// it is a folder or a link to one: what completing a path needs. Blocking, until `cancellable`
/// is cancelled.
///
/// Nothing far away is asked about: a server's mount point is a folder, and so is a link to what
/// is on one, as in the list while it is silent ([`far_entry_by_name`]). GIO looked at each entry,
/// in one of the ten threads it has for all it does by itself: with a silent server in the folder
/// every letter typed cost one of them.
pub(super) fn names_in(
    path: &Path,
    count: usize,
    cancellable: &gio::Cancellable,
) -> std::io::Result<Vec<(OsString, bool)>> {
    let far = crate::gfile::is_far(path);
    let points = if far { Vec::new() } else { crate::mounts::far_in(path) };
    let folder = path.to_path_buf();
    crate::gfile::reach(far, cancellable, move |cancellable| {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&folder)?.take(count) {
            if cancellable.is_cancelled() {
                break;
            }
            let entry = entry?;
            let is_dir = (!far && far_point_of(&entry, &points).is_some())
                || match entry.file_type() {
                    Ok(kind) if kind.is_symlink() => entry.path().is_dir(),
                    Ok(kind) => kind.is_dir(),
                    Err(_) => false,
                };
            names.push((entry.file_name(), is_dir));
        }
        Ok(names)
    })
}

/// Asks the far away place that has it about the entry at `path`: on that place's own thread
/// ([`crate::in_turn`]).
pub(super) fn read_far_entry(path: &Path) -> std::io::Result<EntryData> {
    #[cfg(test)]
    crate::mounts::pretended::answers(path);
    read_entry_at(path, &mut Owners::default())
}

/// Of an entry of a folder of this machine's that is far away: the mount point of the place that
/// has it, and whether it is a link there. `points` are the mount points in the folder
/// ([`crate::mounts::far_in`]).
pub(super) fn far_point_of(
    entry: &std::fs::DirEntry,
    points: &[OsString],
) -> Option<(PathBuf, bool)> {
    if points.contains(&entry.file_name()) {
        return Some((crate::mounts::far_point(&entry.path(), false)?, false));
    }
    // Asked only of the others: where a folder's own list keeps no kinds it is a `stat`.
    entry.file_type().is_ok_and(|kind| kind.is_symlink()).then_some(())?;
    Some((crate::mounts::far_point(&entry.path(), true)?, true))
}

/// The row of an entry that is far away and has not answered. A mount point is a folder, and so
/// is a link as far as anybody knows: Enter goes there, which is what tells more, off the main
/// thread and able to be called off.
pub(super) fn far_entry_by_name(path: PathBuf, is_link: bool) -> EntryData {
    EntryData { is_dir: true, is_symlink: is_link, ..entry_by_name(path, None) }
}

/// What the wastebasket holds, as gvfsd-trash lists it ([`crate::trash::list`]): each item
/// by the name it had, with where it was and when it went in, its columns read from its
/// file as any file's are. A hidden item is by the name it had. Without gvfs there is
/// nothing to list, and the error says so.
///
/// The listing is gvfsd-trash's answer, and a daemon that does not give it held a thread
/// of the shared pool for every visit: `cancellable` is the panel's read's, called off by
/// the next one. Called off, it is nothing, and no failure to tell of.
fn read_trash_entries(
    show_hidden: bool,
    cancellable: &gio::Cancellable,
) -> Result<Vec<EntryData>, String> {
    let items = match crate::trash::list(cancellable) {
        Ok(items) => items,
        Err(error) if crate::gfile::is_cancelled(&error) => return Ok(Vec::new()),
        Err(error) => return Err(tr!("The wastebasket cannot be read: {}", error)),
    };
    let mut owners = Owners::default();
    let mut entries = Vec::new();
    for item in items {
        // A link to a server's is thrown away as a link: what it led to is not asked about.
        let is_link = item.path.is_symlink();
        let mut entry = if is_link && crate::mounts::is_far(&item.path) {
            far_entry_by_name(item.path.clone(), is_link)
        } else {
            match read_entry_at(&item.path, &mut owners) {
                Ok(entry) => entry,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => entry_by_name(item.path.clone(), None),
            }
        };
        if let Some((original, deleted)) = item.origin {
            if let Some(name) = original.file_name() {
                entry.name = name.to_string_lossy().into_owned();
                entry.sort_key = sorting::SortKey::of(&entry.name);
            }
            entry.details.original = Some(original);
            entry.details.deleted = Some(deleted);
        }
        if show_hidden || !entry.name.starts_with('.') {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// Reads a directory the system has mounted: the entries, why there are none if there are none,
/// and whether that is for want of permission.
///
/// A `far` one — NFS, sshfs, rclone — is read so that it can be let go ([`crate::aside`]): it
/// may never answer, and held a thread of the shared pool for every visit. Called off, it is
/// nothing, and no failure to tell of. What is far away in a folder that is not comes back
/// unasked ([`Entries::far`]).
fn read_mounted_entries(
    path: &Path,
    show_hidden: bool,
    far: bool,
    cancellable: &gio::Cancellable,
) -> (Entries, Option<String>, bool) {
    let folder = path.to_path_buf();
    let points = (!far).then(|| crate::mounts::far_in(path));
    let read = crate::gfile::reach(far, cancellable, move |cancellable| {
        crate::mounts::test_server_answers(&folder);
        let listed = std::fs::read_dir(&folder)?;
        Ok(read_local_entries(listed, points.as_deref(), show_hidden, cancellable))
    });
    match read {
        Ok(Ok(entries)) => (entries, None, false),
        // As on a server ([`remote_entries`]): what came before the error is not the folder.
        Ok(Err(error)) => {
            warn!(path = %path.display(), %error, "The listing stopped short");
            (Entries::default(), Some(tr!("Could not read the whole folder: {}", error)), false)
        }
        Err(error) if crate::gfile::is_cancelled(&error) => (Entries::default(), None, false),
        Err(error) => {
            warn!(path = %path.display(), %error, "Failed to read directory contents");
            let denied = error.kind() == std::io::ErrorKind::PermissionDenied;
            (Entries::default(), Some(tr!("Could not open the folder: {}", error)), denied)
        }
    }
}

/// The entries `listed` gives, or the error it stopped at: a disk that failed halfway used to
/// show half the folder as the whole of it.
///
/// An entry nothing can be asked about is a row all the same, by its name and kind and with
/// empty columns: a folder that may be listed and not entered (`r--`) looked like an empty
/// one. Only what has gone since it was listed is left out.
///
/// `points` are the far mount points in the folder; `None` for a folder that is far away itself,
/// with all that is in it.
fn read_local_entries(
    listed: impl IntoIterator<Item = std::io::Result<std::fs::DirEntry>>,
    points: Option<&[OsString]>,
    show_hidden: bool,
    cancellable: &gio::Cancellable,
) -> std::io::Result<Entries> {
    let mut entries = Entries::default();
    let mut owners = Owners::default();
    for dir_entry in listed {
        // Nobody waits for the rest: each entry is a call or two more.
        if cancellable.is_cancelled() {
            break;
        }
        let dir_entry = dir_entry?;
        if !show_hidden && utils::is_hidden_file(&dir_entry.path()) {
            continue;
        }
        if let Some((point, is_link)) = points.and_then(|points| far_point_of(&dir_entry, points)) {
            entries.far.push((point, far_entry_by_name(dir_entry.path(), is_link)));
            continue;
        }
        match read_entry(&dir_entry, &mut owners) {
            Ok(entry) => entries.read.push(entry),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                debug!(path = %dir_entry.path().display(), %error, "Only the name is known");
                entries.read.push(entry_by_name(dir_entry.path(), dir_entry.file_type().ok()));
            }
        }
    }

    Ok(entries)
}

/// The row of an entry that would tell nothing of itself: its name, and its kind as the
/// folder's own list has it, which on most filesystems takes no question about the entry.
fn entry_by_name(path: PathBuf, kind: Option<std::fs::FileType>) -> EntryData {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    EntryData {
        sort_key: sorting::SortKey::of(&name),
        name,
        path,
        is_dir: kind.is_some_and(|kind| kind.is_dir()),
        is_symlink: kind.is_some_and(|kind| kind.is_symlink()),
        is_broken: false,
        details: Details::default(),
    }
}

/// Everything one enumeration has to bring back, so that no entry needs a query of its
/// own — which is the whole point of doing it this way. The columns' share costs no round
/// trip either: SFTP's readdir carries the attributes, and a backend that keeps no modes
/// or owners simply leaves them out.
pub(super) const REMOTE_ATTRIBUTES: &str = "standard::name,standard::display-name,standard::type,\
     standard::is-symlink,standard::size,standard::content-type,time::modified,\
     time::access,time::created,unix::mode,unix::uid,unix::gid,owner::user,owner::group";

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
    cancellable: &gio::Cancellable,
) -> (Vec<EntryData>, Option<String>) {
    // `for_path` maps the FUSE path back to its `sftp://` URI, so the enumeration goes
    // straight to gvfs. Cheap: 4.4 µs, measured. An administrator's place has no FUSE path,
    // and `gfile` makes its `admin://` file instead.
    let listing = match crate::gfile::listing(
        &crate::gfile::file(path),
        REMOTE_ATTRIBUTES,
        gio::FileQueryInfoFlags::NONE,
        cancellable,
    ) {
        Ok(listing) => listing,
        Err(error) => {
            // A read the panel has walked away from is not a failure to report: the
            // listing is simply no longer wanted, and the thread is what was being
            // freed. Anything else is worth saying out loud.
            if error.matches(gio::IOErrorEnum::Cancelled) {
                debug!(path = %path.display(), "The listing was cancelled");
                return (Vec::new(), None);
            }
            warn!(path = %path.display(), %error, "Failed to list the directory on the server");
            return (Vec::new(), Some(tr!("Could not open the folder: {}", error)));
        }
    };

    // An archive's `..`, or anything else no file could be called, is not listed: the
    // listing passes it over and the log says so. Shown, it was a second ".." row, and Enter
    // on it led to gvfs's own folder of every mount.
    let read = remote_entries(path, listing, show_hidden);
    // True of what was read, whether or not the rest could be.
    if !crate::admin::is_admin(path) {
        crate::remote::learn_titles(read.titles);
    }
    (read.entries, read.error)
}

/// What a listing on a server gave: see [`remote_entries`].
struct RemoteRead {
    entries: Vec<EntryData>,
    /// The entries whose title is not their name, by path (Google Drive's).
    titles: Vec<(PathBuf, String)>,
    /// Why the listing stopped short of its end, when it did.
    error: Option<String>,
}

/// The entries of `path` a listing on a server gives, each entry's read as the listing
/// hands it on. The first error ends the listing, and what came before it is not the
/// folder: it comes back as an error and no entries, as a folder that would not open
/// does — the panel stays where it was, or keeps the rows it had. It used to be passed
/// over, and a connection lost halfway showed half the folder as the whole of it. A
/// cancelled listing comes back with neither: nobody is waiting for it.
fn remote_entries(
    path: &Path,
    infos: impl IntoIterator<Item = Result<gio::FileInfo, glib::Error>>,
    show_hidden: bool,
) -> RemoteRead {
    let mut entries = Vec::new();
    let mut titles = Vec::new();
    for info in infos {
        let info = match info {
            Ok(info) => info,
            // The cancellable reaches each entry's read, not only the first answer — and a
            // cancelled read gives the same error again every time, so nothing more is
            // asked after one.
            Err(error) if error.matches(gio::IOErrorEnum::Cancelled) => {
                debug!(path = %path.display(), "The listing was cancelled");
                return RemoteRead { entries: Vec::new(), titles, error: None };
            }
            Err(error) => {
                warn!(path = %path.display(), %error, read = entries.len(), "The listing on the server stopped short");
                let error = Some(tr!("Could not read the whole folder: {}", error));
                return RemoteRead { entries: Vec::new(), titles, error };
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

        entries.push(entry_from_info(entry_path, &info));
    }
    RemoteRead { entries, titles, error: None }
}

/// One path's entry, as a row of the list would hold it: what the properties window has
/// for the folder a panel stands in, which no row stands for.
///
/// Through GIO whatever the path, a link followed — the same attributes as a listing on a
/// server, which locally GIO fills in from `lstat` and the passwd database. Blocking.
pub(crate) fn entry_of(path: &Path, cancellable: &gio::Cancellable) -> std::io::Result<EntryData> {
    let info = crate::gfile::info(path, true, REMOTE_ATTRIBUTES, cancellable)?;
    Ok(entry_from_info(path.to_path_buf(), &info))
}

/// The row for what GIO says of the entry at `path`, a link followed: one that is still a
/// link after following leads nowhere. Named by its display name — on Google Drive the
/// title, the path ending in an id.
pub(super) fn entry_from_info(path: PathBuf, info: &gio::FileInfo) -> EntryData {
    let display_name = info.display_name().to_string();
    let file_type = info.file_type();
    let is_broken = file_type == gio::FileType::SymbolicLink;
    let is_dir = file_type == gio::FileType::Directory;
    let details = remote_details(info, &display_name, is_dir, is_broken);
    EntryData {
        sort_key: sorting::SortKey::of(&display_name),
        name: display_name,
        path,
        is_dir,
        is_symlink: info.is_symlink() || is_broken,
        is_broken,
        details,
    }
}

/// What the columns show of an entry on a server, as far as the backend says.
///
/// Each attribute is asked after first: GLib 2.76 and later complain out loud when a
/// getter is called for one the info does not hold, and which ones a backend fills in
/// varies — WebDAV has no modes, Drive no owners.
fn remote_details(info: &gio::FileInfo, name: &str, is_dir: bool, is_broken: bool) -> Details {
    let has = |attribute: &str| info.has_attribute(attribute);
    let time = |attribute: &str| has(attribute).then(|| info.attribute_uint64(attribute) as i64);
    let named = |name_attribute: &str, id_attribute: &str| {
        if has(name_attribute) {
            info.attribute_string(name_attribute).map(String::from)
        } else {
            has(id_attribute).then(|| info.attribute_uint32(id_attribute).to_string())
        }
    };
    let file = !is_dir && !is_broken;

    Details {
        size: (file && has("standard::size")).then(|| info.size() as u64),
        modified: time("time::modified"),
        accessed: time("time::access"),
        created: time("time::created"),
        mode: has("unix::mode").then(|| info.attribute_uint32("unix::mode")),
        owner: named("owner::user", "unix::uid"),
        group: named("owner::group", "unix::gid"),
        content_type: if !file {
            None
        } else if has("standard::content-type") {
            info.content_type().map(String::from)
        } else {
            guess_content_type(name)
        },
        ..Details::default()
    }
}

/// Everything about one entry that the list needs.
///
/// Broken symbolic links reach the list like everything else: the type comes from
/// `DirEntry::metadata()`, which is an lstat and does not follow the link. The target
/// is resolved separately and only for a link; failure means the link is broken, not
/// that the entry should be dropped. This used to be `path.metadata()?`, and such
/// entries silently vanished from the panel.
///
/// The same lstat answers the columns. On a filesystem whose `readdir` gives no types —
/// FUSE, so an archive — `file_type()` would have made it anyway.
pub(super) fn read_entry(
    entry: &std::fs::DirEntry,
    owners: &mut Owners,
) -> std::io::Result<EntryData> {
    let metadata = entry.metadata()?;
    let name = entry.file_name().to_string_lossy().to_string();
    entry_from(entry.path(), name, metadata, owners)
}

/// [`read_entry`] for a path rather than a directory's entry.
fn read_entry_at(path: &Path, owners: &mut Owners) -> std::io::Result<EntryData> {
    let metadata = std::fs::symlink_metadata(path)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    entry_from(path.to_path_buf(), name, metadata, owners)
}

/// An entry from what one `lstat` said of `path`.
fn entry_from(
    path: PathBuf,
    name: String,
    metadata: std::fs::Metadata,
    owners: &mut Owners,
) -> std::io::Result<EntryData> {
    let is_symlink = metadata.file_type().is_symlink();

    // What a link points at is what its row stands for, columns included.
    let (is_dir, is_broken, shown) = if is_symlink {
        match path.metadata() {
            Ok(target) => (target.is_dir(), false, target),
            Err(_) => (false, true, metadata),
        }
    } else {
        (metadata.is_dir(), false, metadata)
    };
    let details = local_details(&name, &shown, is_dir, is_broken, owners);

    Ok(EntryData {
        sort_key: sorting::SortKey::of(&name),
        name,
        path,
        is_dir,
        is_symlink,
        is_broken,
        details,
    })
}

/// What the columns show of an entry on this machine.
fn local_details(
    name: &str,
    metadata: &std::fs::Metadata,
    is_dir: bool,
    is_broken: bool,
    owners: &mut Owners,
) -> Details {
    use std::os::unix::fs::MetadataExt;

    let file = !is_dir && !is_broken;
    Details {
        size: file.then_some(metadata.len()),
        modified: Some(metadata.mtime()),
        accessed: Some(metadata.atime()),
        // The birth time, through statx; not every filesystem keeps one.
        created: metadata
            .created()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| since.as_secs() as i64),
        mode: Some(metadata.mode()),
        owner: Some(owners.user(metadata.uid())),
        group: Some(owners.group(metadata.gid())),
        content_type: if file { guess_content_type(name) } else { None },
        ..Details::default()
    }
}

/// The MIME type a name suggests, if any does. The contents are not read here: a file
/// whose name says nothing is opened later, by [`sniff_types_async`], where that is cheap.
///
/// GIO's "uncertain" flag is no guide. It is set whenever more than one type claims the
/// name — `*.json`, `*.png` and `*.crt` all have two — and the type given is still the
/// likeliest, as Nautilus shows it before it has read the file. What says that nothing
/// claims the name (`aruba.cfg`, a name with no extension) is the fallback type.
///
/// No data, not an empty buffer: GIO takes no bytes at all for a file of none, and answers
/// `application/x-zerosize` whatever the name.
fn guess_content_type(name: &str) -> Option<String> {
    let (content_type, _) = gio::content_type_guess(Some(name), None);
    (content_type != "application/octet-stream").then(|| content_type.to_string())
}

/// How much of a file is read to tell its type: GIO's own amount, when it sniffs a file it
/// was asked the content type of.
const SNIFF_SIZE: u64 = 4096;

/// Finds out, from their first bytes, the types of `files` — `(path, name)` — on a worker,
/// and hands what it found to `on_done` on the main thread.
///
/// Apart from the listing, and after it, because that is where the time goes: not in the
/// reading (~3.5 µs a file) but in GIO's matching of the bytes against every type's
/// magic — ~40 µs for a short text file, ~170 µs for an executable. `/usr/bin`, 3500 files
/// with no extension, took 0.6 s, against a few milliseconds without; as a second pass its
/// listing is on screen at once and the types fill in. A newer read cancels `cancellable`,
/// and the rest is left unread. `on_done` is called on the main thread, and only if nothing
/// cancelled the work.
pub(super) fn sniff_types_async<F>(
    files: Vec<(PathBuf, String)>,
    cancellable: gio::Cancellable,
    on_done: F,
) where
    F: FnOnce(Vec<(PathBuf, String)>) + Send + 'static,
{
    crate::thread_pool::spawn(move || {
        let found = sniff_types(files, &cancellable);
        glib::idle_add_once(move || {
            if !cancellable.is_cancelled() {
                on_done(found);
            }
        });
    });
}

/// The types of those of `files` that can be told. What a link leads to on a server is not
/// opened, as no file of a folder there is ([`DirectoryListing::sniff`]).
fn sniff_types(
    files: Vec<(PathBuf, String)>,
    cancellable: &gio::Cancellable,
) -> Vec<(PathBuf, String)> {
    files
        .into_iter()
        .take_while(|_| !cancellable.is_cancelled())
        .filter(|(path, _)| !crate::mounts::is_far(path))
        .filter_map(|(path, name)| {
            let content_type = sniff_content_type(&name, &path)?;
            Some((path, content_type))
        })
        .collect()
}

/// The type of a file whose name says nothing, from its first bytes: magic numbers, or
/// whether it reads as text — `aruba.cfg` is `text/plain`, an ELF binary with no
/// extension an executable, and what is neither `application/octet-stream`.
///
/// Opened with `O_NOATIME` where the file is ours, so that looking does not change the
/// "Accessed" column; the kernel refuses the flag on anyone else's file, which is then
/// opened as usual.
fn sniff_content_type(name: &str, path: &Path) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOATIME)
        .open(path)
        .or_else(|_| std::fs::File::open(path))
        .ok()?;
    let mut start = Vec::with_capacity(SNIFF_SIZE as usize);
    file.take(SNIFF_SIZE).read_to_end(&mut start).ok()?;
    // Emptied since it was measured: an empty buffer reads as `application/x-zerosize`.
    if start.is_empty() {
        return None;
    }
    let (content_type, _) = gio::content_type_guess(Some(name), Some(start.as_slice()));
    Some(content_type.to_string())
}

/// The names of users and groups, each looked up once per listing: a directory is
/// usually one owner's from top to bottom.
#[derive(Default)]
pub(super) struct Owners {
    users: HashMap<u32, String>,
    groups: HashMap<u32, String>,
}

impl Owners {
    /// The user's name, or their number where the system has no name for it — files from
    /// another machine, on a stick — as `ls` shows it.
    fn user(&mut self, uid: u32) -> String {
        self.users
            .entry(uid)
            .or_insert_with(|| user_name(uid).unwrap_or_else(|| uid.to_string()))
            .clone()
    }

    fn group(&mut self, gid: u32) -> String {
        self.groups
            .entry(gid)
            .or_insert_with(|| group_name(gid).unwrap_or_else(|| gid.to_string()))
            .clone()
    }
}

fn user_name(uid: u32) -> Option<String> {
    lookup_name(|buffer, result: &mut *mut libc::passwd, entry: &mut libc::passwd| {
        // SAFETY: every pointer is to a live local of the right type and size.
        let code =
            unsafe { libc::getpwuid_r(uid, entry, buffer.as_mut_ptr(), buffer.len(), result) };
        (code, entry.pw_name)
    })
}

fn group_name(gid: u32) -> Option<String> {
    lookup_name(|buffer, result: &mut *mut libc::group, entry: &mut libc::group| {
        // SAFETY: as above.
        let code =
            unsafe { libc::getgrgid_r(gid, entry, buffer.as_mut_ptr(), buffer.len(), result) };
        (code, entry.gr_name)
    })
}

/// Runs a reentrant `get*_r` lookup, growing its buffer while it answers `ERANGE`.
fn lookup_name<T>(
    call: impl Fn(&mut Vec<libc::c_char>, &mut *mut T, &mut T) -> (libc::c_int, *mut libc::c_char),
) -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 1024];
    loop {
        // SAFETY: a passwd and a group are plain C structs; all zeroes is a valid value.
        let mut entry: T = unsafe { std::mem::zeroed() };
        let mut result: *mut T = std::ptr::null_mut();
        let (code, name) = call(&mut buffer, &mut result, &mut entry);
        if code == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if code != 0 || result.is_null() || name.is_null() {
            return None;
        }
        // SAFETY: on success the name points into `buffer`, NUL-terminated.
        let name = unsafe { std::ffi::CStr::from_ptr(name) };
        return Some(name.to_string_lossy().into_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The listing as the panel reads it by default: hidden files left out, by name.
    fn read(path: &Path) -> DirectoryListing {
        read_listing(path, false, SortOrder::default(), &crate::gfile::never())
    }

    fn names(listing: &DirectoryListing) -> Vec<String> {
        listing.entries.iter().map(|e| e.name.clone()).collect()
    }

    #[test]
    fn directories_come_before_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        std::fs::create_dir(tmp.path().join("zzz")).unwrap();

        let listing = read(tmp.path());
        assert_eq!(names(&listing), vec!["zzz", "a.txt"]);
    }

    #[test]
    fn sorting_ignores_case() {
        let tmp = tempfile::TempDir::new().unwrap();
        for name in ["b.txt", "A.txt", "c.txt"] {
            std::fs::write(tmp.path().join(name), b"x").unwrap();
        }

        let listing = read(tmp.path());
        assert_eq!(names(&listing), vec!["A.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn hidden_files_are_left_out_unless_asked_for() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("visible.txt"), b"x").unwrap();
        std::fs::write(tmp.path().join(".hidden"), b"x").unwrap();

        assert_eq!(names(&read(tmp.path())), vec!["visible.txt"]);
        assert_eq!(
            names(&read_listing(tmp.path(), true, SortOrder::default(), &crate::gfile::never())),
            vec![".hidden", "visible.txt"]
        );
    }

    /// A link with no target must still be listed, and marked as broken.
    #[cfg(unix)]
    #[test]
    fn a_broken_link_is_listed_and_flagged() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::os::unix::fs::symlink("/nonexistent_target_12345", tmp.path().join("broken")).unwrap();

        let listing = read(tmp.path());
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

        let listing = read(tmp.path());
        assert_eq!(names(&listing), vec!["real", "zlink", "a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_is_not_a_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"hi").unwrap();
        std::os::unix::fs::symlink("a.txt", tmp.path().join("file.link")).unwrap();

        let listing = read(tmp.path());
        let link = listing.entries.iter().find(|e| e.name == "file.link").unwrap();
        assert!(link.is_symlink);
        assert!(!link.is_broken);
        assert!(!link.is_dir);
    }

    #[test]
    fn a_plain_file_carries_no_flags() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"hi").unwrap();

        let listing = read(tmp.path());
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
        let listing = read(Path::new("/nonexistent_directory_12345"));
        assert!(listing.entries.is_empty());
        assert!(listing.error.is_some(), "the reason was dropped");
    }

    #[test]
    fn a_readable_directory_carries_no_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();

        let listing = read(tmp.path());
        assert!(listing.error.is_none());
    }

    /// A folder of rclone's or NFS's is listed as any other, but its files are not opened to tell
    /// their types; and a listing called off has nothing to say, not that it failed.
    #[test]
    fn a_far_directory_is_listed_and_can_be_called_off() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "a").unwrap();
        std::fs::create_dir(tmp.path().join("folder")).unwrap();
        let near = read(tmp.path());
        let _far = crate::mounts::pretended::mounted_at(tmp.path());

        let far = read(tmp.path());
        assert_eq!(far.entries, near.entries);
        assert!(near.sniff && !far.sniff);
        assert!(read(&tmp.path().join("nowhere")).error.is_some());

        let cancelled = gio::Cancellable::new();
        cancelled.cancel();
        let called_off = read_listing(tmp.path(), false, SortOrder::default(), &cancelled);
        assert!(called_off.entries.is_empty() && called_off.error.is_none());
    }

    /// A home folder with a server mounted in it, and links to what is on it.
    fn home_with_a_server(folder: &Path) -> PathBuf {
        for made in ["home/plain", "home/server/deep"] {
            std::fs::create_dir_all(folder.join(made)).unwrap();
        }
        let home = folder.join("home");
        std::fs::write(home.join("a.txt"), "a").unwrap();
        std::fs::write(home.join("server/notes"), "text").unwrap();
        for (to, link) in [("server/deep", "to-folder"), ("server/notes", "to-file")] {
            std::os::unix::fs::symlink(to, home.join(link)).unwrap();
        }
        home
    }

    /// What is far away in a near folder is asked of its server, and is what it would be there
    /// or here.
    #[test]
    fn a_server_mounted_in_a_folder_is_a_row_as_any_other() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = home_with_a_server(tmp.path());
        let near = read(&home);
        let _far = crate::mounts::pretended::mounted_at(&home.join("server"));
        let far = read(&home);
        assert_eq!(far.entries, near.entries);
        assert!(far.unanswered.is_empty() && far.sniff);
        assert_eq!(names(&far), ["plain", "server", "to-folder", "a.txt", "to-file"]);
    }

    /// `~/work` on a server that says nothing: the folder is there all the same, a moment later,
    /// and what is on the server by its name. Read again, it does not wait the moment again; and
    /// the answer, once there is one, comes after all.
    #[test]
    fn a_silent_server_in_a_folder_does_not_hold_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = home_with_a_server(tmp.path());
        let silent = crate::mounts::pretended::silent_at(&home.join("server"));

        let first = read(&home);
        assert!(first.error.is_none());
        assert_eq!(names(&first), ["plain", "server", "to-file", "to-folder", "a.txt"]);
        let row = |listing: &DirectoryListing, name: &str| {
            listing.entries.iter().find(|entry| entry.name == name).unwrap().clone()
        };
        for name in ["server", "to-file", "to-folder"] {
            let entry = row(&first, name);
            assert!(entry.is_dir && !entry.is_broken, "{name}");
            assert_eq!(entry.is_symlink, name != "server", "{name}");
            assert_eq!(entry.details, Details::default(), "{name}");
        }
        assert!(row(&first, "a.txt").details.size.is_some());

        let began = std::time::Instant::now();
        let mut again = read(&home);
        assert!(began.elapsed() < FAR_ENTRIES_WAIT, "{:?}", began.elapsed());
        assert_eq!(again.entries, first.entries);
        // What was known of them before stays; of the others nothing is asked.
        again.keep_known(|path| {
            let known = |entry: EntryData| EntryData { is_dir: false, ..entry };
            Some(known(first.entries.iter().find(|entry| entry.path == path)?.clone()))
        });
        assert!(!row(&again, "to-file").is_dir && row(&again, "plain").is_dir);

        let (sender, answers) = std::sync::mpsc::channel();
        assert_eq!(again.unanswered.len(), 1);
        again.unanswered[0].asked.later(move |entries| sender.send(entries).unwrap());
        drop(silent);
        let answered = answers.recv_timeout(Duration::from_secs(10)).unwrap();
        let near = read(&home);
        assert_eq!(answered.len(), 3);
        assert!(answered.iter().all(|entry| near.entries.contains(entry)), "{answered:?}");
    }

    /// Completing a path asks nothing of the server, silent or not.
    #[test]
    fn the_names_in_a_folder_take_no_question_to_a_server() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = home_with_a_server(tmp.path());
        std::os::unix::fs::symlink("plain", home.join("to-plain")).unwrap();
        std::os::unix::fs::symlink("nowhere", home.join("broken")).unwrap();
        let folders = |home: &Path| {
            let mut names = names_in(home, 100, &crate::gfile::never()).unwrap();
            names.sort();
            names.retain(|(_, is_dir)| *is_dir);
            names.into_iter().map(|(name, _)| name).collect::<Vec<_>>()
        };
        assert_eq!(folders(&home), ["plain", "server", "to-folder", "to-plain"]);
        let _silent = crate::mounts::pretended::silent_at(&home.join("server"));
        assert_eq!(folders(&home), ["plain", "server", "to-file", "to-folder", "to-plain"]);
        assert_eq!(names_in(&home, 2, &crate::gfile::never()).unwrap().len(), 2);
        assert!(names_in(&home.join("a.txt"), 2, &crate::gfile::never()).is_err());
    }

    /// A file on a server is not opened to tell its type, whatever folder has a link to it.
    #[test]
    fn a_link_to_a_servers_file_is_not_opened() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = home_with_a_server(tmp.path());
        std::fs::write(home.join("here"), "text").unwrap();
        let files = ["here", "to-file"].map(|name| (home.join(name), name.to_owned()));
        let told = || sniff_types(files.to_vec(), &crate::gfile::never()).len();
        assert_eq!(told(), 2);
        let _far = crate::mounts::pretended::mounted_at(&home.join("server"));
        assert_eq!(told(), 1);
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

        let listing = read(&locked);
        // Restore before asserting, so a failure still leaves a removable directory.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(listing.entries.is_empty());
        assert!(listing.error.is_some(), "an unreadable folder looked like an empty one");
    }

    /// A folder that may be listed and not entered: every name in it is a row, a folder as a
    /// folder, with nothing in the columns. It looked like an empty one, and nothing was said.
    #[test]
    fn a_directory_that_may_only_be_listed_shows_its_names() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let listed = tmp.path().join("listed");
        std::fs::create_dir_all(listed.join("folder")).unwrap();
        std::fs::write(listed.join("a.txt"), b"a").unwrap();
        std::fs::write(listed.join(".hidden"), b"a").unwrap();
        std::fs::set_permissions(&listed, std::fs::Permissions::from_mode(0o444)).unwrap();

        let listing = read(&listed);
        std::fs::set_permissions(&listed, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(listing.error, None);
        assert_eq!(listing.entries.len(), 2);
        let (folder, file) = (entry(&listing, "folder"), entry(&listing, "a.txt"));
        assert!(folder.is_dir && !file.is_dir && !file.is_broken);
        assert_eq!(file.details, Details::default());
    }

    /// A disk that fails halfway: what came before is not the folder, and is not shown as it.
    #[test]
    fn a_listing_that_stops_short_is_an_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        let failed = Err(std::io::Error::from_raw_os_error(libc::EIO));
        let listed = std::fs::read_dir(tmp.path()).unwrap().chain([failed]);

        let read = read_local_entries(listed, None, true, &gio::Cancellable::new());
        assert_eq!(read.unwrap_err().raw_os_error(), Some(libc::EIO));
    }

    fn entry<'a>(listing: &'a DirectoryListing, name: &str) -> &'a EntryData {
        listing.entries.iter().find(|e| e.name == name).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_file_comes_with_what_the_columns_show() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("notes.txt");
        std::fs::write(&file, b"twelve bytes").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(mtime).unwrap();

        let listing = read(tmp.path());
        let details = &entry(&listing, "notes.txt").details;
        assert_eq!(details.size, Some(12));
        assert_eq!(details.modified, Some(1_700_000_000));
        assert!(details.accessed.is_some());
        assert_eq!(details.mode.map(|mode| mode & 0o7777), Some(0o640));
        assert_eq!(details.mode.map(|mode| mode & libc::S_IFMT), Some(libc::S_IFREG));
        // SAFETY: getuid cannot fail and touches nothing.
        let me = user_name(unsafe { libc::getuid() });
        assert!(me.is_some());
        assert_eq!(details.owner, me);
        assert!(details.group.is_some());
        assert_eq!(details.content_type.as_deref(), Some("text/plain"));
    }

    #[test]
    fn a_folder_has_no_size_and_no_type() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("sub")).unwrap();

        let listing = read(tmp.path());
        let details = &entry(&listing, "sub").details;
        assert_eq!(details.size, None);
        assert_eq!(details.content_type, None);
        assert!(details.modified.is_some());
    }

    /// A name no type claims is told by what the file holds.
    #[test]
    fn a_name_that_says_nothing_is_told_by_the_contents() {
        let tmp = tempfile::TempDir::new().unwrap();
        let write = |name: &str, contents: &[u8]| {
            let path = tmp.path().join(name);
            std::fs::write(&path, contents).unwrap();
            sniff_content_type(name, &path)
        };
        assert_eq!(
            write("aruba.cfg", b"hostname core-1\nvlan 10\n").as_deref(),
            Some("text/plain")
        );
        assert_eq!(
            write("picture", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").as_deref(),
            Some("image/png")
        );
        assert_eq!(
            write("blob", &[0, 1, 2, 0xff, 0xfe, 0, 7, 0x80]).as_deref(),
            Some("application/octet-stream")
        );
    }

    /// The listing itself reads names only, and says whether the rest may be opened:
    /// here, on a local disk, yes — for the file with contents and no type, and for
    /// neither the empty file nor the FIFO, which would block the open.
    #[cfg(unix)]
    #[test]
    fn the_listing_says_what_may_be_opened_for_its_type() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("aruba.cfg"), b"hostname core-1\n").unwrap();
        std::fs::write(tmp.path().join("notes"), b"").unwrap();
        let fifo = tmp.path().join("pipe").into_os_string().into_encoded_bytes();
        let fifo = std::ffi::CString::new(fifo).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

        let listing = read(tmp.path());
        assert!(listing.sniff, "the test needs a local disk");
        let wanted: Vec<&str> = listing
            .entries
            .iter()
            .filter(|entry| entry.wants_sniffing())
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(wanted, ["aruba.cfg"]);
        assert_eq!(entry(&listing, "aruba.cfg").details.content_type, None);
    }

    /// GIO calls these guesses uncertain, two types claiming each name; they are right all
    /// the same, and were missing from the column.
    #[test]
    fn a_name_two_types_claim_has_the_likelier() {
        let tmp = tempfile::TempDir::new().unwrap();
        for name in ["Animals.json", "picture.png"] {
            std::fs::write(tmp.path().join(name), b"x").unwrap();
        }

        let listing = read(tmp.path());
        let content_type = |name| entry(&listing, name).details.content_type.clone();
        assert_eq!(content_type("Animals.json").as_deref(), Some("application/json"));
        assert_eq!(content_type("picture.png").as_deref(), Some("image/png"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_shows_its_target_and_a_broken_one_itself() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"four").unwrap();
        std::os::unix::fs::symlink("a.txt", tmp.path().join("good.link")).unwrap();
        std::os::unix::fs::symlink("/nowhere_12345", tmp.path().join("bad.link")).unwrap();

        let listing = read(tmp.path());
        let good = &entry(&listing, "good.link").details;
        assert_eq!(good.size, Some(4));
        assert_eq!(good.mode.map(|mode| mode & libc::S_IFMT), Some(libc::S_IFREG));
        let bad = &entry(&listing, "bad.link").details;
        assert_eq!(bad.size, None);
        assert_eq!(bad.content_type, None);
        assert_eq!(bad.mode.map(|mode| mode & libc::S_IFMT), Some(libc::S_IFLNK));
    }

    #[test]
    fn owners_are_named_or_numbered() {
        assert_eq!(user_name(0).as_deref(), Some("root"));
        assert_eq!(group_name(0).as_deref(), Some("root"));
        let mut owners = Owners::default();
        assert_eq!(owners.user(0), "root");
        // No system has a user this far up: it is shown by number, as `ls` does.
        assert_eq!(owners.user(3_999_999_999), "3999999999");
        assert_eq!(owners.group(3_999_999_999), "3999999999");
    }

    /// Folders stay on top whatever the order, and each group is in it.
    #[test]
    fn a_listing_comes_in_the_panels_order_folders_first() {
        use super::super::columns::Column;
        use super::super::sorting::SortBy;

        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("small"), b"1").unwrap();
        std::fs::write(tmp.path().join("big"), b"333").unwrap();
        std::fs::write(tmp.path().join("middle"), b"22").unwrap();
        std::fs::create_dir(tmp.path().join("b-dir")).unwrap();
        std::fs::create_dir(tmp.path().join("a-dir")).unwrap();

        let largest_first = SortOrder { by: SortBy::Column(Column::Size), descending: true };
        let listing = read_listing(tmp.path(), false, largest_first, &crate::gfile::never());
        assert_eq!(names(&listing), vec!["a-dir", "b-dir", "big", "middle", "small"]);
    }

    #[test]
    fn the_root_has_no_parent_row() {
        assert!(read(Path::new("/")).parent.is_none());
    }

    /// An entry as a server's listing hands it on.
    fn info(name: &str) -> gio::FileInfo {
        let info = gio::FileInfo::new();
        info.set_name(name);
        info.set_display_name(name);
        info.set_file_type(gio::FileType::Regular);
        info.set_is_symlink(false);
        info
    }

    fn remote_names(read: &RemoteRead) -> Vec<&str> {
        read.entries.iter().map(|entry| entry.name.as_str()).collect()
    }

    /// A listing read to its end is the folder, hidden names as asked.
    #[test]
    fn a_listing_read_to_its_end_is_the_folder() {
        let infos = ["a", ".hidden", "b"].map(|name| Ok(info(name)));
        let read = remote_entries(Path::new("/srv"), infos.clone(), false);
        assert_eq!(remote_names(&read), vec!["a", "b"]);
        assert_eq!(read.error, None);
        assert_eq!(remote_names(&remote_entries(Path::new("/srv"), infos, true)).len(), 3);
    }

    /// A connection lost halfway: what came before is no folder, and nothing after the
    /// error is asked for.
    #[test]
    fn a_listing_that_stops_short_is_an_error_not_half_a_folder() {
        let lost = glib::Error::new(gio::IOErrorEnum::BrokenPipe, "Connection lost");
        let mut asked = 0;
        let infos = [Ok(info("a")), Err(lost), Ok(info("b"))].into_iter().inspect(|_| asked += 1);
        let read = remote_entries(Path::new("/srv"), infos, false);
        assert!(read.entries.is_empty());
        assert!(read.error.as_deref().is_some_and(|error| error.contains("Connection lost")));
        assert_eq!(asked, 2, "the listing was read past its error");
    }

    /// A cancelled listing is neither a folder nor a failure to tell of.
    #[test]
    fn a_cancelled_listing_comes_back_with_nothing() {
        let cancelled = glib::Error::new(gio::IOErrorEnum::Cancelled, "Operation was cancelled");
        let read = remote_entries(Path::new("/srv"), [Ok(info("a")), Err(cancelled)], false);
        assert!(read.entries.is_empty());
        assert_eq!(read.error, None);
    }

    /// The reading through GIO, on a folder of this machine: whole, and nothing at all
    /// once the panel has walked away.
    #[test]
    fn a_listing_through_gio_reads_the_folder_unless_called_off() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        std::fs::create_dir(tmp.path().join("sub")).unwrap();

        let (entries, error) = read_remote_entries(tmp.path(), false, &crate::gfile::never());
        let mut found: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        found.sort();
        assert_eq!((found, error), (vec!["a.txt", "sub"], None));

        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        let (entries, error) = read_remote_entries(tmp.path(), false, &cancellable);
        assert!(entries.is_empty());
        assert_eq!(error, None);
    }

    /// The wastebasket's listing is called off as a server's is: GIO answers a cancellable
    /// cancelled before it is asked, with gvfs or without it.
    #[test]
    fn a_wastebasket_called_off_comes_back_with_nothing() {
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        let top = crate::trash::home_trash().join("files");
        assert!(crate::trash::is_top(&top));
        let listing = read_listing(&top, false, SortOrder::default(), &cancellable);
        assert!(listing.entries.is_empty());
        assert_eq!(listing.error, None);
    }
}
