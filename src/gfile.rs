// SPDX-License-Identifier: GPL-3.0-or-later

//! Every file operation the application performs on a path, through GIO.
//!
//! The paths stay ordinary `Path`s — what a panel shows and what the plan holds — and
//! `gio::File::for_path` decides where each call goes. For a local path that is a
//! `GLocalFile`, i.e. plain system calls. For a path under `$XDG_RUNTIME_DIR/gvfs` it is a
//! `GDaemonFile` (`sftp://…`, `mtp://…`), which talks to the gvfs backend directly rather
//! than through the FUSE mount the path names. So there is one code path, and no branch
//! on "local or remote" anywhere above this module.
//!
//! Going through FUSE was wrong in ways that are specific to each backend, all measured on
//! a phone with gvfs 1.54.4:
//! - **mtp**: FUSE `rename` is `g_file_move`, which libmtp refuses within one folder
//!   ("could not move object"), so every copy that wrote aside and renamed into place
//!   failed with EIO. `g_file_set_display_name` renames the same file in 0.08 s.
//! - **gphoto2**: a FUSE `write` only `memcpy`s into the daemon's memory; the upload
//!   happened in the `rename`, which then downloaded the file and uploaded it again —
//!   1.4 s for 20 MB against 0.66 s for `g_file_copy`.
//! - `gvfsd-fuse` implements neither `fsync` nor `flush`, and a file reaches its backend's
//!   `close` only on FUSE `RELEASE`, which the kernel sends after `close(2)` has returned.
//!
//! Every function here blocks and is meant for a worker, except where a caller on the main
//! thread uses GIO's own `*_future` variant instead. **Each takes a `Cancellable`, and none can
//! be passed over**: a call to a server may never be answered, and one made without it was
//! what "Cancel" could not stop, wherever it was made. It is what the call is waited for until,
//! too: to a far away place ([`is_far`]) the call is made aside ([`crate::aside`]), and let go
//! once it is cancelled, whatever GIO and the kernel go on waiting for.

// The one place such calls are made: `clippy.toml` refuses them anywhere else.
#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirEntryExt;
use std::path::{Path, PathBuf};

use gio::prelude::*;
use tr::tr;

use crate::aside;

/// What kind of object a path names, without following a link unless asked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    /// A device, a socket, a mountable, a shortcut — nothing a copy can recreate.
    Other,
}

/// The facts about one path that the file operations decide on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub kind: Kind,
    pub size: u64,
    /// Where a link points, as stored in it. `None` for anything that is not a link.
    pub symlink_target: Option<PathBuf>,
    /// The Unix mode, where the backend has one: sftp does, WebDAV and mtp do not.
    pub mode: Option<u32>,
    /// The owner and the group, `(uid, gid)`, where the backend keeps them.
    pub owner: Option<(u32, u32)>,
    /// Which filesystem the object lives on: `l<dev>` locally, the mount (`sftp:host=…`)
    /// on gvfs. Two objects with the same id can be renamed onto each other.
    pub fs_id: Option<String>,
    /// Which object this is: `l<dev>:<ino>` locally. gvfs backends mostly leave it unset.
    pub file_id: Option<String>,
    /// When it was last changed — of a link, the link's own. Not every backend keeps it.
    pub modified: Option<Modified>,
    /// When it was made: another thing of the same name was made at another time, and nothing
    /// that is done to a thing changes it, a folder filled or emptied included. This machine's
    /// disks keep it; most servers do not.
    pub created: Option<Modified>,
    /// Under how many names a file is there, its hard links, where that is known.
    pub names: Option<u32>,
    /// What this program had last put at its place, or above it ([`crate::placed`]). `None` where a
    /// look has not taken it down: of what is in an open folder, whose disk says when it was made.
    pub placed: Option<u32>,
}

impl Info {
    /// Whether what is at a place now is still what was `seen` there, and as it was: the same
    /// kind, made at the same time, and with the same date — of a file the same size too, of a
    /// link the same target. What an answer was about may be gone by the time it is acted on,
    /// and something else be in its place.
    ///
    /// Not by [`Self::file_id`]: FAT and exFAT keep no inode numbers, and the kernel makes a
    /// new one up whenever it reads the file's entry again; and on ext4 a new file gets the
    /// number of the one deleted a moment ago. A folder tells of what is right in it alone: a
    /// file added in a folder below changes that folder's date.
    pub fn still(&self, seen: &Info) -> bool {
        no_other_put(self.placed, seen.placed) && self.is_like(seen)
    }

    /// [`Self::still`] of what is at two places, or as if it might be.
    pub fn is_like(&self, seen: &Info) -> bool {
        self.kind == seen.kind
            && one_moment(self.created, seen.created)
            && self.modified == seen.modified
            && (self.kind == Kind::Dir
                || (self.size == seen.size && self.symlink_target == seen.symlink_target))
    }

    /// Whether this is the thing that was `seen` at its place, whatever has been done to it
    /// since: what a deletion goes by. A log grows while the question about it stands, and is
    /// that log; a file saved anew in the place of another is not that other.
    ///
    /// Where nobody keeps when a thing was made, a file is the same for as long as it has only
    /// been added to — it is no shorter and no older than it was — and a link for as long as
    /// nothing about it is different. Of a folder there is only its kind to go by then: its
    /// date changes with what is put into it, and with what the deletion takes out.
    pub fn is(&self, seen: &Thing) -> bool {
        if self.kind != seen.kind || !no_other_put(self.placed, seen.placed) {
            return false;
        }
        match (self.created, seen.created) {
            (Some(now), Some(then)) => now == then,
            _ => match self.kind {
                Kind::Dir => true,
                Kind::File => self.size >= seen.size && self.modified >= seen.modified,
                Kind::Symlink | Kind::Other => {
                    self.size == seen.size && self.modified == seen.modified
                }
            },
        }
    }

    /// [`Self::is`], and nothing has been written to it since: what the deletion of something
    /// that was looked at to its last file goes by. A folder's date is no sign of it.
    pub fn is_unchanged(&self, seen: &Thing) -> bool {
        self.is(seen)
            && (self.kind == Kind::Dir
                || (self.size == seen.size && self.modified == seen.modified))
    }

    pub fn thing(&self) -> Thing {
        Thing {
            kind: self.kind,
            size: self.size,
            modified: self.modified,
            created: self.created,
            placed: self.placed,
        }
    }
}

/// What tells the thing at a place from another one there later ([`Info::is`]): as little as
/// can be, since it is kept of every entry of a tree that is to be deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thing {
    pub kind: Kind,
    size: u64,
    modified: Option<Modified>,
    created: Option<Modified>,
    placed: Option<u32>,
}

/// Whether two moments are one, as far as both are known.
fn one_moment(a: Option<Modified>, b: Option<Modified>) -> bool {
    a.is_none() || b.is_none() || a == b
}

/// Whether this program has put nothing at a place between two looks at it ([`Info::placed`]).
fn no_other_put(now: Option<u32>, then: Option<u32>) -> bool {
    now.is_none() || then.is_none() || now == then
}

/// When something was last changed, or was made: unix seconds, and the part of the second in
/// nanoseconds, which is 0 where the backend keeps none (sftp). Two places are compared by the
/// seconds ([`crate::merge`]), one file with itself by both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Modified {
    pub seconds: u64,
    pub nanos: u32,
}

const QUERY_ATTRIBUTES: &str = "standard::type,standard::size,standard::symlink-target,\
                                standard::is-volatile,unix::mode,unix::uid,unix::gid,unix::nlink,\
                                id::filesystem,id::file,\
                                time::modified,time::modified-usec,time::modified-nsec,\
                                time::created,time::created-usec,time::created-nsec";

/// The file a path names: an administrator's place as its `admin://` file (see
/// [`crate::admin`] — it has no path of its own), anything else as GIO maps the path.
pub fn file(path: &Path) -> gio::File {
    match crate::admin::local_of(path) {
        Some(local) => crate::admin::file(&local),
        None => gio::File::for_path(path),
    }
}

/// The path that names a file: its own, or for an `admin://` file the administrator's
/// place that stands in for one (see [`crate::admin`]). `None` for a file that has neither —
/// `https://…`, or a share not mounted.
pub fn path_of(file: &gio::File) -> Option<PathBuf> {
    file.path().or_else(|| {
        crate::admin::local_from_uri(&file.uri()).and_then(|local| crate::admin::path_of(&local))
    })
}

/// Whether what is at `path` is reached through gvfs, or through a network or a FUSE filesystem
/// the system mounted ([`crate::mounts::is_far`]): a call there may never be answered. Asks
/// nothing of the place itself, so the main thread may ask it.
pub fn is_far(path: &Path) -> bool {
    is_in_gvfs(path) || crate::mounts::is_far(path)
}

/// [`is_far`] of what is at `path` itself, a link there not followed: for a call that is about
/// the name and not about what it leads to — a deletion, a rename.
pub fn is_far_itself(path: &Path) -> bool {
    is_in_gvfs(path) || crate::mounts::is_far_itself(path)
}

/// Whether a folder is at `path`, as far as the main thread may ask: one that is far away is
/// taken to be there, and going to it says if it is not.
pub fn may_be_dir(path: &Path) -> bool {
    is_far(path) || path.is_dir()
}

fn is_in_gvfs(path: &Path) -> bool {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    path.starts_with(ROOT.get_or_init(crate::remote::gvfs_root))
}

/// A `Cancellable` nobody cancels, for a test that has no use for one.
#[cfg(test)]
pub fn never() -> gio::Cancellable {
    gio::Cancellable::new()
}

/// How many questions about a path this thread has asked, so that a test can tell that they do
/// not grow with the number of files: each is a round trip on a server.
#[cfg(test)]
pub mod asked {
    use std::cell::Cell;

    thread_local! {
        static ASKED: Cell<usize> = const { Cell::new(0) };
    }

    pub fn count() -> usize {
        ASKED.get()
    }

    /// How many `work` asks, and what it came to.
    pub fn by<T>(work: impl FnOnce() -> T) -> (usize, T) {
        let before = count();
        let came = work();
        (count() - before, came)
    }

    pub(super) fn note() {
        ASKED.set(ASKED.get() + 1);
    }
}

/// Makes a call, aside where it is to a `far` place: see the module's notes.
pub(crate) fn reach<T: Send + 'static>(
    far: bool,
    cancellable: &gio::Cancellable,
    work: impl FnOnce(&gio::Cancellable) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    if !far {
        return work(cancellable);
    }
    let given = cancellable.clone();
    aside::call(cancellable, move || work(&given)).unwrap_or_else(|| Err(let_go()))
}

/// [`reach`] for a call to one file, what GIO answers turned into this module's errors. The
/// call is about what is at `path` itself; [`reach_through`] is for one that follows a link.
fn reach_file<T: Send + 'static>(
    path: &Path,
    cancellable: &gio::Cancellable,
    work: impl FnOnce(&gio::File, &gio::Cancellable) -> Result<T, glib::Error> + Send + 'static,
) -> io::Result<T> {
    reach_known(path, is_far_itself(path), cancellable, work)
}

/// [`reach_file`] for a call that goes where a link at `path` leads.
fn reach_through<T: Send + 'static>(
    path: &Path,
    cancellable: &gio::Cancellable,
    work: impl FnOnce(&gio::File, &gio::Cancellable) -> Result<T, glib::Error> + Send + 'static,
) -> io::Result<T> {
    reach_known(path, is_far(path), cancellable, work)
}

fn reach_known<T: Send + 'static>(
    path: &Path,
    far: bool,
    cancellable: &gio::Cancellable,
    work: impl FnOnce(&gio::File, &gio::Cancellable) -> Result<T, glib::Error> + Send + 'static,
) -> io::Result<T> {
    let file = file(path);
    reach(far, cancellable, move |cancellable| work(&file, cancellable).map_err(to_io))
}

/// What a call that was let go answers: that it was cancelled, as GIO says it.
pub fn let_go() -> io::Error {
    to_io(cancelled_error())
}

fn cancelled_error() -> glib::Error {
    glib::Error::new(gio::IOErrorEnum::Cancelled, "Operation was cancelled")
}

/// A GIO object on its way to the thread that makes a call aside, or back.
struct Loose<T>(T);

// SAFETY: a GObject counts its references atomically, and neither a file's stream nor what a
// listing gives belongs to a thread: whoever has it may use it. One thread at a time has it
// here — it is moved to the helper for the call, and moved back with the answer.
unsafe impl<T> Send for Loose<T> {}

