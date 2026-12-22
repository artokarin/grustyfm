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
//! Every function here blocks and is meant for the thread pool, except where a caller on
//! the main thread uses GIO's own `*_future` variant instead.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use gio::prelude::*;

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
}

impl Info {
    /// Whether what is at a place now is still what was `seen` there: the same kind, and the
    /// same date — of a file the same size too, of a link the same target. What an answer was
    /// about may be gone by the time it is acted on, and something else be in its place.
    ///
    /// Not by [`Self::file_id`]: FAT and exFAT keep no inode numbers, and the kernel makes a
    /// new one up whenever it reads the file's entry again. A folder tells of what is right in
    /// it alone: a file added in a folder below changes that folder's date.
    pub fn still(&self, seen: &Info) -> bool {
        self.kind == seen.kind
            && self.modified == seen.modified
            && (self.kind == Kind::Dir
                || (self.size == seen.size && self.symlink_target == seen.symlink_target))
    }
}

/// When something was last changed: unix seconds, and the part of the second in nanoseconds,
/// which is 0 where the backend keeps none (sftp). Two places are compared by the seconds
/// ([`crate::merge`]), one file with itself by both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Modified {
    pub seconds: u64,
    pub nanos: u32,
}

const QUERY_ATTRIBUTES: &str = "standard::type,standard::size,standard::symlink-target,\
                                standard::is-volatile,unix::mode,unix::uid,unix::gid,\
                                id::filesystem,id::file,time::modified,\
                                time::modified-usec,time::modified-nsec";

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
pub fn query(
    path: &Path,
    follow: bool,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<Info> {
    query_info(path, follow, QUERY_ATTRIBUTES, cancellable).map(|info| info_of(&info))
}

/// [`query`], and what the backend calls the entry besides its name — [`Titles`] — in the
/// same round trip.
pub fn query_titled(
    path: &Path,
    follow: bool,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<(Info, Titles)> {
    let attributes = format!("{QUERY_ATTRIBUTES},{TITLE_ATTRIBUTES}");
    let info = query_info(path, follow, &attributes, cancellable)?;
    Ok((info_of(&info), titles_of(&info)))
}

/// The backend's answer about `path`, a volatile link followed: see [`query`].
fn query_info(
    path: &Path,
    follow: bool,
    attributes: &str,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<gio::FileInfo> {
    let flags = if follow {
        gio::FileQueryInfoFlags::NONE
    } else {
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS
    };
    let info = file(path).query_info(attributes, flags, cancellable).map_err(to_io)?;

    if !follow
        && info.file_type() == gio::FileType::SymbolicLink
        && info.boolean("standard::is-volatile")
    {
        return query_info(path, true, attributes, cancellable);
    }
    Ok(info)
}

fn info_of(info: &gio::FileInfo) -> Info {
    let kind = match info.file_type() {
        gio::FileType::Regular => Kind::File,
        gio::FileType::Directory => Kind::Dir,
        gio::FileType::SymbolicLink => Kind::Symlink,
        _ => Kind::Other,
    };
    let string = |name: &str| info.attribute_string(name).map(|value| value.to_string());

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
        modified: info.has_attribute("time::modified").then(|| Modified {
            seconds: info.attribute_uint64("time::modified"),
            // smb says microseconds and no nanoseconds; an attribute not there reads as 0.
            nanos: match info.attribute_uint32("time::modified-nsec") {
                0 => info.attribute_uint32("time::modified-usec").saturating_mul(1_000),
                nanos => nanos,
            },
        }),
    }
}

/// Whether anything — a broken link included — is at `path`.
pub fn exists(path: &Path) -> bool {
    query(path, false, None).is_ok()
}

/// Whether the backend answered that nothing is at `path` — a broken link is something.
///
/// Not `!exists`: that takes every failed look for an answer, and a look fails for more
/// reasons than absence — a server timing out, a `stat` refused. What a decision to delete
/// or to write over rests on is this answer, and nothing short of it: a copy that took a
/// file it could not look at for one it had made deleted the file when it failed.
pub fn absent(path: &Path, cancellable: Option<&gio::Cancellable>) -> bool {
    query(path, false, cancellable).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Whether `path` is a directory itself — a link to one is not.
pub fn is_dir(path: &Path) -> bool {
    query(path, false, None).is_ok_and(|info| info.kind == Kind::Dir)
}

/// Whether `path` leads to a directory, a link to one included — `Path::is_dir`, which an
/// administrator's place cannot answer (see [`crate::admin`]).
pub fn leads_to_dir(path: &Path) -> bool {
    query(path, true, None).is_ok_and(|info| info.kind == Kind::Dir)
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
pub fn same_filesystem(a: &Path, b: &Path) -> bool {
    if crate::admin::is_admin(a) != crate::admin::is_admin(b) {
        return false;
    }
    match (query(a, false, None), query(b, false, None)) {
        (Ok(a), Ok(b)) => a.fs_id.is_some() && a.fs_id == b.fs_id,
        _ => false,
    }
}

/// Whether both paths name one and the same object, following links as `metadata` does.
///
/// Locally `id::file` is the device and inode, which catches a hard link and a path taken
/// through a symbolic link. gvfs backends mostly leave it unset; there the URIs are
/// compared, which is all the backend lets anyone see.
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (query(a, true, None), query(b, true, None)) {
        (Ok(ia), Ok(ib)) => match (ia.file_id, ib.file_id) {
            (Some(x), Some(y)) => x == y,
            _ => file(a).uri() == file(b).uri(),
        },
        _ => false,
    }
}

/// One entry of a directory, as a walk over it needs to know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Child {
    /// The name the path is made of. On Google Drive that is the object's id
    /// (`1AbC-dEfGhIj…`), not anything the user ever typed.
    pub name: OsString,
    pub titles: Titles,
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
    enumerator: gio::FileEnumerator,
    cancellable: Option<gio::Cancellable>,
    passed_over: Vec<OsString>,
}

/// Lists `dir` with `attributes` — `standard::name` among them whatever is asked. The
/// cancellable reaches each entry's read too, which gio-rs's own iterator does not pass on.
#[allow(clippy::disallowed_methods)]
pub fn listing(
    dir: &gio::File,
    attributes: &str,
    flags: gio::FileQueryInfoFlags,
    cancellable: Option<&gio::Cancellable>,
) -> Result<Listing, glib::Error> {
    let enumerator = dir.enumerate_children(&with_name(attributes), flags, cancellable)?;
    Ok(Listing { enumerator, cancellable: cancellable.cloned(), passed_over: Vec::new() })
}

impl Listing {
    /// The names passed over so far.
    pub fn passed_over(&self) -> &[OsString] {
        &self.passed_over
    }

    /// The file an entry of this listing is.
    pub fn child(&self, info: &gio::FileInfo) -> gio::File {
        self.enumerator.child(info)
    }
}

/// Each entry, or the error that ends the listing — after which there is nothing more to
/// ask: a cancelled read answers the same error again every time.
impl Iterator for Listing {
    type Item = Result<gio::FileInfo, glib::Error>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match self.enumerator.next_file(self.cancellable.as_ref()) {
                Ok(Some(info)) => {
                    if admitted(&self.enumerator, &info, &mut self.passed_over) {
                        return Some(Ok(info));
                    }
                }
                Ok(None) => return None,
                Err(error) => return Some(Err(error)),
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
#[allow(clippy::disallowed_methods)]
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
                .filter(|info| admitted(&self.enumerator, info, &mut self.passed_over))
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
fn admitted(
    enumerator: &gio::FileEnumerator,
    info: &gio::FileInfo,
    passed_over: &mut Vec<OsString>,
) -> bool {
    let name = info.name();
    if can_be_a_name(name.as_os_str()) {
        return true;
    }
    tracing::warn!(
        folder = %enumerator.container().uri(),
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

impl Children {
    /// Whether the directory holds nothing at all, what was passed over included.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.passed_over.is_empty()
    }
}

/// What is in a directory, sorted by name, links not followed.
pub fn list_children(dir: &Path, cancellable: Option<&gio::Cancellable>) -> io::Result<Children> {
    let mut listing = listing(
        &file(dir),
        TITLE_ATTRIBUTES,
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        cancellable,
    )
    .map_err(to_io)?;

    let mut entries = Vec::new();
    for info in &mut listing {
        let info = info.map_err(to_io)?;
        entries.push(Child { name: info.name().into_os_string(), titles: titles_of(&info) });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Children { entries, passed_over: listing.passed_over })
}

/// The [`Titles`] of one path.
pub fn titles(path: &Path, cancellable: Option<&gio::Cancellable>) -> io::Result<Titles> {
    let info = file(path)
        .query_info(TITLE_ATTRIBUTES, gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, cancellable)
        .map_err(to_io)?;
    Ok(titles_of(&info))
}

fn titles_of(info: &gio::FileInfo) -> Titles {
    let string = |name: &str| info.attribute_string(name).map(|value| value.to_string());
    Titles {
        copy_name: string("standard::copy-name"),
        display_name: string("standard::display-name"),
    }
}

/// A file opened for reading, as `std::io::Read`, with the `Cancellable` on every call.
///
/// `InputStream::into_read` would do for the reading itself, but it passes no
/// `Cancellable`, so a read stuck on a dead server could not be interrupted.
pub struct Reader<'a> {
    stream: gio::FileInputStream,
    cancellable: Option<&'a gio::Cancellable>,
}

impl io::Read for Reader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buffer, self.cancellable).map_err(to_io)
    }
}

impl Reader<'_> {
    /// The descriptor under the stream: there for a file of this machine's, `None` for one
    /// a gvfs backend reads.
    pub fn descriptor(&self) -> Option<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd;
        self.stream
            .dynamic_cast_ref::<gio_unix::FileDescriptorBased>()
            .map(|based| based.as_raw_fd())
    }
}