impl<T> Loose<T> {
    fn take(self) -> T {
        self.0
    }
}

/// Converts a GIO error, keeping it inside so its code can still be read.
///
/// The kind is what the code above this module looks at (`NotFound`, `AlreadyExists`, …);
/// the `glib::Error` itself travels as the source, which is how [`is_cancelled`] and
/// [`gio_code`] recover what GIO actually said.
pub fn to_io(error: glib::Error) -> io::Error {
    use gio::IOErrorEnum as E;
    use io::ErrorKind as K;

    let kind = match error.kind::<E>() {
        Some(E::NotFound) => K::NotFound,
        Some(E::Exists) => K::AlreadyExists,
        Some(E::IsDirectory) => K::IsADirectory,
        Some(E::NotDirectory) => K::NotADirectory,
        Some(E::NotEmpty) => K::DirectoryNotEmpty,
        Some(E::PermissionDenied) => K::PermissionDenied,
        Some(E::NotSupported) => K::Unsupported,
        Some(E::NoSpace) => K::StorageFull,
        Some(E::ReadOnly) => K::ReadOnlyFilesystem,
        Some(E::TimedOut) => K::TimedOut,
        Some(E::Busy) => K::ResourceBusy,
        Some(E::InvalidArgument) | Some(E::InvalidFilename) | Some(E::FilenameTooLong) => {
            K::InvalidInput
        }
        // Not `Interrupted`, whatever the word suggests: that is EINTR, which every read
        // loop — `read_full` included — retries. A cancellation retried never stops.
        _ => K::Other,
    };
    io::Error::new(kind, error)
}

/// The GIO error code an `io::Error` from this module carries, if it came from GIO.
pub fn gio_code(error: &io::Error) -> Option<gio::IOErrorEnum> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<glib::Error>())
        .and_then(|inner| inner.kind::<gio::IOErrorEnum>())
}

/// The error with another name in what GIO says: a file is worked on now and then under a name
/// that the user has never seen.
pub fn named(error: glib::Error, name: &Path, shown: &Path) -> glib::Error {
    let said = error.message().replace(&*name.to_string_lossy(), &shown.to_string_lossy());
    error.kind::<gio::IOErrorEnum>().map_or(error, |code| glib::Error::new(code, &said))
}

/// [`named`] of an error from this module.
pub fn io_named(error: io::Error, name: &Path, shown: &Path) -> io::Error {
    match error.downcast::<glib::Error>() {
        Ok(error) => to_io(named(error, name, shown)),
        Err(error) => error,
    }
}

/// Whether the error is GIO reporting that its `Cancellable` was cancelled.
pub fn is_cancelled(error: &io::Error) -> bool {
    gio_code(error) == Some(gio::IOErrorEnum::Cancelled)
}

/// What a path names. With `follow == false` a link is reported as a link — the
/// equivalent of `symlink_metadata`.
///
/// Following a link that leads nowhere does not fail: GIO then describes the link itself,
/// so a caller that followed and still got [`Kind::Symlink`] is looking at a broken link.
///
/// **A volatile link is not a link**, and is followed whatever `follow` says. Google Drive
/// addresses an object by its id, and a path with a title anywhere in it — which is what
/// every path a write builds is, `<folder>/<name of the new file>` — is described as a
/// symbolic link to the id path, with `standard::is-volatile` set. GIO's documentation says
/// to treat that target as the file's real location. Taken at face value, a folder reached
/// that way was a link: `delete_tree` deleted it without emptying it and got "directory not
/// empty", `is_dir` said no to a folder that was there, and "Replace" on one quietly merged.
/// Measured on a GOA-mounted Drive; no other backend sets the flag.
///
/// **What may not be looked at is an error**, as for `stat`: see [`refused`].
pub fn query(path: &Path, follow: bool, cancellable: &gio::Cancellable) -> io::Result<Info> {
    let read = |file: &gio::File, info: &gio::FileInfo| refused(file, info).map(|()| info_of(info));
    // Before the look, not after: what is put there in between is then out of date at once.
    let placed = Some(crate::placed::last_at(path));
    let info = query_info(path, follow, QUERY_ATTRIBUTES.to_owned(), read, cancellable)?;
    Ok(Info { placed, ..info })
}

/// [`query`], and what the backend calls the entry besides its name — [`Titles`] — in the
/// same round trip.
pub fn query_titled(
    path: &Path,
    follow: bool,
    cancellable: &gio::Cancellable,
) -> io::Result<(Info, Titles)> {
    let attributes = format!("{QUERY_ATTRIBUTES},{TITLE_ATTRIBUTES}");
    let read = |file: &gio::File, info: &gio::FileInfo| {
        refused(file, info).map(|()| (info_of(info), titles_of(info)))
    };
    let placed = Some(crate::placed::last_at(path));
    let (info, titles) = query_info(path, follow, attributes, read, cancellable)?;
    Ok((Info { placed, ..info }, titles))
}

/// The error in what GIO says of a file it was not let look at: in a folder that may be listed
/// and not entered (`r--`) it takes `EACCES` for no failure, and answers with the name alone. A
/// file described so is of no kind at all, and was taken for a socket or a Google document: a
/// copy left it out for having "no contents to copy".
fn refused(file: &gio::File, info: &gio::FileInfo) -> Result<(), glib::Error> {
    if file.is_native() && !may_be_known(info) {
        return Err(from_io(&io::Error::from_raw_os_error(libc::EACCES)));
    }
    Ok(())
}

/// Whether an entry was looked at, and not only listed: see [`refused`]. `standard::type` must
/// have been asked for.
pub fn may_be_known(info: &gio::FileInfo) -> bool {
    info.has_attribute("standard::type")
}

/// The backend's answer about `path`, a volatile link followed: see [`query`]. `read` takes
/// what is wanted out of it.
fn query_info<T: Send + 'static>(
    path: &Path,
    follow: bool,
    attributes: String,
    read: impl FnOnce(&gio::File, &gio::FileInfo) -> Result<T, glib::Error> + Send + 'static,
    cancellable: &gio::Cancellable,
) -> io::Result<T> {
    #[cfg(test)]
    asked::note();
    let far = if follow { is_far(path) } else { is_far_itself(path) };
    reach_known(path, far, cancellable, move |file, cancellable| {
        let ask = |flags| file.query_info(&attributes, flags, Some(cancellable));
        let mut info = ask(if follow {
            gio::FileQueryInfoFlags::NONE
        } else {
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS
        })?;
        if !follow
            && info.file_type() == gio::FileType::SymbolicLink
            && info.boolean("standard::is-volatile")
        {
            info = ask(gio::FileQueryInfoFlags::NONE)?;
        }
        read(file, &info)
    })
}

/// [`query`] for whatever `attributes` a caller wants, as GIO has them.
pub fn info(
    path: &Path,
    follow: bool,
    attributes: &str,
    cancellable: &gio::Cancellable,
) -> io::Result<gio::FileInfo> {
    let read = |_: &gio::File, info: &gio::FileInfo| Ok(Loose(info.clone()));
    query_info(path, follow, attributes.to_owned(), read, cancellable).map(Loose::take)
}

/// Which attributes of `path` its backend lets be changed.
pub fn settable(
    path: &Path,
    cancellable: &gio::Cancellable,
) -> io::Result<gio::FileAttributeInfoList> {
    reach_through(path, cancellable, |file, cancellable| {
        file.query_settable_attributes(Some(cancellable)).map(Loose)
    })
    .map(Loose::take)
}

/// What a [`gio::FileInfo`] says, as far as it was asked.
pub fn info_of(info: &gio::FileInfo) -> Info {
    let kind = match info.file_type() {
        gio::FileType::Regular => Kind::File,
        gio::FileType::Directory => Kind::Dir,
        gio::FileType::SymbolicLink => Kind::Symlink,
        _ => Kind::Other,
    };
    let string = |name: &str| info.attribute_string(name).map(|value| value.to_string());
    let moment = |seconds: &str, micros: &str, nanos: &str| {
        info.has_attribute(seconds).then(|| Modified {
            seconds: info.attribute_uint64(seconds),
            // smb says microseconds and no nanoseconds; an attribute not there reads as 0.
            nanos: match info.attribute_uint32(nanos) {
                0 => info.attribute_uint32(micros).saturating_mul(1_000),
                nanos => nanos,
            },
        })
    };

    Info {
        kind,
        // Asked for, and still not always there: a Google Drive document (a shortcut to
        // docs.google.com) has no size, and `g_file_info_get_size` on it logs a CRITICAL.
        size: if info.has_attribute("standard::size") {
            u64::try_from(info.size()).unwrap_or(0)
        } else {
            0
        },
        symlink_target: (kind == Kind::Symlink).then(|| info.symlink_target()).flatten(),
        mode: info.has_attribute("unix::mode").then(|| info.attribute_uint32("unix::mode")),
        owner: (info.has_attribute("unix::uid") && info.has_attribute("unix::gid"))
            .then(|| (info.attribute_uint32("unix::uid"), info.attribute_uint32("unix::gid"))),
        fs_id: string("id::filesystem"),
        file_id: string("id::file"),
        modified: moment("time::modified", "time::modified-usec", "time::modified-nsec"),
        created: moment("time::created", "time::created-usec", "time::created-nsec"),
        names: info.has_attribute("unix::nlink").then(|| info.attribute_uint32("unix::nlink")),
        placed: None,
    }
}

/// Whether anything — a broken link included — is at `path`. A call cancelled, or not answered,
/// says no: see [`absent`].
pub fn exists(path: &Path, cancellable: &gio::Cancellable) -> bool {
    query(path, false, cancellable).is_ok()
}

/// Whether the backend answered that nothing is at `path` — a broken link is something.
///
/// Not `!exists`: that takes every failed look for an answer, and a look fails for more
/// reasons than absence — a server timing out, a `stat` refused, a cancellation. What a decision to delete
/// or to write over rests on is this answer, and nothing short of it: a copy that took a
/// file it could not look at for one it had made deleted the file when it failed.
pub fn absent(path: &Path, cancellable: &gio::Cancellable) -> bool {
    query(path, false, cancellable).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Whether `path` is a directory itself — a link to one is not.
pub fn is_dir(path: &Path, cancellable: &gio::Cancellable) -> bool {
    query(path, false, cancellable).is_ok_and(|info| info.kind == Kind::Dir)
}

/// Whether `path` leads to a directory, a link to one included — `Path::is_dir`, which an
/// administrator's place cannot answer (see [`crate::admin`]).
pub fn leads_to_dir(path: &Path, cancellable: &gio::Cancellable) -> bool {
    query(path, true, cancellable).is_ok_and(|info| info.kind == Kind::Dir)
}

/// Whether both paths lie on one filesystem, so that one can be renamed onto the other.
///
/// Decided by `id::filesystem`, which gvfs fills in per mount. `st_dev` could not do this:
/// every gvfs mount sits inside one FUSE filesystem and shares its device number, so an
/// sftp share and a phone looked like the same volume.
///
/// Links are not followed. Resolving one reported the filesystem of whatever it points at,
/// so a link into another filesystem looked like a cross-filesystem move even within one
/// folder, and the copy+delete branch replaced the link with a copy of its target.
///
/// An administrator's place and the user's are never one: the backend hands on the local
/// file's own `id::filesystem`, but a move from one to the other is a copy in gvfs.
pub fn same_filesystem(a: &Path, b: &Path, cancellable: &gio::Cancellable) -> bool {
    if crate::admin::is_admin(a) != crate::admin::is_admin(b) {
        return false;
    }
    match (query(a, false, cancellable), query(b, false, cancellable)) {
        (Ok(a), Ok(b)) => a.fs_id.is_some() && a.fs_id == b.fs_id,
        _ => false,
    }
}

/// Whether both paths name one and the same object, following links as `metadata` does.
///
/// Locally `id::file` is the device and inode, which catches a hard link and a path taken
/// through a symbolic link. gvfs backends mostly leave it unset; there the URIs are
/// compared, which is all the backend lets anyone see.
pub fn same_file(a: &Path, b: &Path, cancellable: &gio::Cancellable) -> bool {
    match (query(a, true, cancellable), query(b, true, cancellable)) {
        (Ok(ia), Ok(ib)) => match (ia.file_id, ib.file_id) {
            (Some(x), Some(y)) => x == y,
            _ => file(a).uri() == file(b).uri(),
        },
        _ => false,
    }
}

/// Whether both paths are names of one object, a link being itself and not what it leads to: two
/// hard links, one folder mounted in two places. A move of one over the other does nothing and
/// says it is done: that is `rename(2)`. `false` where the backend gives a file no number.
pub fn same_object(a: &Path, b: &Path, cancellable: &gio::Cancellable) -> bool {
    let id = |path| query(path, false, cancellable).ok().and_then(|info| info.file_id);
    id(a).is_some_and(|a| Some(a) == id(b))
}

/// One entry of a directory, as a walk over it needs to know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Child {
    /// The name the path is made of. On Google Drive that is the object's id
    /// (`1AbC-dEfGhIj…`), not anything the user ever typed.
    pub name: OsString,
    pub titles: Titles,
    /// What [`query`] would say of it, a link not followed: said by the listing itself, or
    /// `None` where that did not say enough, and it has to be asked about ([`told`]).
    pub info: Option<Info>,
}

/// What the backend says an entry is called, besides the name its path is made of.
///
/// See [`crate::copy_plan::arrival_name`] for which of them a copy goes by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Titles {
    /// `standard::copy-name`: what a copy elsewhere should be called.
    pub copy_name: Option<String>,
    /// `standard::display-name`: what the user is shown.
    pub display_name: Option<String>,
}

const TITLE_ATTRIBUTES: &str = "standard::copy-name,standard::display-name";

/// Whether a name a backend lists can be a file's: not empty, not `.` or `..`, no `/` in it.
///
/// A backend hands its names on as it has them, and a walk goes into `dir.join(name)`. An
/// archive gvfs opens lists its entries' paths as they were written into it, and a zip
/// holding `../evil.txt` lists a folder named `..` in its root (measured): a copy of a
/// folder from it went to the archive's root, from there to gvfs's, which holds every
/// mount of the session, and round again, its paths longer every time, for as long as
/// memory lasted. `.` and an empty name are the same folder again; a `/` makes another path,
/// and one at the start makes `Path::join` drop the folder altogether.
pub fn can_be_a_name(name: &std::ffi::OsStr) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let bytes = name.as_bytes();
    !matches!(bytes, b"" | b"." | b"..") && !bytes.contains(&b'/')
}

/// A folder's entries as its backend lists them, but none whose name no file can have
/// ([`can_be_a_name`]): those are passed over, noted in the log and kept in
/// [`Self::passed_over`] for whoever has to say that something was left out.
///
/// The one way into a listing through GIO: `clippy.toml` refuses `enumerate_children`
/// anywhere else, so that no walk can meet such a name.
pub struct Listing {
    folder: gio::File,
    entries: Entries,
    passed_over: Vec<OsString>,
}

/// Where a [`Listing`] has its entries from: each asked for as it is wanted, or, of a far away
/// folder, read to the end beforehand — asking for the next entry is the one call of gvfs's
/// that never looks at its `Cancellable`.
type Entries = Box<dyn Iterator<Item = Entry>>;

type Entry = Result<gio::FileInfo, glib::Error>;

/// Lists `dir` with `attributes` — `standard::name` among them whatever is asked. The
/// cancellable reaches each entry's read too, which gio-rs's own iterator does not pass on.
pub fn listing(
    dir: &gio::File,
    attributes: &str,
    flags: gio::FileQueryInfoFlags,
    cancellable: &gio::Cancellable,
) -> Result<Listing, glib::Error> {
    let attributes = with_name(attributes);
    let far = !dir.is_native() || dir.path().is_some_and(|dir| crate::mounts::is_far(&dir));
    let entries = if far {
        let (folder, given) = (dir.clone(), cancellable.clone());
        let read = move || {
            let mut read: Vec<Entry> = Vec::new();
            for entry in entries_of(&folder, attributes, flags, &given)? {
                let last = entry.is_err();
                read.push(entry);
                if last {
                    break;
                }
            }
            Ok(Loose(read))
        };
        let read: Result<Loose<Vec<Entry>>, glib::Error> =
            aside::call(cancellable, read).unwrap_or_else(|| Err(cancelled_error()));
        Box::new(read?.take().into_iter())
    } else {
        entries_of(dir, attributes, flags, cancellable)?
    };
    Ok(Listing { folder: dir.clone(), entries, passed_over: Vec::new() })
}

/// The entries of `dir`, each asked for as it is wanted: from the backend that has the folder,
/// or, where it has a path in the system, by the names in it ([`Named`]).
fn entries_of(
    dir: &gio::File,
    attributes: String,
    flags: gio::FileQueryInfoFlags,
    cancellable: &gio::Cancellable,
) -> Result<Entries, glib::Error> {
    let enumerate = || dir.enumerate_children(&attributes, flags, Some(cancellable));
    let Some(path) = dir.path().filter(|_| dir.is_native()) else {
        let (enumerator, cancellable) = (enumerate()?, cancellable.clone());
        return Ok(Box::new(std::iter::from_fn(move || {
            enumerator.next_file(Some(&cancellable)).transpose()
        })));
    };
    let names = match std::fs::read_dir(&path) {
        Ok(names) => names.map(|name| name.map(|name| (name.ino(), name.file_name()))),
        // As GIO words it, which is in the user's language.
        Err(error) => return Err(enumerate().err().unwrap_or_else(|| from_io(&error))),
    };
    #[cfg(test)]
    let names = broken::after(&path, names);
    Ok(Box::new(Named {
        folder: dir.clone(),
        far: crate::mounts::far_in(&path),
        path,
        attributes,
        flags,
        cancellable: cancellable.clone(),
        names,
        batch: Vec::new(),
        failed: None,
    }))
}

/// The entries of a folder that has a path in the system: its names as the system lists them,
/// and each asked about — what GIO's own enumerator does, but for one thing. That one takes an
/// error in the middle of a folder for its end: `g_dir_read_name` has no way to tell of it. A
/// folder on a failing disk, or on an NFS server gone meanwhile, was listed as holding less than
/// it does, with no sign of it; a copy of it was whole for all anybody knew, and "Replace"
/// deleted the old folder for it.
///
/// And one that is far away — a server's mount point in a folder of this machine's — is asked
/// about aside: a server that said nothing held the walk of a copy or a deletion there, whatever
/// was cancelled.
struct Named<N> {
    folder: gio::File,
    path: PathBuf,
    /// The mount points in it: see [`crate::mounts::far_in`].
    far: Vec<OsString>,
    attributes: String,
    flags: gio::FileQueryInfoFlags,
    cancellable: gio::Cancellable,
    names: N,
    /// Names read and not asked about yet, the next one last.
    batch: Vec<(u64, OsString)>,
    /// Why there are no more, once what was read before it is handed on.
    failed: Option<io::Error>,
}

/// How many names are read at a time, to be asked about in the order of their inodes: on a
/// disk that turns, in the order they lie on it. As many as GIO's enumerator takes.
const NAMES_AT_A_TIME: usize = 1000;

impl<N> Named<N> {
    fn ask(&self, name: &OsString) -> Entry {
        let (file, flags) = (self.folder.child(name), self.flags);
        let follows = !flags.contains(gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS);
        let leads_far = || follows && crate::mounts::is_far(&self.path.join(name));
        let far = self.far.contains(name) || leads_far();
        if !far {
            return file.query_info(&self.attributes, flags, Some(&self.cancellable));
        }
        let (attributes, given) = (self.attributes.clone(), self.cancellable.clone());
        #[cfg(test)]
        let path = self.path.join(name);
        let asked = aside::call(&self.cancellable, move || {
            #[cfg(test)]
            crate::mounts::pretended::answers(&path);
            file.query_info(&attributes, flags, Some(&given)).map(Loose)
        });
        asked.unwrap_or_else(|| Err(cancelled_error())).map(Loose::take)
    }
}

impl<N: Iterator<Item = io::Result<(u64, OsString)>>> Iterator for Named<N> {
    type Item = Entry;

    fn next(&mut self) -> Option<Entry> {
        loop {
            while let Some((_, name)) = self.batch.pop() {
                match self.ask(&name) {
                    // Gone since its name was read: not in the folder.
                    Err(error) if error.matches(gio::IOErrorEnum::NotFound) => {}
                    entry => return Some(entry),
                }
            }
            // Once: a reader that goes on past an error is to come to an end.
            if let Some(error) = self.failed.take() {
                return Some(Err(from_io(&error)));
            }
            while self.batch.len() < NAMES_AT_A_TIME {
                match self.names.next() {
                    Some(Ok(name)) => self.batch.push(name),
                    Some(Err(error)) => {
                        self.failed = Some(error);
                        break;
                    }
                    None => break,
                }
            }
            if self.batch.is_empty() && self.failed.is_none() {
                return None;
            }
            self.batch.sort_unstable_by_key(|(inode, _)| std::cmp::Reverse(*inode));
        }
    }
}

/// An error of the system's as GIO has them: [`to_io`] the other way round.
fn from_io(error: &io::Error) -> glib::Error {
    let code = error.raw_os_error().map_or(gio::IOErrorEnum::Failed, gio::io_error_from_errno);
    let said = error.to_string();
    // Without the number std puts after the system's words.
    glib::Error::new(code, said.rsplit_once(" (os error").map_or(&said, |(words, _)| words))
}

/// An error of a system call made here, as GIO would have handed it on: its code is what is
/// asked for ([`gio_code`]), and its words are what the user reads, with the file it is `about`,
/// if that needs saying. One made here already stays.
pub fn in_gios_words(error: io::Error, about: Option<&Path>) -> io::Error {
    if error.raw_os_error().is_none() {
        return error;
    }
    let said = from_io(&error);
    to_io(match (about, said.kind::<gio::IOErrorEnum>()) {
        (Some(about), Some(code)) => {
            glib::Error::new(code, &format!("{}: {}", about.display(), said.message()))
        }
        _ => said,
    })
}

/// A folder whose reading fails in the middle, as on a disk that is failing.
#[cfg(test)]
pub mod broken {
    use std::cell::RefCell;
    use std::ffi::OsString;
    use std::io;
    use std::path::{Path, PathBuf};

    type Name = io::Result<(u64, OsString)>;

    thread_local! {
        static BROKEN: RefCell<Option<(PathBuf, usize)>> = const { RefCell::new(None) };
    }

    /// Does `work` with the reading of `folder` failing on this thread after `count` names.
    pub fn during<T>(folder: &Path, count: usize, work: impl FnOnce() -> T) -> T {
        BROKEN.set(Some((folder.to_path_buf(), count)));
        let came = work();
        BROKEN.set(None);
        came
    }

    pub(super) fn after<N: Iterator<Item = Name>>(
        folder: &Path,
        names: N,
    ) -> impl Iterator<Item = Name> + use<N> {
        let count = BROKEN.with_borrow(|broken| {
            broken.as_ref().filter(|(broken, _)| broken == folder).map(|(_, count)| *count)
        });
        let failure = count.map(|_| Err(io::Error::from_raw_os_error(libc::EIO)));
        names.take(count.unwrap_or(usize::MAX)).chain(failure)
    }
}

impl Listing {
    /// The names passed over so far.
    pub fn passed_over(&self) -> &[OsString] {
        &self.passed_over
    }

    /// The file an entry of this listing is.
    pub fn child(&self, info: &gio::FileInfo) -> gio::File {
        self.folder.child(info.name())
    }
}

/// Each entry, or the error that ends the listing — after which there is nothing more to
/// ask: a cancelled read answers the same error again every time.
impl Iterator for Listing {
    type Item = Entry;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match self.entries.next()? {
                Ok(info) if !admitted(&self.folder, &info, &mut self.passed_over) => {}
                entry => return Some(entry),
            }
        }
    }
}

/// A [`Listing`] read on the main loop, a batch at a time.
pub struct ListingFuture {
    enumerator: gio::FileEnumerator,
    passed_over: Vec<OsString>,
}

/// [`listing`], asked on the main loop.
pub async fn listing_future(
    dir: &gio::File,
    attributes: &str,
    flags: gio::FileQueryInfoFlags,
    priority: glib::Priority,
) -> Result<ListingFuture, glib::Error> {
    let enumerator = dir.enumerate_children_future(&with_name(attributes), flags, priority).await?;
    Ok(ListingFuture { enumerator, passed_over: Vec::new() })
}