pub fn read<'a>(path: &Path, cancellable: Option<&'a gio::Cancellable>) -> io::Result<Reader<'a>> {
    let stream = file(path).read(cancellable).map_err(to_io)?;
    Ok(Reader { stream, cancellable })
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
/// **The stream must be closed, never merely dropped, on a failure**: its finalizer
/// closes it normally, which completes the replacement with whatever was written so far.
/// Cancel the `Cancellable` and then close — GIO then discards the temporary file and the
/// old content stays (checked).
pub fn replace(
    path: &Path,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<gio::FileOutputStream> {
    file(path)
        .replace(
            None,
            false,
            gio::FileCreateFlags::PRIVATE | gio::FileCreateFlags::REPLACE_DESTINATION,
            cancellable,
        )
        .map_err(to_io)
}

/// Opens a new file at `path` for writing: `g_file_create`, 0600 as [`replace`] makes one.
/// Refused with `AlreadyExists` where anything is there already, a link included — which
/// is the point: a file this made is one nobody else had, and the only kind a copy that
/// fails may delete.
pub fn create(
    path: &Path,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<gio::FileOutputStream> {
    file(path).create(gio::FileCreateFlags::PRIVATE, cancellable).map_err(to_io)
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
pub fn rename_in_place(
    path: &Path,
    new_name: &str,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<()> {
    file(path).set_display_name(new_name, cancellable).map(drop).map_err(to_io)
}

/// Renames `path` to `new_path`, which is in the same folder.
///
/// Through [`rename_in_place`] whenever the new name can be a display name, which is the
/// only rename every backend does properly. A name that is not UTF-8 cannot be one; such
/// names only occur on local disks, where [`move_to`] is a plain `rename(2)`.
pub fn rename_to(
    path: &Path,
    new_path: &Path,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<()> {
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
pub fn move_to(
    source: &Path,
    target: &Path,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<()> {
    file(source)
        .move_(
            &file(target),
            gio::FileCopyFlags::OVERWRITE
                | gio::FileCopyFlags::NOFOLLOW_SYMLINKS
                | gio::FileCopyFlags::NO_FALLBACK_FOR_MOVE,
            cancellable,
            None,
        )
        .map_err(to_io)
}

/// Moves `source` to `target` only where nothing is there, never following a link: what
/// is there is not replaced, and the move fails with `AlreadyExists` — [`move_to`] without
/// its `OVERWRITE`. What a move goes by where nobody answered about anything in its place.
///
/// GIO looks before it renames, locally an `lstat`, so something that turns up between the
/// two is not seen; the window is that of one call, where it used to be the whole move.
pub fn move_new(
    source: &Path,
    target: &Path,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<()> {
    file(source)
        .move_(
            &file(target),
            gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::NO_FALLBACK_FOR_MOVE,
            cancellable,
            None,
        )
        .map_err(to_io)
}

pub fn delete(path: &Path, cancellable: Option<&gio::Cancellable>) -> io::Result<()> {
    file(path).delete(cancellable).map_err(to_io)
}

/// `path` and everything under it, each folder after its contents and those by name — the
/// order a tree is deleted in, `g_file_delete` refusing a folder that is not empty. A link
/// is listed as a link and never walked into, wherever it points. `go_on` is asked before
/// each entry is looked at; `false` ends the walk with an error.
///
/// A loop over a stack of its own: a folder comes off it twice, its contents put on it the
/// first time — the first on top — and itself listed the second. A call for each folder, as
/// it was, overflowed the thread's stack in a tree some thousands of folders deep.
pub fn contents_first(
    path: &Path,
    cancellable: Option<&gio::Cancellable>,
    mut go_on: impl FnMut() -> bool,
) -> io::Result<Vec<PathBuf>> {
    let mut entries = Vec::new();
    let mut stack = vec![(path.to_path_buf(), false)];
    while let Some((entry, listed)) = stack.pop() {
        if listed {
            entries.push(entry);
            continue;
        }
        if !go_on() {
            return Err(io::Error::other("cancelled"));
        }
        if query(&entry, false, cancellable)?.kind == Kind::Dir {
            // What was passed over stays, and so does the folder: `g_file_delete` refuses
            // one that is not empty, and says so.
            let children = list_children(&entry, cancellable)?.entries;
            stack.push((entry.clone(), true));
            stack.extend(children.into_iter().rev().map(|child| (entry.join(&child.name), false)));
        } else {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// Deletes `path` and everything under it, `remove_dir_all` style, in the order
/// [`contents_first`] gives — the whole tree read before anything goes, so that one that
/// cannot be read is left whole.
pub fn delete_tree(path: &Path, cancellable: Option<&gio::Cancellable>) -> io::Result<()> {
    for entry in contents_first(path, cancellable, || true)? {
        delete(&entry, cancellable)?;
    }
    Ok(())
}

/// Creates a directory and any missing parents; an existing directory is not an error.
pub fn make_dir_all(path: &Path, cancellable: Option<&gio::Cancellable>) -> io::Result<()> {
    match file(path).make_directory_with_parents(cancellable) {
        Ok(()) => Ok(()),
        Err(error) if error.matches(gio::IOErrorEnum::Exists) => {
            if query(path, true, cancellable)?.kind == Kind::Dir {
                Ok(())
            } else {
                Err(to_io(error))
            }
        }
        Err(error) => Err(to_io(error)),
    }
}

/// Makes the folder `path`, which must not be there yet — its parent must: anything
/// already in its place, a folder too, fails with `AlreadyExists` (`g_file_make_directory`).
pub fn make_dir(path: &Path, cancellable: Option<&gio::Cancellable>) -> io::Result<()> {
    file(path).make_directory(cancellable).map_err(to_io)
}

pub fn make_symlink(
    path: &Path,
    link_target: &Path,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<()> {
    file(path).make_symbolic_link(link_target, cancellable).map_err(to_io)
}

/// Sets the permission bits of `path` itself, never of what a link points at.
pub fn set_mode(path: &Path, mode: u32, cancellable: Option<&gio::Cancellable>) -> io::Result<()> {
    file(path)
        .set_attribute_uint32(
            "unix::mode",
            mode & 0o7777,
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            cancellable,
        )
        .map_err(to_io)
}

/// Sets when a file or a folder was last changed — never a link, which has
/// [`set_link_modified`]: GIO sets the time of what a link points at, told not to follow it
/// or not (measured on GLib 2.88).
///
/// Two attributes, the seconds first. A backend that keeps whole seconds (sftp) refuses the
/// second one, and the time is set all the same; one that sets no times (WebDAV) refuses the
/// first, with `Unsupported`.
pub fn set_modified(
    path: &Path,
    when: Modified,
    cancellable: Option<&gio::Cancellable>,
) -> io::Result<()> {
    let file = file(path);
    let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
    file.set_attribute_uint64("time::modified", when.seconds, flags, cancellable).map_err(to_io)?;
    if when.nanos != 0 {
        let _ = file.set_attribute_uint32("time::modified-nsec", when.nanos, flags, cancellable);
    }
    Ok(())
}

/// Sets when the link at `path` was last changed, and not the file it points at: with the C
/// library's `utimensat`, since GIO cannot (see [`set_modified`]). `Unsupported` for a link
/// that is not a file of this machine's own.
pub fn set_link_modified(path: &Path, when: Modified) -> io::Result<()> {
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
    // SAFETY: the path ends in a NUL and the two times are there for the call to read.
    let done = unsafe {
        libc::utimensat(libc::AT_FDCWD, link.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW)
    };
    if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree deeper than recursion could go on a small stack is walked whole, each folder
    /// after its contents. Not deleted here: each deletion asks gvfs's metadata over the bus,
    /// and fifteen hundred of them took sixteen seconds.
    #[test]
    fn a_tree_of_any_depth_is_walked_contents_first() {
        use crate::utils::deep;
        let tmp = tempfile::TempDir::new().unwrap();
        let top = deep::tree(tmp.path());
        let walked = top.clone();
        let entries =
            deep::on_a_small_stack(move || contents_first(&walked, None, || true).unwrap());
        assert_eq!(entries.len(), deep::DEPTH + 1);
        assert!(entries[0].ends_with("leaf.txt"));
        assert_eq!(entries.last(), Some(&top));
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

        let info = query(&file_path, false, None).unwrap();
        assert_eq!((info.kind, info.size), (Kind::File, 5));
        assert_eq!(query(&sub, false, None).unwrap().kind, Kind::Dir);

        let link_info = query(&link, false, None).unwrap();
        assert_eq!(link_info.kind, Kind::Symlink);
        assert_eq!(link_info.symlink_target.as_deref(), Some(Path::new("f.txt")));
        assert_eq!(query(&link, true, None).unwrap().kind, Kind::File);
    }

    /// Followed or not, a link that leads nowhere is still there — and still a link.
    #[test]
    fn a_broken_link_is_a_link_either_way() {
        let dir = tmp();
        let link = dir.path().join("broken");
        std::os::unix::fs::symlink("/nowhere/at/all", &link).unwrap();

        assert!(exists(&link));
        assert_eq!(query(&link, false, None).unwrap().kind, Kind::Symlink);
        assert_eq!(query(&link, true, None).unwrap().kind, Kind::Symlink);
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

        assert!(absent(&dir.path().join("missing"), None));
        assert!(!absent(&file, None));
        assert!(!absent(&link, None));
        let through_a_file = file.join("inside");
        assert!(query(&through_a_file, false, None).is_err());
        assert!(!absent(&through_a_file, None));
    }

    #[test]
    fn a_missing_path_is_not_found() {
        let error = query(Path::new("/nowhere/at/all"), false, None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(gio_code(&error), Some(gio::IOErrorEnum::NotFound));
        assert!(!exists(Path::new("/nowhere/at/all")));
    }

    #[test]
    fn a_cancelled_call_says_so() {
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        let error = query(Path::new("/"), false, Some(&cancellable)).unwrap_err();
        assert!(is_cancelled(&error));
    }

    #[test]
    fn names_come_back_sorted() {
        let dir = tmp();
        for name in ["b", "a", "c"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let children = list_children(dir.path(), None).unwrap();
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

        delete_tree(&tree, None).unwrap();

        assert!(!tree.exists());
        assert!(outside.join("keep.txt").exists());
    }

    #[test]
    fn making_a_directory_that_exists_is_not_an_error() {
        let dir = tmp();
        let nested = dir.path().join("a/b/c");
        make_dir_all(&nested, None).unwrap();
        make_dir_all(&nested, None).unwrap();
        assert!(nested.is_dir());
    }

    #[test]
    fn making_a_directory_over_a_file_is() {
        let dir = tmp();
        let path = dir.path().join("f");
        std::fs::write(&path, b"").unwrap();
        assert!(make_dir_all(&path, None).is_err());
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

        assert!(same_filesystem(&a, dir.path()));
        assert!(same_file(&a, &hard));
        assert!(!same_file(&a, &other));
        // Decided before anything is asked: a query would reach for the admin backend.
        if let Some(admin) = crate::admin::path_of(dir.path()) {
            assert!(!same_filesystem(&a, &admin));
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

        rename_in_place(&a, "b.txt", None).unwrap();

        assert!(!a.exists());
        assert_eq!(std::fs::read(dir.path().join("b.txt")).unwrap(), b"content");
    }

    #[test]
    fn a_file_reads_through_to_its_end() {
        use std::io::Read;
        let dir = tmp();
        let path = dir.path().join("f");
        std::fs::write(&path, b"some content").unwrap();

        let mut content = Vec::new();
        read(&path, None).unwrap().read_to_end(&mut content).unwrap();
        assert_eq!(content, b"some content");
    }

    #[test]
    fn the_mode_is_set_on_the_path_itself() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp();
        let path = dir.path().join("f");
        std::fs::write(&path, b"").unwrap();

        set_mode(&path, 0o100640, None).unwrap();

        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777, 0o640);
        assert_eq!(query(&path, false, None).unwrap().mode.map(|m| m & 0o7777), Some(0o640));
    }
}