impl ListingFuture {
    /// Up to `count` entries more; none only at the end — a batch that held nothing but
    /// names passed over is followed by the next.
    pub async fn next_files(
        &mut self,
        count: i32,
        priority: glib::Priority,
    ) -> Result<Vec<gio::FileInfo>, glib::Error> {
        loop {
            let batch = self.enumerator.next_files_future(count, priority).await?;
            if batch.is_empty() {
                return Ok(batch);
            }
            let admitted: Vec<_> = batch
                .into_iter()
                .filter(|info| admitted(&self.enumerator.container(), info, &mut self.passed_over))
                .collect();
            if !admitted.is_empty() {
                return Ok(admitted);
            }
        }
    }
}

/// `attributes` and `standard::name`, which a listing's check reads.
fn with_name(attributes: &str) -> String {
    if attributes.is_empty() {
        "standard::name".to_string()
    } else {
        format!("standard::name,{attributes}")
    }
}

/// Whether an entry is let through, its name noted if not.
fn admitted(folder: &gio::File, info: &gio::FileInfo, passed_over: &mut Vec<OsString>) -> bool {
    let name = info.name();
    if can_be_a_name(name.as_os_str()) {
        return true;
    }
    tracing::warn!(
        folder = %folder.uri(),
        name = ?name,
        "Passed over an entry whose name no file can have"
    );
    passed_over.push(name.into_os_string());
    false
}

/// What is in a directory, as [`list_children`] gives it.
#[derive(Debug, Default)]
pub struct Children {
    /// Sorted by name.
    pub entries: Vec<Child>,
    /// What was passed over: see [`Listing`].
    pub passed_over: Vec<OsString>,
}

/// What is in a directory, sorted by name, links not followed, each with what a question
/// about it would say. On a server that is one round trip for all of them, where a question
/// apiece took as many as there are files: 300 of them 20 ms away took 6.7 s, and their
/// listing takes 0.04 s.
pub fn list_children(dir: &Path, cancellable: &gio::Cancellable) -> io::Result<Children> {
    #[cfg(test)]
    asked::note();
    let (before, above) = (crate::placed::last(), crate::placed::last_at(dir));
    let mut listing = listing(
        &file(dir),
        &format!("{QUERY_ATTRIBUTES},{TITLE_ATTRIBUTES}"),
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        cancellable,
    )
    .map_err(to_io)?;

    let mut entries = Vec::new();
    for info in &mut listing {
        let info = info.map_err(to_io)?;
        let name = info.name().into_os_string();
        let told = told(&info).map(|told| {
            // What has been put there since the listing began may not be what it tells of.
            let placed =
                Some(crate::placed::last_right_at(&dir.join(&name)).max(above).min(before));
            Info { placed, ..told }
        });
        entries.push(Child { name, titles: titles_of(&info), info: told });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Children { entries, passed_over: listing.passed_over })
}

/// What a listing says of an entry, where that is all [`query`] would say. What it leaves out
/// a caller would take for the answer: a file with no size for an empty one, a move with no
/// filesystem for one to another disk. And a volatile link is no link: see [`query`].
fn told(info: &gio::FileInfo) -> Option<Info> {
    let has = |attribute| info.has_attribute(attribute);
    if !may_be_known(info) {
        return None;
    }
    let enough = match info.file_type() {
        gio::FileType::Unknown => false,
        gio::FileType::Regular => has("standard::size") && has("time::modified"),
        gio::FileType::SymbolicLink => {
            has("standard::symlink-target") && !info.boolean("standard::is-volatile")
        }
        _ => true,
    };
    (enough && has("id::filesystem")).then(|| info_of(info))
}

/// Whether there is anything in a directory, what a [`Listing`] passes over included: by the
/// names alone, and no further than the first.
pub fn holds_anything(dir: &Path, cancellable: &gio::Cancellable) -> io::Result<bool> {
    let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
    let mut listing = listing(&file(dir), "", flags, cancellable).map_err(to_io)?;
    match listing.next() {
        Some(entry) => entry.map(|_| true).map_err(to_io),
        None => Ok(!listing.passed_over.is_empty()),
    }
}

/// How many paths of one far away folder are asked about one by one, before it is listed.
const ONE_BY_ONE: usize = 32;

/// [`query_titled`] for many paths, as those picked in a panel are. Where more than
/// [`ONE_BY_ONE`] of them are in one far away folder it is listed once, and answers for them:
/// a thousand photographs picked on a server were a thousand round trips. What the listing
/// does not answer for — a name that is not in it, too — is asked about by itself.
#[derive(Default)]
pub struct Picked {
    /// The folders to be listed, and what each held once it was.
    folders: HashMap<PathBuf, Option<Told>>,
}

/// What a folder's listing answers for, by name.
type Told = HashMap<OsString, (Info, Titles)>;

impl Picked {
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Self {
        Self::in_far(paths, is_far)
    }

    /// `far` says which folders are far away.
    fn in_far<'a>(paths: impl IntoIterator<Item = &'a Path>, far: impl Fn(&Path) -> bool) -> Self {
        let mut counts: HashMap<&Path, usize> = HashMap::new();
        for folder in paths.into_iter().filter_map(Path::parent) {
            *counts.entry(folder).or_default() += 1;
        }
        let crowded =
            counts.into_iter().filter(|(folder, count)| *count > ONE_BY_ONE && far(folder));
        Self { folders: crowded.map(|(folder, _)| (folder.to_path_buf(), None)).collect() }
    }

    /// What is at `path`, a link not followed.
    pub fn query_titled(
        &mut self,
        path: &Path,
        cancellable: &gio::Cancellable,
    ) -> io::Result<(Info, Titles)> {
        if let (Some(folder), Some(name)) = (path.parent(), path.file_name())
            && let Some(listed) = self.folders.get_mut(folder)
        {
            // One that cannot be listed answers for nothing: each is asked about, and says why.
            let listed = listed.get_or_insert_with(|| {
                let children = list_children(folder, cancellable).unwrap_or_default().entries;
                let told = |child: Child| Some((child.name, (child.info?, child.titles)));
                children.into_iter().filter_map(told).collect()
            });
            if let Some(told) = listed.get(name) {
                return Ok(told.clone());
            }
        }
        query_titled(path, false, cancellable)
    }

    /// [`Self::query_titled`], the titles left out.
    pub fn query(&mut self, path: &Path, cancellable: &gio::Cancellable) -> io::Result<Info> {
        self.query_titled(path, cancellable).map(|(info, _)| info)
    }
}

/// The [`Titles`] of one path.
pub fn titles(path: &Path, cancellable: &gio::Cancellable) -> io::Result<Titles> {
    let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
    reach_file(path, cancellable, move |file, cancellable| {
        file.query_info(TITLE_ATTRIBUTES, flags, Some(cancellable)).map(|info| titles_of(&info))
    })
}

fn titles_of(info: &gio::FileInfo) -> Titles {
    let string = |name: &str| info.attribute_string(name).map(|value| value.to_string());
    Titles {
        copy_name: string("standard::copy-name"),
        display_name: string("standard::display-name"),
    }
}

/// What `O_DIRECT` asks of every read and write: the buffer's address, the length and the file
/// offset all multiples of the device's logical block. 4096 covers both block sizes in
/// use (512 and 4096), and a buffer of a megabyte is a multiple of it.
pub const DIRECT_ALIGN: usize = 4096;

/// A buffer whose start is aligned for `O_DIRECT`.
///
/// `Vec<u8>` promises an alignment of 1, so the vector is over-allocated by one block
/// and the aligned window inside it is what gets used.
#[derive(Default)]
pub struct AlignedBuffer {
    storage: Vec<u8>,
    offset: usize,
    len: usize,
}

impl AlignedBuffer {
    pub fn new(len: usize) -> Self {
        let storage = vec![0u8; len + DIRECT_ALIGN];
        let offset = storage.as_ptr().align_offset(DIRECT_ALIGN);
        Self { storage, offset, len }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.storage[self.offset..self.offset + self.len]
    }

    /// Itself where it holds `len` bytes, or one that does.
    fn holding(self, len: usize) -> Self {
        if self.len >= len { self } else { Self::new(len) }
    }
}

/// A file opened for reading, as `std::io::Read`, with the `Cancellable` on every call.
///
/// `InputStream::into_read` would do for the reading itself, but it passes no
/// `Cancellable`, so a read stuck on a dead server could not be interrupted. A far away file is
/// read aside, into a block that goes there and back with the stream: what is left behind with
/// a read that was let go must not be the caller's.
pub struct Reader<'a> {
    /// `None` once a call on it was let go: it is where that call is.
    stream: Option<gio::FileInputStream>,
    far: bool,
    block: AlignedBuffer,
    cancellable: &'a gio::Cancellable,
}

impl io::Read for Reader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !self.far {
            let stream = self.stream.as_ref().ok_or_else(let_go)?;
            return stream.read(buffer, Some(self.cancellable)).map_err(to_io);
        }
        let wanted = buffer.len();
        let mut block = std::mem::take(&mut self.block).holding(wanted);
        let given = self.cancellable.clone();
        let (block, read) = self.aside(move |stream| {
            let read = stream.read(&mut block.as_mut_slice()[..wanted], Some(&given));
            (block, read)
        })?;
        self.block = block;
        let read = read.map_err(to_io)?;
        buffer[..read].copy_from_slice(&self.block.as_mut_slice()[..read]);
        Ok(read)
    }
}

impl Reader<'_> {
    /// Makes a call on the stream, on the helper thread.
    fn aside<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(&gio::FileInputStream) -> T + Send + 'static,
    ) -> io::Result<T> {
        let stream = Loose(self.stream.take().ok_or_else(let_go)?);
        let answer = aside::call_or(
            self.cancellable,
            move || {
                let stream = stream.take();
                let answer = work(&stream);
                (Loose(stream), answer)
            },
            |(stream, _)| {
                let _ = stream.take().close(Some(&cancelled()));
            },
        );
        let (stream, answer) = answer.ok_or_else(let_go)?;
        self.stream = Some(stream.take());
        Ok(answer)
    }

    /// The descriptor under the stream: there for a file of this machine's, `None` for one
    /// a gvfs backend reads.
    pub fn descriptor(&self) -> Option<std::os::fd::RawFd> {
        self.stream.as_ref().and_then(descriptor)
    }

    /// Has the kernel write out what of the file is not on the disk yet and forget what it has
    /// of it, so that it is read from the disk. Allowed on a file opened for reading.
    pub fn drop_from_cache(&mut self) -> io::Result<()> {
        let drop_it = |stream: &gio::FileInputStream| {
            let Some(fd) = descriptor(stream) else { return Ok(()) };
            // SAFETY: plain calls on a descriptor the stream owns and keeps open.
            unsafe {
                if libc::fdatasync(fd) != 0 {
                    return Err(io::Error::last_os_error());
                }
                libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED);
            }
            Ok(())
        };
        if self.far {
            self.aside(drop_it)?
        } else {
            drop_it(self.stream.as_ref().ok_or_else(let_go)?)
        }
    }
}

impl Drop for Reader<'_> {
    /// Dropped, the stream would be closed with no `Cancellable`, and a server that had stopped
    /// answering waited for after all. Waited for otherwise: a Windows share deletes no file
    /// that is still open, and a move deletes the source next.
    fn drop(&mut self) {
        if self.far && self.stream.is_some() {
            let given = self.cancellable.clone();
            let _ = self.aside(move |stream| {
                let _ = stream.close(Some(&given));
            });
        }
    }
}

/// The descriptor under a stream, where there is one.
fn descriptor(stream: &impl IsA<glib::Object>) -> Option<std::os::fd::RawFd> {
    use std::os::fd::AsRawFd;
    stream.dynamic_cast_ref::<gio_unix::FileDescriptorBased>().map(|based| based.as_raw_fd())
}

/// A `Cancellable` that is cancelled already.
fn cancelled() -> gio::Cancellable {
    let cancellable = gio::Cancellable::new();
    cancellable.cancel();
    cancellable
}

/// Opens the file at `path`, a link followed, for reading. Only a regular one: see [`open_file`].
pub fn read<'a>(path: &Path, cancellable: &'a gio::Cancellable) -> io::Result<Reader<'a>> {
    let far = is_far(path);
    let opened = reach_known(path, far, cancellable, |file, cancellable| {
        match file.path().filter(|_| file.is_native()) {
            Some(path) => open_file(&path, cancellable),
            None => file.read(Some(cancellable)),
        }
        .map(Loose)
    })?;
    let stream = Some(opened.take());
    Ok(Reader { stream, far, block: AlignedBuffer::default(), cancellable })
}

/// Opens the file the system has at `path` — if it is a regular one, which it may have been a
/// moment ago and not be now. A FIFO in its place has whoever opens it wait for a writer, for ever
/// and past any cancellation, and a device never comes to an end.
///
/// What is there is taken hold of first, which opens nothing and waits for nobody (`O_PATH`), and
/// that very thing is opened then, whatever has come to the path meanwhile. Not by opening it
/// without waiting (`O_NONBLOCK`), as a search does: a file that Samba has lent to a client is
/// refused so, where it is to be waited for until the client has let go of it.
fn open_file(
    path: &Path,
    cancellable: &gio::Cancellable,
) -> Result<gio::FileInputStream, glib::Error> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let held = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH).open(path);
    let held = held.map_err(|error| from_io(&error))?;
    let kind = held.metadata().map_err(|error| from_io(&error))?.file_type();
    if !kind.is_file() && !kind.is_dir() {
        return Err(not_a_file());
    }
    let itself = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd()));
    let opened = gio::File::for_path(&itself).read(Some(cancellable));
    opened.map_err(|error| named(error, &itself, path))
}

/// That what was to be read has no contents to read: it is no regular file, or not any more.
pub fn not_a_file() -> glib::Error {
    glib::Error::new(gio::IOErrorEnum::NotRegularFile, &tr!("it is not a regular file"))
}

/// A file opened for writing. A far away one is written aside, as it is read ([`Reader`]).
///
/// Its calls are waited for until `until`, and not until the operation is cancelled: that ends
/// the call, as GIO has it, but what is being written has to be finished with — its stream
/// closed, and the file deleted — and a stream left behind in a call cannot be.
/// ([`crate::aside::Patience`].)
pub struct Writer {
    /// `None` once a call on it was let go, or it is closed.
    stream: Option<gio::FileOutputStream>,
    far: bool,
    block: AlignedBuffer,
    until: gio::Cancellable,
}

impl Writer {
    /// Opens the file at `path` with `open`. A cancelled `cancellable` stops it beforehand; once
    /// asked for, it is waited for: a server that had made the file and was not listened to left
    /// an empty one that nobody knew of.
    fn open(
        path: &Path,
        cancellable: &gio::Cancellable,
        until: &gio::Cancellable,
        open: impl FnOnce(&gio::File, &gio::Cancellable) -> Result<gio::FileOutputStream, glib::Error>
        + Send
        + 'static,
    ) -> io::Result<Self> {
        if cancellable.is_cancelled() {
            return Err(let_go());
        }
        let far = is_far_itself(path);
        let opened = reach_known(path, far, until, |file, until| open(file, until).map(Loose))?;
        Ok(Writer {
            stream: Some(opened.take()),
            far,
            block: AlignedBuffer::default(),
            until: until.clone(),
        })
    }

    /// The descriptor under the stream: there for a file of this machine's, `None` for one
    /// a gvfs backend writes.
    pub fn descriptor(&self) -> Option<std::os::fd::RawFd> {
        self.stream.as_ref().and_then(descriptor)
    }

    /// Makes a call on the stream, on the helper thread where the file is far away.
    fn call<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(&gio::FileOutputStream) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        if !self.far {
            return work(self.stream.as_ref().ok_or_else(let_go)?);
        }
        let stream = Loose(self.stream.take().ok_or_else(let_go)?);
        let answer = aside::call_or(
            &self.until,
            move || {
                let stream = stream.take();
                let answer = work(&stream);
                (Loose(stream), answer)
            },
            |(stream, _)| {
                let _ = stream.take().close(Some(&cancelled()));
            },
        );
        let (stream, answer) = answer.ok_or_else(let_go)?;
        self.stream = Some(stream.take());
        answer
    }

    pub fn write_all(&mut self, bytes: &[u8], cancellable: &gio::Cancellable) -> io::Result<()> {
        fn write(
            stream: &gio::FileOutputStream,
            bytes: &[u8],
            cancellable: &gio::Cancellable,
        ) -> io::Result<()> {
            match stream.write_all(bytes, Some(cancellable)) {
                Ok((_, None)) => Ok(()),
                Ok((_, Some(error))) | Err(error) => Err(to_io(error)),
            }
        }
        if !self.far {
            return write(self.stream.as_ref().ok_or_else(let_go)?, bytes, cancellable);
        }
        let count = bytes.len();
        let mut block = std::mem::take(&mut self.block).holding(count);
        block.as_mut_slice()[..count].copy_from_slice(bytes);
        let given = cancellable.clone();
        self.block = self.call(move |stream| {
            write(stream, &block.as_mut_slice()[..count], &given).map(|()| block)
        })?;
        Ok(())
    }

    /// Waits until what is written is on the disk: the `data` alone, or all there is about the
    /// file. A gvfs stream has no descriptor, and its backend decides that itself.
    pub fn sync(&mut self, data: bool) -> io::Result<()> {
        self.call(move |stream| {
            let Some(fd) = descriptor(stream) else { return Ok(()) };
            // SAFETY: a descriptor the stream owns and keeps open until close.
            let done = unsafe { if data { libc::fdatasync(fd) } else { libc::fsync(fd) } };
            if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
        })
    }

    /// Completes the file, for the last call on it.
    pub fn close(&mut self, cancellable: &gio::Cancellable) -> io::Result<()> {
        let given = cancellable.clone();
        let closed = self.call(move |stream| stream.close(Some(&given)).map_err(to_io));
        self.stream = None;
        closed
    }

    /// Closes the file unfinished, for the last call on it: nothing if that is done already.
    ///
    /// On this machine with a cancelled `Cancellable`: the stream's finalizer would close it
    /// *normally*, completing the replacement with whatever had been written so far. Closed
    /// cancelled, GIO discards the temporary file and the old content stays (checked).
    ///
    /// On a server it is closed normally. The backend completes it either way, and going before
    /// it has would let the deletion that follows overtake it: a camera and WebDAV take the
    /// whole file up as it is closed, and one that came after its own deletion would stay.
    pub fn give_up(&mut self) {
        if self.stream.is_none() {
            return;
        }
        let how = if self.descriptor().is_some() { cancelled() } else { self.until.clone() };
        let _ = self.close(&how);
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.give_up();
    }
}

/// Opens `path` for writing its whole content anew.
///
/// `REPLACE_DESTINATION` makes a link at `path` be replaced by the file rather than
/// written through: without it GIO opens whatever the link points at, possibly far
/// outside the folder being copied into (checked on a local file). `PRIVATE` creates the
/// file 0600; the source's mode is applied after the content is complete.
///
/// A file that already exists is written aside by the backend and put in place on
/// `close` (locally: `.goutputstream-XXXXXX` and a `rename`). A new one is written under
/// its own name from the first byte — but a new file is made with [`create`], which says
/// whether it was made.
///
/// What was written so far must not go in the old one's place on a failure:
/// [`Writer::give_up`]. `until`: see [`Writer`].
pub fn replace(
    path: &Path,
    cancellable: &gio::Cancellable,
    until: &gio::Cancellable,
) -> io::Result<Writer> {
    let flags = gio::FileCreateFlags::PRIVATE | gio::FileCreateFlags::REPLACE_DESTINATION;
    Writer::open(path, cancellable, until, move |file, until| {
        file.replace(None, false, flags, Some(until))
    })
}

/// Writes `contents` as the whole of `file`, in the place of what is there. A link there is
/// replaced, as [`replace`] does it: a list of checksums saved over one was written into the
/// file it led to.
pub async fn write_whole(file: &gio::File, contents: Vec<u8>) -> Result<(), glib::Error> {
    let flags = gio::FileCreateFlags::REPLACE_DESTINATION;
    let written = file.replace_contents_future(contents, None, false, flags).await;
    written.map(|_| ()).map_err(|(_, error)| error)
}

/// Opens a new file at `path` for writing: `g_file_create`, 0600 as [`replace`] makes one.
/// Refused with `AlreadyExists` where anything is there already, a link included — which
/// is the point: a file this made is one nobody else had, and the only kind a copy that
/// fails may delete.
pub fn create(
    path: &Path,
    cancellable: &gio::Cancellable,
    until: &gio::Cancellable,
) -> io::Result<Writer> {
    Writer::open(path, cancellable, until, |file, until| {
        file.create(gio::FileCreateFlags::PRIVATE, Some(until))
    })
}

/// Renames within the same folder: `g_file_set_display_name`.
///
/// This, and not a move, is what renames a file on every backend. A move within one
/// folder is refused by mtp outright, and gphoto2 carries it out by downloading the file
/// and uploading it again under the new name.
///
/// Nothing is asked of the file it hands back. It used to be asked for its path, which an
/// `admin://` file does not have: in an administrator's place every rename reported a
/// failure after it had happened, and "Replace" on a folder left the folder hidden beside
/// itself. Where a renamed file has to be named, [`path_of`] names it.
///
/// **A name the disk takes for the one it has** — "Report.txt" for "report.txt" on FAT, exFAT,
/// NTFS — is refused by GLib as taken, by the file itself, and `rename(2)` says it is done and
/// does nothing (measured on a tmpfs with `casefold`, Linux 7.0). So there the file goes
/// through another name ([`respell`]).
pub fn rename_in_place(
    path: &Path,
    new_name: &str,
    cancellable: &gio::Cancellable,
) -> io::Result<()> {
    match set_name(path, new_name, cancellable) {
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && one_entry(path, &path.with_file_name(new_name), cancellable) =>
        {
            respell(path, new_name, cancellable)
        }
        result => result,
    }
}

/// `g_file_set_display_name`, and what it says.
fn set_name(path: &Path, new_name: &str, cancellable: &gio::Cancellable) -> io::Result<()> {
    let new_name = new_name.to_owned();
    reach_file(path, cancellable, move |file, cancellable| {
        file.set_display_name(&new_name, Some(cancellable)).map(drop)
    })
}

/// Whether `other`, a name in the folder of `path`, is only another spelling of `path`'s own, on
/// a disk that does not tell the two apart: one file by its number, and the folder lists nothing
/// called `other`. A hard link is one file as well, and its name is listed.
///
/// `false` where the backend gives a file no number.
pub fn one_entry(path: &Path, other: &Path, cancellable: &gio::Cancellable) -> bool {
    let (Some(folder), Some(name)) = (other.parent(), other.file_name()) else { return false };
    same_object(path, other, cancellable)
        && list_children(folder, cancellable)
            .is_ok_and(|listed| listed.entries.iter().all(|entry| entry.name != name))
}

/// Renames `path` to `new_name` through a name of its own between them. Whatever stands under
/// the new name by the second step is not written over; the file then has its old name back, and
/// where that fails too, what it is called is in the error.
fn respell(path: &Path, new_name: &str, cancellable: &gio::Cancellable) -> io::Result<()> {
    let between = temp_path_beside(path);
    let name_of = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    set_name(path, &name_of(&between), cancellable)?;
    let Err(error) = set_name(&between, new_name, cancellable) else { return Ok(()) };
    // Cancelled or not, and for as long as anything answers.
    let patience = aside::Patience::default();
    patience.begin();
    if rename_to(&between, path, patience.over()).is_ok() {
        return Err(error);
    }
    Err(io::Error::other(tr!(
        "\"{}\" could not be renamed, and is called \"{}\" now: {}",
        name_of(path),
        name_of(&between),
        error
    )))
}

/// A name nothing else holds, in the folder of `path`.
///
/// Used for what has to be put aside and possibly put back — a folder being replaced, a link
/// being swapped — so it never leaves the folder: a rename within one folder is the one rename
/// every backend performs properly ([`rename_to`]).
pub fn temp_path_beside(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let folder = path.parent().unwrap_or(Path::new("."));
    folder.join(format!(".grustyfm-tmp-{}-{}", std::process::id(), counter))
}

/// Renames `path` to `new_path`, which is in the same folder.
///
/// Through [`rename_in_place`] whenever the new name can be a display name, which is the
/// only rename every backend does properly. A name that is not UTF-8 cannot be one; such
/// names only occur on local disks, where [`move_to`] is a plain `rename(2)`.
pub fn rename_to(path: &Path, new_path: &Path, cancellable: &gio::Cancellable) -> io::Result<()> {
    match new_path.file_name().and_then(|name| name.to_str()) {
        Some(name) => rename_in_place(path, name, cancellable),
        None => move_to(path, new_path, cancellable),
    }
}

/// Moves `source` onto `target`, replacing a file or a link there, never following one.
///
/// `NO_FALLBACK_FOR_MOVE`: where the backend cannot move natively, this fails with
/// `NotSupported` instead of quietly copying and deleting — the caller has a copy engine
/// with progress, pause and cancel of its own to fall back to.
pub fn move_to(source: &Path, target: &Path, cancellable: &gio::Cancellable) -> io::Result<()> {
    move_with(source, target, gio::FileCopyFlags::OVERWRITE, cancellable)
}

fn move_with(
    source: &Path,
    target: &Path,
    flags: gio::FileCopyFlags,
    cancellable: &gio::Cancellable,
) -> io::Result<()> {
    let flags =
        flags | gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::NO_FALLBACK_FOR_MOVE;
    let far = is_far_itself(source) || is_far_itself(target);
    let (source, target) = (file(source), file(target));
    reach(far, cancellable, move |cancellable| {
        source.move_(&target, flags, Some(cancellable), None).map_err(to_io)
    })
}

/// Moves `source` to `target` only where nothing is there, never following a link: what
/// is there is not replaced, and the move fails with `AlreadyExists` — [`move_to`] without
/// its `OVERWRITE`. What a move goes by where nobody answered about anything in its place.
///
/// GIO looks before it renames, locally an `lstat`, so something that turns up between the
/// two is not seen; the window is that of one call, where it used to be the whole move.
pub fn move_new(source: &Path, target: &Path, cancellable: &gio::Cancellable) -> io::Result<()> {
    move_with(source, target, gio::FileCopyFlags::NONE, cancellable)
}

/// Deletes what is at `path`, a link as the link, a folder only when it is empty. By the path, and
/// so through a link on the way to it: what is inside a tree that was walked before goes through
/// [`crate::within`].
pub fn delete(path: &Path, cancellable: &gio::Cancellable) -> io::Result<()> {
    reach_file(path, cancellable, |file, cancellable| file.delete(Some(cancellable)))
}

/// Puts `path` into the wastebasket.
pub fn trash(path: &Path, cancellable: &gio::Cancellable) -> io::Result<()> {
    reach_file(path, cancellable, |file, cancellable| file.trash(Some(cancellable)))
}

/// `path` and everything under it, each folder after its contents and those by name — the
/// order a tree is deleted in, `g_file_delete` refusing a folder that is not empty. A link
/// is listed as a link and never walked into, wherever it points. Each comes with what was seen
/// of it, so that it is that and nothing else that goes ([`Info::is`]). `known` is what `path`
/// is, where that is known. `go_on` is asked before each entry is looked at; `false` ends the
/// walk with an error.
///
/// What an entry is, its folder's listing says. Only a folder is asked about again, right
/// before it is walked into: a link put in its place since would lead the walk out of the tree.
/// One put there after that does not lead the deletion out ([`crate::within`]).
///
/// A loop over a stack of its own: a folder comes off it twice, its contents put on it the
/// first time — the first on top — and itself listed the second. A call for each folder, as
/// it was, overflowed the thread's stack in a tree some thousands of folders deep.
pub fn contents_first(
    path: &Path,
    known: Option<Thing>,
    cancellable: &gio::Cancellable,
    mut go_on: impl FnMut() -> bool,
) -> io::Result<Vec<(PathBuf, Thing)>> {
    enum Visit {
        /// Not looked at yet, and what it is, where that is known.
        First(Option<Thing>),
        /// A folder whose contents are in the list by now.
        Last(Thing),
    }
    let mut entries = Vec::new();
    let mut stack = vec![(path.to_path_buf(), Visit::First(known))];
    while let Some((entry, visit)) = stack.pop() {
        let known = match visit {
            Visit::First(known) => known,
            Visit::Last(folder) => {
                entries.push((entry, folder));
                continue;
            }
        };
        if !go_on() {
            return Err(io::Error::other("cancelled"));
        }
        let thing = match known {
            Some(known) if known.kind != Kind::Dir => known,
            _ => query(&entry, false, cancellable)?.thing(),
        };
        if thing.kind == Kind::Dir {
            // What was passed over stays, and so does the folder: `g_file_delete` refuses
            // one that is not empty, and says so.
            let children = list_children(&entry, cancellable)?.entries;
            stack.push((entry.clone(), Visit::Last(thing)));
            stack.extend(children.into_iter().rev().map(|child| {
                (entry.join(&child.name), Visit::First(child.info.map(|info| info.thing())))
            }));
        } else {
            entries.push((entry, thing));
        }
    }
    Ok(entries)
}

/// Creates a directory and any missing parents; an existing directory is not an error.
pub fn make_dir_all(path: &Path, cancellable: &gio::Cancellable) -> io::Result<()> {
    let made = reach_through(path, cancellable, |file, cancellable| {
        file.make_directory_with_parents(Some(cancellable))
    });
    match made {
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && query(path, true, cancellable)?.kind == Kind::Dir =>
        {
            Ok(())
        }
        made => made,
    }
}

/// Makes the folder `path`, which must not be there yet — its parent must: anything
/// already in its place, a folder too, fails with `AlreadyExists` (`g_file_make_directory`).
pub fn make_dir(path: &Path, cancellable: &gio::Cancellable) -> io::Result<()> {
    reach_file(path, cancellable, |file, cancellable| file.make_directory(Some(cancellable)))
}

pub fn make_symlink(
    path: &Path,
    link_target: &Path,
    cancellable: &gio::Cancellable,
) -> io::Result<()> {
    let link_target = link_target.to_path_buf();
    reach_file(path, cancellable, move |file, cancellable| {
        file.make_symbolic_link(&link_target, Some(cancellable))
    })
}

/// Makes another name for the file at `source`. GIO has no call for it: `linkat` with no flags,
/// so a source that is a link is linked as itself, as `ln` does.
pub fn make_hard_link(
    source: &Path,
    link: &Path,
    cancellable: &gio::Cancellable,
) -> io::Result<()> {
    let (source, link) = (source.to_path_buf(), link.to_path_buf());
    reach(is_far_itself(&source) || is_far_itself(&link), cancellable, move |_| {
        std::fs::hard_link(source, link)
    })
}

/// `path` with every link on the way resolved: `realpath`.
pub fn real_path(path: &Path, cancellable: &gio::Cancellable) -> io::Result<PathBuf> {
    #[cfg(test)]
    asked::note();
    let path = path.to_path_buf();
    reach(is_far(&path), cancellable, move |_| path.canonicalize())
}

/// Sets the permission bits of `path` itself, never of what a link points at.
pub fn set_mode(path: &Path, mode: u32, cancellable: &gio::Cancellable) -> io::Result<()> {
    let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
    reach_file(path, cancellable, move |file, cancellable| {
        file.set_attribute_uint32("unix::mode", mode & 0o7777, flags, Some(cancellable))
    })
}

/// Gives `target` the extended attributes of `source`, and for a move its access control lists:
/// see [`crate::attributes`]. Nothing where either is a place the system has not mounted.
pub fn carry_attributes(
    source: &Path,
    target: &Path,
    carry: crate::modes::Carry,
    cancellable: &gio::Cancellable,
) -> io::Result<()> {
    if !file(source).is_native() || !file(target).is_native() {
        return Ok(());
    }
    let far = is_far(source) || is_far_itself(target);
    let (source, target) = (source.to_path_buf(), target.to_path_buf());
    reach(far, cancellable, move |_| crate::attributes::carry(&source, &target, carry))
}

/// Sets when a file or a folder was last changed — never a link, which has
/// [`set_link_modified`]: GIO sets the time of what a link points at, told not to follow it
/// or not (measured on GLib 2.88).
///
/// Two attributes, the seconds first. A backend that keeps whole seconds (sftp) refuses the
/// second one, and the time is set all the same; one that sets no times (WebDAV) refuses the
/// first, with `Unsupported`.
pub fn set_modified(path: &Path, when: Modified, cancellable: &gio::Cancellable) -> io::Result<()> {
    let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
    reach_file(path, cancellable, move |file, cancellable| {
        let asked = Some(cancellable);
        file.set_attribute_uint64("time::modified", when.seconds, flags, asked)?;
        if when.nanos != 0 {
            let _ = file.set_attribute_uint32("time::modified-nsec", when.nanos, flags, asked);
        }
        Ok(())
    })
}

/// Sets when the link at `path` was last changed, and not the file it points at: with the C
/// library's `utimensat`, since GIO cannot (see [`set_modified`]). `Unsupported` for a link
/// that is not a file of this machine's own.
pub fn set_link_modified(
    path: &Path,
    when: Modified,
    cancellable: &gio::Cancellable,
) -> io::Result<()> {
    if !file(path).is_native() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let link = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let accessed = libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT };
    let modified = libc::timespec {
        tv_sec: libc::time_t::try_from(when.seconds).map_err(io::Error::other)?,
        tv_nsec: when.nanos.into(),
    };
    let times = [accessed, modified];
    reach(is_far_itself(path), cancellable, move |_| {
        let (link, times) = (link.as_ptr(), times.as_ptr());
        // SAFETY: the path ends in a NUL and the two times are there for the call to read.
        let done =
            unsafe { libc::utimensat(libc::AT_FDCWD, link, times, libc::AT_SYMLINK_NOFOLLOW) };
        if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names a folder is listed as holding, and the error that ended it.
    fn listed(folder: &Path) -> (Vec<String>, Option<glib::Error>) {
        let never = never();
        let nofollow = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
        let mut names = Vec::new();
        for entry in listing(&file(folder), "standard::type", nofollow, &never).unwrap() {
            match entry {
                Ok(info) => names.push(info.name().to_string_lossy().into_owned()),
                Err(error) => return (names, Some(error)),
            }
        }
        (names, None)
    }

    /// GIO's enumerator ends where `readdir` fails and says nothing: four files of twenty were
    /// the whole folder.
    #[test]
    fn a_folder_that_could_not_be_read_to_its_end_says_so() {
        let tmp = tempfile::TempDir::new().unwrap();
        for n in 0..20 {
            std::fs::write(tmp.path().join(n.to_string()), b"").unwrap();
        }
        let (names, error) = listed(tmp.path());
        assert_eq!((names.len(), error), (20, None));

        let (names, error) = broken::during(tmp.path(), 4, || listed(tmp.path()));
        assert_eq!(names.len(), 4);
        assert_eq!(to_io(error.unwrap()).to_string(), "Input/output error");
        let children = broken::during(tmp.path(), 4, || list_children(tmp.path(), &never()));
        assert!(children.is_err());
        // Said once: what goes on past the error comes to the end.
        let entries = broken::during(tmp.path(), 4, || {
            let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
            let entries = listing(&file(tmp.path()), "standard::name", flags, &never()).unwrap();
            entries.take(100).map(|entry| entry.is_ok()).collect::<Vec<_>>()
        });
        assert_eq!(entries, [true, true, true, true, false]);
    }

    /// More names than are read at a time, and one of them gone before it is asked about.
    #[test]
    fn a_folder_of_any_size_is_listed_whole() {
        let tmp = tempfile::TempDir::new().unwrap();
        for n in 0..(2 * NAMES_AT_A_TIME + 1) {
            std::fs::write(tmp.path().join(n.to_string()), b"").unwrap();
        }
        assert_eq!(listed(tmp.path()).0.len(), 2 * NAMES_AT_A_TIME + 1);

        let names = ["1", "gone", "2"].map(|name| Ok((0, OsString::from(name))));
        let entries = Named {
            folder: file(tmp.path()),
            path: tmp.path().to_path_buf(),
            far: Vec::new(),
            attributes: "standard::name".to_owned(),
            flags: gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            cancellable: never(),
            names: names.into_iter(),
            batch: Vec::new(),
            failed: None,
        };
        assert_eq!(entries.map(|entry| entry.map(|_| ())).collect::<Vec<_>>(), [Ok(()), Ok(())]);
    }

    /// The mount point of a server in a folder of this machine's is asked about as a server is: a
    /// walk that comes to it while the server says nothing ends once it is cancelled.
    #[test]
    fn a_silent_server_in_a_folder_does_not_hold_a_walk() {
        let tmp = tempfile::TempDir::new().unwrap();
        for folder in ["a", "server", "z"] {
            std::fs::create_dir(tmp.path().join(folder)).unwrap();
        }
        let near = list_children(tmp.path(), &never()).unwrap().entries;
        let far = crate::mounts::pretended::mounted_at(&tmp.path().join("server"));
        assert_eq!(list_children(tmp.path(), &never()).unwrap().entries, near);
        drop(far);

        let _silent = crate::mounts::pretended::silent_at(&tmp.path().join("server"));
        let cancellable = never();
        let stop = cancellable.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            stop.cancel();
        });
        let began = std::time::Instant::now();
        assert!(is_cancelled(&list_children(tmp.path(), &cancellable).unwrap_err()));
        assert!(began.elapsed() < std::time::Duration::from_secs(5), "{:?}", began.elapsed());
    }

    /// In a folder that may be listed and not entered a file was of no kind, and so, for a copy, a
    /// Google document.
    #[test]
    fn what_may_not_be_looked_at_is_an_error_and_not_a_kind_of_its_own() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = tmp.path().join("listed");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, b"").unwrap();
        let mode = |mode| std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode));
        mode(0o444).unwrap();
        // The superuser may look at anything.
        let as_root = std::fs::symlink_metadata(&file).is_ok();
        let answer = query(&file, false, &never()).map_err(|error| error.kind());
        let children = list_children(&folder, &never()).unwrap().entries;
        mode(0o755).unwrap();

        if !as_root {
            assert_eq!(answer, Err(io::ErrorKind::PermissionDenied));
            assert_eq!(children.len(), 1);
            assert_eq!(children[0].info, None);
        }
    }

    /// The error's own words are GIO's, in the user's language, where it has any.
    #[test]
    fn a_folder_that_will_not_open_says_why_as_gio_does() {
        let tmp = tempfile::TempDir::new().unwrap();
        let missing = tmp.path().join("missing");
        let nofollow = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
        let error = listing(&file(&missing), "", nofollow, &never()).err().unwrap();
        assert!(error.matches(gio::IOErrorEnum::NotFound), "{error}");
        assert!(!error.to_string().contains("os error"), "{error}");
    }

    /// A tree deeper than recursion could go on a small stack is walked whole, each folder
    /// after its contents. Not deleted here: each deletion asks gvfs's metadata over the bus,
    /// and fifteen hundred of them took sixteen seconds.
    #[test]
    fn a_tree_of_any_depth_is_walked_contents_first() {
        use crate::utils::deep;
        let tmp = tempfile::TempDir::new().unwrap();
        let top = deep::tree(tmp.path());
        let walked = top.clone();
        let entries = deep::on_a_small_stack(move || {
            contents_first(&walked, None, &never(), || true).unwrap()
        });
        assert_eq!(entries.len(), deep::DEPTH + 1);
        assert!(entries[0].0.ends_with("leaf.txt"));
        assert_eq!(entries.last().unwrap().0, top);
    }

    /// Told apart by when they were made, whatever is written to the one that was seen; and
    /// where nobody keeps that, by what a thing that was only added to can have become.
    #[test]
    fn a_thing_is_known_from_another_in_its_place() {
        let at = |seconds| Some(Modified { seconds, nanos: 5 });
        let info = |kind, size, modified, created| Info {
            kind,
            size,
            symlink_target: None,
            mode: None,
            owner: None,
            fs_id: None,
            file_id: None,
            modified,
            created,
            names: None,
            placed: None,
        };
        for kind in [Kind::File, Kind::Dir, Kind::Symlink] {
            let seen = info(kind, 10, at(100), at(90));
            assert!(seen.is(&seen.thing()) && seen.is_unchanged(&seen.thing()));
            let written_to = info(kind, 3, at(200), at(90));
            assert!(written_to.is(&seen.thing()) && !written_to.still(&seen));
            assert_eq!(written_to.is_unchanged(&seen.thing()), kind == Kind::Dir);
            let another = info(kind, 10, at(100), at(91));
            assert!(!another.is(&seen.thing()) && !another.still(&seen), "{kind:?}");
            assert!(!info(Kind::Other, 10, at(100), at(90)).is(&seen.thing()));
        }

        // As a server has it: one of the two with no birth is enough.
        let seen = info(Kind::File, 10, at(100), None);
        for (size, modified, is_it) in
            [(10, at(100), true), (12, at(200), true), (9, at(200), false), (10, at(99), false)]
        {
            for created in [None, at(90)] {
                let now = info(Kind::File, size, modified, created);
                assert_eq!(now.is(&seen.thing()), is_it, "{now:?}");
            }
        }
        let folder = info(Kind::Dir, 10, at(100), None);
        assert!(info(Kind::Dir, 0, at(200), None).is(&folder.thing()));
        let link = info(Kind::Symlink, 10, at(100), None);
        assert!(!info(Kind::Symlink, 10, at(200), None).is(&link.thing()));
    }

    fn tmp() -> tempfile::TempDir {
        tempfile::TempDir::new().unwrap()
    }

    #[test]
    fn a_query_tells_the_kinds_apart() {
        let dir = tmp();
        let file_path = dir.path().join("f.txt");
        std::fs::write(&file_path, b"12345").unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("f.txt", &link).unwrap();

        let info = query(&file_path, false, &never()).unwrap();
        assert_eq!((info.kind, info.size), (Kind::File, 5));
        assert_eq!(query(&sub, false, &never()).unwrap().kind, Kind::Dir);

        let link_info = query(&link, false, &never()).unwrap();
        assert_eq!(link_info.kind, Kind::Symlink);
        assert_eq!(link_info.symlink_target.as_deref(), Some(Path::new("f.txt")));
        assert_eq!(query(&link, true, &never()).unwrap().kind, Kind::File);
    }

    /// Followed or not, a link that leads nowhere is still there — and still a link.
    #[test]
    fn a_broken_link_is_a_link_either_way() {
        let dir = tmp();
        let link = dir.path().join("broken");
        std::os::unix::fs::symlink("/nowhere/at/all", &link).unwrap();

        assert!(exists(&link, &never()));
        assert_eq!(query(&link, false, &never()).unwrap().kind, Kind::Symlink);
        assert_eq!(query(&link, true, &never()).unwrap().kind, Kind::Symlink);
    }

    /// Absent is the backend's answer that nothing is there, and only that: a look that
    /// failed otherwise — here a path through a file, which is no folder — answers nothing.
    #[test]
    fn absent_is_an_answer_not_a_failed_look() {
        let dir = tmp();
        let file = dir.path().join("f");
        std::fs::write(&file, b"").unwrap();
        let link = dir.path().join("broken");
        std::os::unix::fs::symlink("/nowhere/at/all", &link).unwrap();

        assert!(absent(&dir.path().join("missing"), &never()));
        assert!(!absent(&file, &never()));
        assert!(!absent(&link, &never()));
        let through_a_file = file.join("inside");
        assert!(query(&through_a_file, false, &never()).is_err());
        assert!(!absent(&through_a_file, &never()));
    }

    #[test]
    fn a_missing_path_is_not_found() {
        let error = query(Path::new("/nowhere/at/all"), false, &never()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(gio_code(&error), Some(gio::IOErrorEnum::NotFound));
        assert!(!exists(Path::new("/nowhere/at/all"), &never()));
    }

    /// A call to a far away place that never comes back is let go once it is cancelled — here the
    /// opening of a FIFO nobody writes to — and says that it was cancelled. What it was made on
    /// goes with it: the next call is made all the same.
    #[test]
    fn a_far_call_that_never_ends_is_let_go() {
        let dir = tmp();
        let _far = crate::mounts::pretended::mounted_at(dir.path());
        let fifo = dir.path().join("fifo");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: the path ends in a NUL.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);

        let cancellable = gio::Cancellable::new();
        let later = cancellable.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            later.cancel();
        });
        let opened = fifo.clone();
        let error = reach(true, &cancellable, move |_| std::fs::File::open(opened)).err();
        let error = error.expect("a FIFO nobody writes to was opened");
        assert!(is_cancelled(&error), "{error}");
        assert!(exists(&fifo, &never()));

        // It ends after all, so that the test leaves no thread behind in it.
        drop(std::fs::OpenOptions::new().write(true).open(&fifo).unwrap());
    }

    /// A pipe where a file was a moment ago is neither waited for nor read, near or far away; and
    /// what refuses to be opened is named by its own name.
    #[test]
    fn a_pipe_is_not_opened_as_a_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp();
        let fifo = dir.path().join("fifo");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: the path ends in a NUL.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();

        // On a thread of its own, so that a wait for ever fails the test rather than hangs it.
        let refused = |path: &Path, far: bool| {
            let (path, folder) = (path.to_path_buf(), dir.path().to_path_buf());
            let (sender, answer) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _far = far.then(|| crate::mounts::pretended::mounted_at(&folder));
                let error = read(&path, &never()).err().map(|error| gio_code(&error));
                sender.send(error).ok();
            });
            answer.recv_timeout(std::time::Duration::from_secs(5)).expect("the pipe was waited for")
        };
        for (path, far) in [(&fifo, false), (&fifo, true), (&link, false)] {
            assert_eq!(refused(path, far), Some(Some(gio::IOErrorEnum::NotRegularFile)), "{far}");
        }

        let closed = dir.path().join("closed");
        std::fs::write(&closed, b"x").unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root may read it all the same.
        if let Err(error) = read(&closed, &never()) {
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(!error.to_string().contains("/proc/"), "{error}");
        }
        assert_eq!(
            read(&dir.path().join("gone"), &never()).err().unwrap().kind(),
            io::ErrorKind::NotFound
        );
    }

    /// A stream is read, written and closed aside as it is directly, block by block.
    #[test]
    fn a_far_file_is_written_and_read_whole() {
        use io::Read;
        let dir = tmp();
        let _far = crate::mounts::pretended::mounted_at(dir.path());
        let path = dir.path().join("f");
        let nobody = never();
        let content: Vec<u8> = (0..100_000u32).map(|n| (n % 251) as u8).collect();

        let mut writer = create(&path, &nobody, &nobody).unwrap();
        for block in content.chunks(7_000) {
            writer.write_all(block, &nobody).unwrap();
        }
        writer.sync(false).unwrap();
        writer.close(&nobody).unwrap();
        assert_eq!(
            create(&path, &nobody, &nobody).err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );

        let mut read_back = Vec::new();
        read(&path, &nobody).unwrap().read_to_end(&mut read_back).unwrap();
        assert!(read_back == content, "{} bytes of {}", read_back.len(), content.len());
        let listed = list_children(dir.path(), &nobody).unwrap().entries;
        assert_eq!(listed.iter().map(|child| &child.name).collect::<Vec<_>>(), ["f"]);
    }

    /// What the walks and the plan of a copy go by instead of a question about each entry.
    #[test]
    fn a_listing_says_of_each_entry_what_a_question_about_it_would() {
        let dir = tmp();
        std::fs::write(dir.path().join("file"), b"12345").unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        std::os::unix::fs::symlink("folder", dir.path().join("link")).unwrap();
        std::os::unix::fs::symlink("nowhere", dir.path().join("broken")).unwrap();
        let path = std::ffi::CString::new(dir.path().join("fifo").as_os_str().as_bytes()).unwrap();
        // SAFETY: a path that ends in a NUL.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);

        let children = list_children(dir.path(), &never()).unwrap().entries;
        assert_eq!(children.len(), 5);
        for child in children {
            let asked = query(&dir.path().join(&child.name), false, &never()).unwrap();
            assert_eq!(child.info, Some(asked), "{:?}", child.name);
        }
    }

    /// Whatever a backend's listing leaves out has the entry asked about by itself: taken as
    /// it is, a file with no size said would pass for an empty one.
    #[test]
    fn a_listing_that_does_not_say_enough_is_not_gone_by() {
        let whole = |kind| {
            let info = gio::FileInfo::new();
            info.set_file_type(kind);
            info.set_size(5);
            info.set_attribute_uint64("time::modified", 1);
            info.set_attribute_string("id::filesystem", "sftp:host=example-server");
            info.set_symlink_target("there");
            info
        };
        let without = |kind, attribute: &str| {
            let info = whole(kind);
            info.remove_attribute(attribute);
            told(&info)
        };
        use gio::FileType as T;
        for kind in [T::Regular, T::Directory, T::SymbolicLink, T::Special] {
            assert!(told(&whole(kind)).is_some(), "{kind:?}");
            assert_eq!(without(kind, "id::filesystem"), None, "{kind:?}");
        }
        assert_eq!(told(&whole(T::Unknown)), None);
        assert_eq!(without(T::Regular, "standard::size"), None);
        assert_eq!(without(T::Regular, "time::modified"), None);
        assert_eq!(without(T::SymbolicLink, "standard::symlink-target"), None);
        assert!(without(T::Directory, "standard::size").is_some());

        let volatile = whole(T::SymbolicLink);
        volatile.set_attribute_boolean("standard::is-volatile", true);
        assert_eq!(told(&volatile), None);
    }

    #[test]
    fn a_walk_asks_about_folders_and_not_about_the_files_in_them() {
        let dir = tmp();
        let walk = |files: usize| {
            let tree = dir.path().join(files.to_string());
            std::fs::create_dir_all(tree.join("inner")).unwrap();
            for n in 0..files {
                std::fs::write(tree.join(format!("inner/{n}")), b"").unwrap();
            }
            let (asked, entries) =
                asked::by(|| contents_first(&tree, None, &never(), || true).unwrap());
            assert_eq!(entries.len(), files + 2);
            asked
        };
        assert_eq!((walk(5), walk(50)), (4, 4));
    }

    /// Whether each backend's listing says of an entry what a question about it does, field by
    /// field. A move deletes the original only while its size and date are what the plan has,
    /// which is the listing's word now: said otherwise, the originals would all stay.
    ///
    /// ```text
    /// GRUSTYFM_GVFS_DIR="/run/user/1000/gvfs/sftp:host=…/folder" \
    ///   cargo test listing_probe -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore]
    fn listing_probe() {
        let base = std::env::var("GRUSTYFM_GVFS_DIR").expect("set GRUSTYFM_GVFS_DIR to a folder");
        let children = list_children(Path::new(&base), &never()).unwrap().entries;
        assert!(!children.is_empty(), "nothing to compare in {base}");
        let mut said = 0;
        for child in &children {
            let (info, titles) =
                query_titled(&Path::new(&base).join(&child.name), false, &never()).unwrap();
            assert_eq!(child.titles, titles, "{:?}", child.name);
            match &child.info {
                Some(told) => {
                    assert_eq!(told, &info, "{:?}", child.name);
                    said += 1;
                }
                None => println!("{:?} is asked about: {info:?}", child.name),
            }
        }
        println!("the listing said enough of {said} of {}", children.len());
    }

    /// Picked by the dozen on a server, files are looked at in their folder's listing; one that
    /// is not in it is asked about, and says it is not there.
    #[test]
    fn many_picked_in_one_far_folder_take_one_listing() {
        let dir = tmp();
        let paths: Vec<PathBuf> = (0..100).map(|n| dir.path().join(n.to_string())).collect();
        for path in &paths {
            std::fs::write(path, b"12").unwrap();
        }
        let ask = |count: usize, far: bool| {
            let paths = || paths[..count].iter().map(PathBuf::as_path);
            let mut picked = Picked::in_far(paths(), |_| far);
            let all =
                asked::by(|| paths().all(|path| picked.query(path, &never()).unwrap().size == 2));
            assert!(all.1);
            all.0
        };
        assert_eq!(ask(100, true), 1);
        assert_eq!(ask(100, false), 100, "a folder of this machine's was listed for them");
        assert_eq!(ask(3, true), 3, "a folder was listed for a few files");

        let mut picked = Picked::in_far(paths.iter().map(PathBuf::as_path), |_| true);
        let gone = picked.query(&dir.path().join("gone"), &never()).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_folder_that_holds_anything_says_so() {
        let dir = tmp();
        assert!(!holds_anything(dir.path(), &never()).unwrap());
        std::os::unix::fs::symlink("nowhere", dir.path().join("broken")).unwrap();
        assert!(holds_anything(dir.path(), &never()).unwrap());
        assert!(holds_anything(&dir.path().join("gone"), &never()).is_err());
    }

    #[test]
    fn a_cancelled_call_says_so() {
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        let error = query(Path::new("/"), false, &cancellable).unwrap_err();
        assert!(is_cancelled(&error));
    }

    #[test]
    fn names_come_back_sorted() {
        let dir = tmp();
        for name in ["b", "a", "c"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let children = list_children(dir.path(), &never()).unwrap();
        let names: Vec<_> = children.entries.into_iter().map(|child| child.name).collect();
        assert_eq!(names, vec!["a", "b", "c"]);
        assert!(children.passed_over.is_empty());
    }

    /// A name an archive or a server may list and no file can have is not one; anything
    /// else is, dots and all.
    #[test]
    fn a_name_that_would_lead_elsewhere_is_no_name() {
        for name in ["a", ".hidden", "..a", "a..", "...", "a b", "naïve", "a\\b"] {
            assert!(can_be_a_name(std::ffi::OsStr::new(name)), "{name:?} was refused");
        }
        for name in ["", ".", "..", "a/b", "/etc", "dir/", "../x"] {
            assert!(!can_be_a_name(std::ffi::OsStr::new(name)), "{name:?} was let through");
        }
    }

    /// A link inside the tree to a folder outside it: the link goes, the folder stays.
    #[test]
    fn deleting_a_tree_does_not_follow_links_out_of_it() {
        let dir = tmp();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"keep").unwrap();

        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("inner")).unwrap();
        std::fs::write(tree.join("inner/x.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("link")).unwrap();

        crate::within::delete_tree(&tree, &never(), || ()).unwrap();

        assert!(!tree.exists());
        assert!(outside.join("keep.txt").exists());
    }

    #[test]
    fn making_a_directory_that_exists_is_not_an_error() {
        let dir = tmp();
        let nested = dir.path().join("a/b/c");
        make_dir_all(&nested, &never()).unwrap();
        make_dir_all(&nested, &never()).unwrap();
        assert!(nested.is_dir());
    }

    #[test]
    fn making_a_directory_over_a_file_is() {
        let dir = tmp();
        let path = dir.path().join("f");
        std::fs::write(&path, b"").unwrap();
        assert!(make_dir_all(&path, &never()).is_err());
    }

    #[test]
    fn one_filesystem_and_one_file_are_recognised() {
        let dir = tmp();
        let a = dir.path().join("a");
        std::fs::write(&a, b"").unwrap();
        let hard = dir.path().join("hard");
        std::fs::hard_link(&a, &hard).unwrap();
        let other = dir.path().join("other");
        std::fs::write(&other, b"").unwrap();

        assert!(same_filesystem(&a, dir.path(), &never()));
        assert!(same_file(&a, &hard, &never()));
        assert!(!same_file(&a, &other, &never()));
        // Decided before anything is asked: a query would reach for the admin backend.
        if let Some(admin) = crate::admin::path_of(dir.path()) {
            assert!(!same_filesystem(&a, &admin, &never()));
        }
    }

    #[test]
    fn an_administrators_place_is_its_admin_file() {
        let Some(admin) = crate::admin::path_of(Path::new("/etc/a b")) else { return };
        assert_eq!(file(&admin).uri(), "admin:///etc/a%20b");
        assert_eq!(file(Path::new("/etc/a b")).uri(), "file:///etc/a%20b");
    }

    /// What a rename or a listing hands back in an administrator's place has no path of its
    /// own; it is named by the place that stands in for one. A rename there asked for the
    /// path, and reported a failure after the file had been renamed.
    #[test]
    fn a_file_of_an_administrators_place_is_named_by_the_place() {
        let Some(admin) = crate::admin::path_of(Path::new("/etc/a b")) else { return };
        let file = file(&admin);

        assert_eq!(path_of(&file), Some(admin.clone()));
        assert_eq!(path_of(&file.child("c")), Some(admin.join("c")));
    }

    #[test]
    fn a_rename_in_place_keeps_the_folder() {
        let dir = tmp();
        let a = dir.path().join("a.txt");
        std::fs::write(&a, b"content").unwrap();

        rename_in_place(&a, "b.txt", &never()).unwrap();

        assert!(!a.exists());
        assert_eq!(std::fs::read(dir.path().join("b.txt")).unwrap(), b"content");
    }

    /// Every name in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let listed = list_children(dir, &never()).unwrap().entries;
        listed.iter().map(|entry| entry.name.to_string_lossy().into_owned()).collect()
    }

    /// Another name of one file is taken all the same, on a disk that tells the two apart: a
    /// hard link is one file with this one, and a step by way of a third name would put it over.
    #[test]
    fn a_hard_link_is_no_other_spelling_of_a_name() {
        let dir = tmp();
        let (a, b) = (dir.path().join("report"), dir.path().join("Report"));
        std::fs::write(&a, b"one file").unwrap();
        assert!(!one_entry(&a, &b, &never()), "there is no such name");
        std::fs::hard_link(&a, &b).unwrap();

        assert!(!one_entry(&a, &b, &never()));
        let error = rename_in_place(&a, "Report", &never()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(names(dir.path()), ["Report", "report"]);
    }

    #[test]
    fn a_rename_by_way_of_another_name_leaves_nothing_under_it() {
        let dir = tmp();
        let a = dir.path().join("a.txt");
        std::fs::write(&a, b"content").unwrap();
        respell(&a, "b.txt", &never()).unwrap();
        assert_eq!(names(dir.path()), ["b.txt"]);

        // Refused at the second step: the old name back, and what was there as it was.
        std::fs::write(&a, b"another").unwrap();
        let error = respell(&a, "b.txt", &never()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(names(dir.path()), ["a.txt", "b.txt"]);
        assert_eq!(std::fs::read(&a).unwrap(), b"another");
        assert_eq!(std::fs::read(dir.path().join("b.txt")).unwrap(), b"content");
    }

    /// On a disk that does not tell the case of letters: see `casefold_probe` in
    /// [`crate::copy_manager`], which this is run with.
    #[test]
    #[ignore]
    fn casefold_probe_of_renames() {
        let base = PathBuf::from(std::env::var("GRUSTYFM_CASEFOLD_DIR").unwrap()).join("renames");
        std::fs::create_dir(&base).unwrap();
        for folder in [false, true] {
            let path = base.join("отчёт");
            if folder {
                std::fs::create_dir_all(path.join("inside")).unwrap();
            } else {
                std::fs::write(&path, b"content").unwrap();
            }
            rename_in_place(&path, "Отчёт", &never()).unwrap();
            assert_eq!(names(&base), ["Отчёт"]);
            // And another file is another file, however it is spelled.
            std::fs::write(base.join("other"), b"").unwrap();
            let error = rename_in_place(&base.join("other"), "ОТЧЁТ", &never()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(names(&base), ["other", "Отчёт"]);
            for name in ["other", "Отчёт"] {
                let path = base.join(name);
                let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir_all(&path));
            }
        }
    }

    /// Saved over a link, a file takes the link's place; what the link led to is another file.
    #[test]
    fn a_file_written_whole_replaces_a_link_and_not_what_it_leads_to() {
        let dir = tmp();
        let (report, link) = (dir.path().join("report"), dir.path().join("a.sha256"));
        std::fs::write(&report, b"the report").unwrap();
        std::os::unix::fs::symlink(&report, &link).unwrap();

        let context = glib::MainContext::new();
        for text in [b"a digest", b"and more"] {
            context
                .with_thread_default(|| {
                    context.block_on(write_whole(&gio::File::for_path(&link), text.to_vec()))
                })
                .unwrap()
                .unwrap();
            assert_eq!(std::fs::read(&link).unwrap(), text);
        }

        assert!(!link.is_symlink());
        assert_eq!(std::fs::read(&report).unwrap(), b"the report");
    }

    #[test]
    fn a_file_reads_through_to_its_end() {
        use std::io::Read;
        let dir = tmp();
        let path = dir.path().join("f");
        std::fs::write(&path, b"some content").unwrap();

        let mut content = Vec::new();
        read(&path, &never()).unwrap().read_to_end(&mut content).unwrap();
        assert_eq!(content, b"some content");
    }

    #[test]
    fn the_mode_is_set_on_the_path_itself() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp();
        let path = dir.path().join("f");
        std::fs::write(&path, b"").unwrap();

        set_mode(&path, 0o100640, &never()).unwrap();

        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777, 0o640);
        assert_eq!(query(&path, false, &never()).unwrap().mode.map(|m| m & 0o7777), Some(0o640));
    }
}
