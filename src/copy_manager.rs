// SPDX-License-Identifier: GPL-3.0-or-later

//! Carrying out a copy plan: the file loop, the directory and link creation, and the
//! wrapper that runs the whole thing off the main thread.
//!
//! What to copy is decided in [`crate::copy_plan`]; this module only does it.

use crate::aside::Patience;
use crate::copy_plan::{CopyItem, CopyPlan};
use crate::errors::{FmError, FmResult, IoContext};
use crate::gfile::{self, AlignedBuffer, DIRECT_ALIGN, Info, Kind, Writer};
use crate::merge::{self, Clash, Mismatch, Settled};
use crate::modes::{self, Carry};
use crate::progress_dialog::{MultiFileProgressReporter, Wait};
use crate::traces::{Data, Trace, Traces};
use crate::unreadable::Unread;
use crate::utils::format_path_for_display;
use crate::within::{self, Within};
use gio::prelude::*;
use gtk::glib;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::ops::Range;
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{debug, info, warn};

const BUFFER_SIZE: usize = 1024 * 1024; // 1MB read buffer

/// How the copy's data reaches the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WriteMode {
    /// Through the page cache, as every program writes by default — `cp` and Nautilus
    /// among them. The copy is done once the kernel holds its data, which it writes out
    /// afterwards; ejecting a USB stick waits for that. A `write` waits only once the
    /// kernel's share of unwritten pages is full, and from then on the copy goes at the
    /// pace of the disk.
    #[default]
    Cached,
    /// Past the cache (`O_DIRECT`), so what the window shows is what the disk does, and
    /// the copy leaves the cache as it found it; each file ends with an `fsync`
    /// ([`Destination::sync`]), so what the copy calls done is on the disk. Set with `fcntl` on the descriptor under
    /// the GIO stream, so it applies to local destinations only: a gvfs stream has no
    /// descriptor, and needs none (see `remote::writes_bypass_the_cache_anyway`). Where the
    /// filesystem refuses the flag (tmpfs before Linux 6.6) each block is followed by an
    /// `fdatasync` instead — `O_DSYNC` cannot be turned on through `fcntl`. Still honest,
    /// slower (measured on an exFAT stick: 44.8 MB/s direct against 30.6 MB/s synchronous).
    ///
    /// On a FUSE mount "the disk" is whatever the daemon writes to, and the flag reaches
    /// no further. Measured: rclone and gvfsd-fuse both accept `O_DIRECT`. On rclone with
    /// `--write-back-cache` it does take the kernel's cache out of the way, but the data
    /// then lands in rclone's own VFS cache and is uploaded after the file is closed —
    /// after this copy has reported success. gvfsd-fuse passes every `write` straight to
    /// its backend with or without the flag, so there it changes nothing.
    Direct,
}

/// Reads until `buffer` is full or the file ends, and says how much it got.
///
/// A plain `read` may return less than asked for anywhere in a file — a network mount
/// does so routinely — and a short block in the middle would be an unaligned write under
/// `O_DIRECT`, which the kernel refuses with `EINVAL`. Only the last block of a file is
/// ever short this way.
fn read_full(reader: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// What an operation clears away after itself — a file half-written, a folder it replaced — and
/// what of that it could not: whole sentences, said to the user when the operation is over.
///
/// It is not cancelled with the operation: that is when most of it is done. A disk of this
/// machine is waited for however long it takes, as it always was, and a far away place for as
/// long as it answers ([`Patience`]).
///
/// Shared rather than borrowed for writing: what replaces a folder holds it for as long as the
/// folder stands aside, and the files copied meanwhile have things to say too.
#[derive(Debug, Default)]
pub struct Cleanup {
    left: std::cell::RefCell<Vec<String>>,
    patience: Patience,
    never: gio::Cancellable,
}

impl Cleanup {
    pub fn of(reporter: &MultiFileProgressReporter) -> Self {
        Self { patience: reporter.patience.clone(), ..Self::default() }
    }

    fn say(&self, message: String) {
        self.left.borrow_mut().push(message);
    }

    /// Until when what is to be cleared away at `path` is waited for.
    pub fn until(&self, path: &Path) -> &gio::Cancellable {
        if gfile::is_far_itself(path) { self.patience.over() } else { &self.never }
    }

    /// Something answered: see [`Patience::heard`].
    pub fn heard(&self) {
        self.patience.heard();
    }

    /// How much there is to say.
    pub fn len(&self) -> usize {
        self.left.borrow().len()
    }

    /// What there is to say to the user.
    pub fn into_messages(self) -> Vec<String> {
        self.left.into_inner()
    }
}

/// Why something was not cleared away. A call given up is one that was cancelled, in GIO's
/// words, and nobody cancelled this.
pub fn why(error: &std::io::Error) -> String {
    if gfile::is_cancelled(error) {
        tr!("the server or the disk does not answer")
    } else {
        error.to_string()
    }
}

/// The file a copy is writing, and what it takes to give it up cleanly.
///
/// **What replaces a file is written beside it** under a name of its own, and goes to its place
/// once it is whole ([`Self::place`]): a copy that is cancelled or fails leaves the previous
/// version as it was, and a link there is replaced rather than written through. And what is there
/// is looked at once more right before: the copy of a big file takes minutes, and whatever was
/// saved to the old one meanwhile is not what the user answered about ([`put_in_place`]).
///
/// GIO has a call for this, `g_file_replace`, and neither here nor on a server does it do. On
/// this machine's disks it puts the new file over whatever is there by the time it is closed, and
/// says nothing; and it refuses a file that may not itself be written to — read-only, somebody
/// else's, a program that is running — though a name is its folder's to give, and `mv` replaces
/// one. A gvfs backend has no way to give the file up: whatever is done about the stream — closed
/// with a cancelled `Cancellable`, dropped, the program killed — gvfsd takes the client's going
/// for the end of the file, and completes the replacement with what had come (`gvfschannel.c`,
/// `g_vfs_channel_connection_closed`; measured on `localtest://`).
///
/// An online drive is the exception: a file there is what other people have links to, and one put
/// in its place is another file. It keeps the versions of each by itself, so there the file is
/// written over, and a copy that stops says so.
///
/// A *new* file is written under its own name from the first byte, so on every way out other
/// than success it is deleted here: that file ([`Data`]), and nothing that has taken its name.
///
/// There used to be a temporary file of our own and a `rename` at the end, over the FUSE
/// path gvfs publishes. That `rename` is `g_file_move` inside gvfsd-fuse, which mtp refuses
/// within one folder — every copy onto a phone failed with EIO — and which gphoto2 carries
/// out by downloading the file and uploading it again.
struct Destination<'a> {
    writer: Writer,
    /// Where it is written.
    path: PathBuf,
    /// Where it goes once it is whole, and what the user answered about there: a file replaced
    /// by one written beside it. `None` for one written where it is to be.
    place: Option<(PathBuf, Info)>,
    /// Written over a file that an online drive keeps the versions of.
    over_a_version: bool,
    /// The file was made here (`g_file_create`): an abandoned copy is deleted rather than
    /// left behind. Nothing else is ever deleted.
    created: bool,
    /// The descriptor underneath, where the destination is a local file.
    fd: Option<RawFd>,
    /// What tells the file written here from another in its place.
    data: Data,
    /// Still under `O_DIRECT`, so every block must be a whole number of sectors.
    direct: bool,
    /// `O_DIRECT` was refused here: each block is followed by an `fdatasync` instead.
    sync_each_block: bool,
    /// Written past the cache, as asked ([`WriteMode::Direct`]): the end of the file waits
    /// for the disk too ([`Self::sync`]). Through the cache nothing is waited for.
    waits_for_the_disk: bool,
    /// Closed successfully; nothing is left for `Drop` to undo.
    finished: bool,
    cleanup: &'a Cleanup,
}

/// How a file is replaced at a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Replacing {
    /// Written beside it, and put in its place once it is whole.
    Beside,
    /// Written over, the drive keeping the version before.
    Version,
}

impl Replacing {
    fn at(path: &Path) -> Self {
        if crate::remote::keeps_versions(path) { Self::Version } else { Self::Beside }
    }
}

impl<'a> Destination<'a> {
    /// Opens `path` for the copy: over the file or the link there, where `over` is what the
    /// user was shown of it, and otherwise only as a new file ([`Self::open_new`]).
    fn open(
        path: &Path,
        mode: WriteMode,
        over: Option<&Info>,
        cleanup: &'a Cleanup,
        cancellable: &gio::Cancellable,
    ) -> FmResult<Self> {
        match over {
            None => Self::open_new(path, mode, cleanup, cancellable),
            Some(seen) => {
                Self::open_over(path, mode, seen, Replacing::at(path), cleanup, cancellable)
            }
        }
    }

    /// [`Self::open`] over what is there, replaced the way `replacing` says.
    fn open_over(
        path: &Path,
        mode: WriteMode,
        seen: &Info,
        replacing: Replacing,
        cleanup: &'a Cleanup,
        cancellable: &gio::Cancellable,
    ) -> FmResult<Self> {
        if replacing == Replacing::Beside {
            return Self::open_beside(path, mode, seen, cleanup, cancellable);
        }
        let writer = gfile::replace(path, cancellable, cleanup.until(path))
            .io_ctx(|| tr!("Creating {}", format_path_for_display(path)))?;
        let mut over = Self::opened(path, writer, false, mode, cleanup)?;
        over.over_a_version = true;
        Ok(over)
    }

    /// [`Self::open_over`] by a file written beside the one there ([`Replacing::Beside`]).
    fn open_beside(
        path: &Path,
        mode: WriteMode,
        seen: &Info,
        cleanup: &'a Cleanup,
        cancellable: &gio::Cancellable,
    ) -> FmResult<Self> {
        let temp = gfile::temp_path_beside(path);
        let opened = Self::open_new(&temp, mode, cleanup, cancellable);
        let mut beside = opened.map_err(|error| match error {
            FmError::Io { source, .. } => FmError::io(
                gfile::io_named(source, &temp, path),
                tr!("Creating {}", format_path_for_display(path)),
            ),
            error => error,
        })?;
        // Of its own whatever the backend can say about it: the name is nobody else's.
        beside.created = true;
        beside.place = Some((path.to_path_buf(), seen.clone()));
        Ok(beside)
    }

    /// [`Self::open`] where nobody answered about anything ([`Places`]): made only as a new
    /// file, `g_file_create`, and never by `replace`. What is there all the same fails with
    /// `AlreadyExists` and is left as it is. A backend that cannot create at all is given
    /// `replace`, where a look finds nothing.
    ///
    /// Whether the file is new — and so deleted, should the copy not complete — is the
    /// backend's word, never a guess. It used to be a separate `exists()`, which took a look
    /// that failed (a server timing out, a `stat` refused) for nothing there: the file there
    /// was then written over and, when the copy failed, deleted.
    fn open_new(
        path: &Path,
        mode: WriteMode,
        cleanup: &'a Cleanup,
        cancellable: &gio::Cancellable,
    ) -> FmResult<Self> {
        let context = || tr!("Creating {}", format_path_for_display(path));
        let until = cleanup.until(path);
        let (writer, created) = match gfile::create(path, cancellable, until) {
            Ok(writer) => (writer, true),
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                if !gfile::absent(path, cancellable) {
                    let there = std::io::Error::new(std::io::ErrorKind::AlreadyExists, error);
                    return Err(FmError::io(there, context()));
                }
                (gfile::replace(path, cancellable, until).io_ctx(context)?, false)
            }
            Err(error) => return Err(FmError::io(error, context())),
        };
        Self::opened(path, writer, created, mode, cleanup)
    }

    /// The destination around a file just opened at `path`: `O_DIRECT` set where `mode`
    /// asks for it.
    fn opened(
        path: &Path,
        writer: Writer,
        created: bool,
        mode: WriteMode,
        cleanup: &'a Cleanup,
    ) -> FmResult<Self> {
        let fd = writer.descriptor();

        let mut destination = Self {
            writer,
            path: path.to_path_buf(),
            place: None,
            over_a_version: false,
            created,
            fd,
            data: Data::of(path, fd),
            direct: false,
            sync_each_block: false,
            waits_for_the_disk: mode == WriteMode::Direct && fd.is_some(),
            finished: false,
            cleanup,
        };

        if let (WriteMode::Direct, Some(fd)) = (mode, fd) {
            match set_direct(fd, true) {
                Ok(()) => destination.direct = true,
                Err(error) if error.raw_os_error() == Some(libc::EINVAL) => {
                    debug!(path = %path.display(), "O_DIRECT refused here; syncing every block instead");
                    destination.sync_each_block = true;
                }
                // `destination` is dropped on the way out, which removes what was created.
                Err(error) => {
                    return Err(FmError::io(
                        error,
                        tr!("Creating {}", format_path_for_display(path)),
                    ));
                }
            }
        }

        Ok(destination)
    }

    /// Writes one block, leaving `O_DIRECT` first if the block is not a whole number of
    /// sectors. That happens once, for the tail of the file — `read_full` sees to it — and
    /// the descriptor stays buffered afterwards, which costs nothing: there is nothing after.
    fn write_block(&mut self, block: &[u8], cancellable: &gio::Cancellable) -> std::io::Result<()> {
        if self.direct && !block.len().is_multiple_of(DIRECT_ALIGN) {
            if let Some(fd) = self.fd {
                set_direct(fd, false)?;
            }
            self.direct = false;
        }

        self.data.giving(block.len());
        self.writer.write_all(block, cancellable)?;
        self.data.took();
        if self.sync_each_block { self.writer.sync(true) } else { Ok(()) }
    }

    /// Waits until everything written has reached the disk — for a copy written past the
    /// cache only ([`Self::waits_for_the_disk`]): its last short block went through the
    /// cache ([`Self::write_block`]), and the file's size and its place in the folder are
    /// written by no `O_DIRECT`.
    ///
    /// Through the cache a copy waits for no disk, as `cp` and Nautilus wait for none: an
    /// `fsync` at the end of every file made a thousand small files onto a USB stick take
    /// many times as long as theirs. A file replaced is safe all the same: what is to take its
    /// place is waited for ([`Self::close`]). A gvfs stream has no descriptor; its backend decides
    /// when data is written, and `close` is where it finishes.
    fn sync(&mut self) -> std::io::Result<()> {
        self.writer.sync(false)
    }

    /// Completes the file: on a camera that is the whole upload (gphoto2 buffers everything
    /// until here). One written beside its place goes there ([`put_in_place`]).
    fn close(&mut self, cancellable: &gio::Cancellable) -> FmResult<()> {
        let place = self.place.as_ref().map_or(&self.path, |(place, _)| place);
        // On the disk before it takes the old one's place, as `g_file_replace` has it: a power
        // cut would leave the name with an empty file otherwise.
        if self.place.is_some() && self.fd.is_some() && !self.waits_for_the_disk {
            self.writer
                .sync(false)
                .io_ctx(|| tr!("Flushing the buffer of {}", format_path_for_display(place)))?;
        }
        self.writer
            .close(cancellable)
            .io_ctx(|| tr!("Writing {}", format_path_for_display(place)))?;
        if let Some((place, seen)) = &self.place {
            put_in_place(&self.path, place, seen, self.cleanup)?;
        }
        self.finished = true;
        Ok(())
    }
}

impl Drop for Destination<'_> {
    /// Every way out other than a successful `close`: [`Writer::give_up`], and what was made
    /// here deleted, unless something else has taken its place. What cannot be is said: a piece
    /// of a file under the file's own name passes for the whole of it.
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.writer.give_up();
        if self.over_a_version {
            self.cleanup.say(tr!(
                "The copy stopped while it was writing over \"{}\", and only a part of the new file is there now. The version before it is in the file's version history on the drive.",
                format_path_for_display(&self.path)
            ));
        }
        if !self.created {
            return;
        }
        let until = self.cleanup.until(&self.path);
        let deleted = Within::around(&self.path, until)
            .and_then(|mut around| around.delete(&self.path, self.data.is_it(), until));
        match deleted {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                warn!(path = %self.path.display(), %error, "Failed to remove the incomplete copy");
                self.cleanup.say(tr!(
                    "The unfinished copy \"{}\" was not deleted: {}",
                    format_path_for_display(&self.path),
                    why(&error)
                ));
            }
            _ => self.cleanup.heard(),
        }
    }
}

/// Turns `O_DIRECT` on or off on an open descriptor.
pub(crate) fn set_direct(fd: RawFd, on: bool) -> std::io::Result<()> {
    // SAFETY: plain fcntl calls on a descriptor the stream owns and keeps open.
    let done = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        let flags = if on { flags | libc::O_DIRECT } else { flags & !libc::O_DIRECT };
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags) == 0
    };
    if done { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

// === The shared file-copying loop ===

/// The environment variable that holds copies to so many megabytes a second — for the GUI
/// tests, and nothing else sets it.
const TEST_PACE_VARIABLE: &str = "GRUSTYFM_TEST_COPY_MBPS";

/// The pace the tests ask for, in bytes a second; `None` — the copy as fast as it goes —
/// everywhere else.
///
/// A test that pauses a copy needs it still going when the pause arrives. Its 3 GB copy into
/// tmpfs is over in a second and a half, and a pause sent through AT-SPI arrives about a
/// second in: with no change to the code, that tests failed five times in eight one day,
/// after an update of D-Bus. Only the pace differs: the blocks are the same, read, written
/// and reported as they are without it.
pub(crate) fn test_pace() -> Option<u64> {
    static PACE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *PACE.get_or_init(|| {
        crate::utils::test_hook(TEST_PACE_VARIABLE)
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|megabytes| *megabytes > 0)
            .map(|megabytes| megabytes * 1_000_000)
    })
}

/// Holds a copy to so many bytes a second: each block is due after the one before it by
/// its share of a second. A copy that fell behind — paused, or slowed by its disk — goes on
/// from where it is, not in a burst to catch up. A deletion is held so too, an entry
/// counting as a byte ([`crate::deletion`]).
pub(crate) struct Pace {
    bytes_per_second: u64,
    due: std::time::Instant,
}

impl Pace {
    /// The longest sleep between two looks at the pause and the cancellation.
    const SLICE: std::time::Duration = std::time::Duration::from_millis(5);

    pub(crate) fn new(bytes_per_second: u64) -> Self {
        Self { bytes_per_second, due: std::time::Instant::now() }
    }

    /// Waits for the next block's turn, `bytes` having just been written. In slices, each
    /// followed by `checkpoint` — which parks a paused copy — so a pause or a cancellation
    /// is taken as soon as without it. `false` if cancelled.
    pub(crate) fn wait(&mut self, bytes: u64, checkpoint: &impl Fn() -> bool) -> bool {
        let now = std::time::Instant::now();
        self.due = self.due.max(now)
            + std::time::Duration::from_secs_f64(bytes as f64 / self.bytes_per_second as f64);
        while let Some(left) = self.due.checked_duration_since(std::time::Instant::now()) {
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(Self::SLICE));
            if checkpoint() {
                return false;
            }
        }
        true
    }
}

/// [`copy_file`] where whatever is at `target_path` may be written over.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn copy_file_buffered(
    source_path: &Path,
    target_path: &Path,
    buffer: &mut [u8],
    is_cancelled: impl Fn() -> bool,
    on_bytes_copied: impl Fn(u64),
    on_wait: impl Fn(Option<Wait>),
    mode: WriteMode,
    carry: Carry,
    cancellable: &gio::Cancellable,
) -> FmResult<()> {
    let over = gfile::query(target_path, false, &gfile::never()).ok();
    copy_file(
        source_path,
        target_path,
        buffer,
        is_cancelled,
        on_bytes_copied,
        on_wait,
        mode,
        carry,
        over.as_ref(),
        &Cleanup::default(),
        cancellable,
    )
    .map(|_| ())
}

/// What a file copied leaves for its date to be set by ([`Dates`]).
struct Written {
    /// When the source was last changed, looked at before it was read: of a file written to
    /// while it was copied the copy keeps the earlier time, and so does not pass for the
    /// later contents it has not got.
    modified: Option<gfile::Modified>,
    /// Nothing was at the target: it was made, not written over.
    created: bool,
    /// The file itself.
    data: Data,
}

/// Copies one file block by block, checking for cancellation and reporting progress.
/// `is_cancelled` reads the cancellation flag.
/// `on_bytes_copied` is called after every block is written.
/// `carry` says what of the source's permissions the copy is given.
/// `over`: what is at `target_path`, as the user was shown it, may be written over. Without it
/// the copy is made only as a new file, and one that is there fails it with `AlreadyExists`
/// ([`Places`]).
/// `cancellable` goes to every GIO call, so a cancellation interrupts the call in flight.
///
/// `None`, where the copy is whole and is not at `target_path` any more: it was renamed or
/// deleted while it was written, and what is there now, if anything is, is not given the
/// source's permissions.
#[allow(clippy::too_many_arguments)]
fn copy_file(
    source_path: &Path,
    target_path: &Path,
    buffer: &mut [u8],
    is_cancelled: impl Fn() -> bool,
    on_bytes_copied: impl Fn(u64),
    on_wait: impl Fn(Option<Wait>),
    mode: WriteMode,
    carry: Carry,
    over: Option<&Info>,
    cleanup: &Cleanup,
    cancellable: &gio::Cancellable,
) -> FmResult<Option<Written>> {
    // Copying a file onto itself is refused outright. Objects are compared rather than
    // paths: both a symbolic link and a hard link produce the same collision. A new file is
    // nothing that was there before.
    if over.is_some() && crate::utils::is_same_file(source_path, target_path, cancellable) {
        return Err(FmError::SameFile(source_path.to_path_buf()));
    }

    // Followed, as opening the file follows: a link copied as a file takes the mode of
    // what it points at.
    let source_info = gfile::query(source_path, true, cancellable)
        .read_ctx(|| tr!("Metadata of {}", format_path_for_display(source_path)))?;
    let opening = || tr!("Opening {}", format_path_for_display(source_path));
    // A pipe that has come to its place would be waited for by a server and an administrator's
    // backend too, where opening it does not tell ([`gfile::read`]).
    if source_info.kind != Kind::File {
        return Err(FmError::unreadable(gfile::to_io(gfile::not_a_file()), opening()));
    }
    let mut reader = gfile::read(source_path, cancellable).read_ctx(opening)?;

    let mut destination = Destination::open(target_path, mode, over, cleanup, cancellable)?;
    let mut pace = test_pace().map(Pace::new);

    loop {
        if is_cancelled() {
            return Err(FmError::Cancelled);
        }

        // Each blocking call is announced before it starts and withdrawn when it returns,
        // so the window can tell a copy that is slow from one stuck in a single call. The
        // result is only inspected afterwards: an error must not leave the mark behind.
        on_wait(Some(Wait::Reading));
        let bytes_read = read_full(&mut reader, buffer);
        on_wait(None);
        let bytes_read =
            bytes_read.read_ctx(|| tr!("Reading {}", format_path_for_display(source_path)))?;
        if bytes_read == 0 {
            break;
        }

        // Blocks, rather than returns at once, when the kernel's cache of unwritten pages
        // is full: from then on the copy runs at the pace of the disk, not of memory.
        on_wait(Some(Wait::Writing));
        let written = destination.write_block(&buffer[..bytes_read], cancellable);
        on_wait(None);
        written.io_ctx(|| tr!("Writing {}", format_path_for_display(target_path)))?;
        on_bytes_copied(bytes_read as u64);
        #[cfg(test)]
        halfway::reached(source_path);
        if let Some(pace) = pace.as_mut()
            && !pace.wait(bytes_read as u64, &is_cancelled)
        {
            return Err(FmError::Cancelled);
        }
    }

    // Only past the cache, which was asked for so that done means on the disk. Through the
    // cache a copy is done once the kernel has its data, as `cp`'s and Nautilus's are.
    if destination.waits_for_the_disk {
        on_wait(Some(Wait::Flushing));
        let synced = destination.sync();
        on_wait(None);
        synced.io_ctx(|| tr!("Flushing the buffer of {}", format_path_for_display(target_path)))?;
    }

    // A wait of the kind the window calls flushing: the camera's upload happens here.
    on_wait(Some(Wait::Flushing));
    let closed = destination.close(cancellable);
    on_wait(None);
    closed?;
    let data = std::mem::take(&mut destination.data);
    if data.left_at(target_path).is_none() {
        return Ok(None);
    }

    carry_attributes(source_path, target_path, carry, cancellable);
    // Not fatal, and deliberately so: the bytes are already written, and a filesystem that
    // has no permissions to set is not a filesystem that failed. WebDAV answers `chmod`
    // with "operation not supported" (measured), which used to abort a copy that had in
    // fact succeeded. Applied after the content is complete, so the file is 0600 until
    // then, never readable by others before it is whole. A source with none of its own —
    // on a phone — left the copy at that 0600 for good.
    let same_owner = carry == Carry::Move
        && source_info.mode.is_some_and(|mode| mode & modes::SPECIAL_BITS != 0)
        && same_owner(&source_info, target_path, cancellable);
    let permissions = modes::carried(source_info.mode, 0o666, carry, same_owner, modes::umask());
    if let Err(error) = gfile::set_mode(target_path, permissions, cancellable) {
        warn!(
            path = %target_path.display(),
            %error,
            "The permissions could not be applied to the copy"
        );
    }

    let created = over.is_none() && destination.created;
    Ok(Some(Written { modified: source_info.modified, created, data }))
}

/// Gives the copy at `target` what `source` has besides its contents and its permissions, before
/// it is given those ([`crate::attributes`]). What cannot be kept is logged and no error, as with
/// the permissions: the data is there, and FAT keeps none of it.
fn carry_attributes(source: &Path, target: &Path, carry: Carry, cancellable: &gio::Cancellable) {
    match gfile::carry_attributes(source, target, carry, cancellable) {
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
            debug!(path = %target.display(), "The place of the copy keeps no extended attributes");
        }
        Err(error) => {
            warn!(path = %target.display(), %error, "The copy could not be given its source's extended attributes");
        }
        Ok(()) => {}
    }
}

/// Whether the copy at `target` has the owner and the group of the source `source` was
/// read from — asked only where the answer decides anything: a move of something
/// set-user-id, set-group-id or sticky.
fn same_owner(source: &Info, target: &Path, cancellable: &gio::Cancellable) -> bool {
    gfile::query(target, false, cancellable)
        .is_ok_and(|copy| copy.owner.is_some() && copy.owner == source.owner)
}

// === The dates of what is copied ===

/// Gives what a copy made the date of its source, as `mv` and Nautilus do.
///
/// Without it everything copied was dated today. A folder a week old, copied to a stick, was
/// then newer than yesterday's work: merged into it with "Replace older", it replaced that
/// with the contents of a week ago. And a move to another disk, which deletes the originals,
/// lost the dates for good.
///
/// A date that cannot be set is logged and no error, as with the permissions: the data is
/// there. A place that sets none at all (WebDAV) is asked once in a plan, not for every file.
#[derive(Default)]
pub struct Dates {
    refused: std::cell::Cell<bool>,
}

impl Dates {
    /// Dates the file or the folder at `target`. Never a link: see [`gfile::set_modified`].
    pub fn carry(
        &self,
        target: &Path,
        modified: Option<gfile::Modified>,
        cancellable: &gio::Cancellable,
    ) {
        let Some(modified) = Self::known(modified).filter(|_| !self.refused.get()) else {
            return;
        };
        if let Err(error) = gfile::set_modified(target, modified, cancellable) {
            self.refused.set(error.kind() == std::io::ErrorKind::Unsupported);
            warn!(path = %target.display(), %error, "The copy could not be given its source's date");
        }
    }

    /// Dates the link at `target` itself, where it is a file of this machine's own.
    fn carry_to_link(
        target: &Path,
        modified: Option<gfile::Modified>,
        cancellable: &gio::Cancellable,
    ) {
        let Some(modified) = Self::known(modified) else {
            return;
        };
        match gfile::set_link_modified(target, modified, cancellable) {
            Err(error) if error.kind() != std::io::ErrorKind::Unsupported => {
                warn!(path = %target.display(), %error, "The link could not be given its source's date");
            }
            _ => {}
        }
    }

    /// The start of 1970 is what a place that does not know the date says.
    fn known(modified: Option<gfile::Modified>) -> Option<gfile::Modified> {
        modified.filter(|modified| modified.seconds != 0)
    }
}

// === Executing a copy plan ===

/// What the user answered about what stood in the place of an item of a copy or a move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Replace it — this, and nothing that has come to its place since.
    Replace(Info),
    /// It is a folder, and the item is poured into it.
    Merge,
}

/// The answers a copy goes by, and all there is that it may write over.
#[derive(Clone, Debug, Default)]
pub struct Answers {
    /// About the places at the top, by the item that goes there. One whose place was free
    /// when it was asked about is not here.
    pub places: HashMap<PathBuf, Standing>,
    /// About the files in the folders poured into.
    pub files: merge::Answer,
}

/// The places a copy goes to: what in them it may write over or pour into, and what came of
/// each.
///
/// **Nothing is written over unless the user answered about it, and only while it is still
/// what they were shown.** Everything else is made only as new — `g_file_create`,
/// `g_file_make_directory`, a link made without one swapped in — and where something is there
/// all the same, the item is left out with everything under it and named at the end
/// ([`Self::left`]). It used to be the other way round: the engine knew the few places it had
/// to leave alone, and wrote over whatever was anywhere else. So "Replace", answered about
/// one file, replaced whatever was there when the copy's turn came — after a queue behind
/// another copy, that one's photo of the same name, its original already gone from the card —
/// and of two names that differ in the case of a letter, one on FAT and exFAT, the second
/// went over the first. Each time that was found it was found in one more place.
///
/// What was done is what the journal keeps of the copy: a copy stopped halfway used to be
/// journalled with everything the plan held at the top, done or not, and undoing it failed
/// on what was never there.
#[derive(Debug, Default)]
pub struct Places {
    /// The folder copied into.
    folder: PathBuf,
    /// What may be written over, as it was shown, by its place: files and links, and at the
    /// top the folders to be replaced.
    over: HashMap<PathBuf, Info>,
    /// The folders poured into.
    into: HashSet<PathBuf>,
    /// The items called as an earlier one is, or as good as ([`twins`]), by their numbers.
    twins: HashMap<usize, usize>,
    /// The items left out, by their numbers in the plan. Not by their places: two may have
    /// one, and only the second is left out of it.
    left_out: HashSet<usize>,
    /// What was left out and why, but for what was under it.
    pub left: Vec<Mismatch>,
    /// What could not be read when its turn came, and the user had the copy go on without: left
    /// out too.
    pub unread: Vec<Unread>,
    /// The folders at the top left as they were, by their places: something in what was to
    /// replace each could not be read. That is left out, all of it.
    pub not_replaced: Vec<PathBuf>,
    /// The places at the top the copy did, in the plan's order: a file written, a link made,
    /// a folder made, whatever became of what is under it, or poured into, once anything was
    /// written there — but for a folder put back in its place when the copy that was to replace
    /// it stopped.
    pub done: Vec<PathBuf>,
    /// The folder at the top being poured into, while nothing has been written there. Where
    /// every file was there already, and kept, nothing is, and the copy did nothing: Ctrl+Z
    /// used to stop at it all the same, saying it had merged into what was there.
    poured: Option<PathBuf>,
    /// Of those, the ones where nothing stood before.
    pub made: Vec<PathBuf>,
    /// How everything done was left, for telling it later from what comes to its place.
    pub traces: Traces,
    /// The files a move wrote over what was there, not given their source's date yet: that is
    /// done once the source has been seen to be what it was, just before it is deleted.
    ///
    /// One file can be reached by two ways that nothing tells apart — a share mounted under
    /// `/mnt` and open through gvfs as well — and moved onto itself. What shows it then is that
    /// writing the copy changed the source's own date, and dating the copy would put it back:
    /// the source would pass for untouched and be deleted, the only one there is. A file the
    /// move made where nothing was cannot be its own source, and is dated at once.
    pub undated: HashSet<PathBuf>,
}

/// How an item goes to its place.
enum Way {
    /// Only as something new.
    New,
    /// Over what is there, which is what the answer was about.
    Over,
    /// Into the folder there.
    Into,
    /// Not at all.
    LeftOut(Clash),
}

impl Places {
    /// Settles `plan`, a copy into `folder`, by the answers: `answers` about its places at the
    /// top, `files` about what is in the folders poured into ([`merge::settle`]). Blocking.
    pub fn settle(
        plan: CopyPlan,
        folder: &Path,
        answers: &HashMap<PathBuf, Standing>,
        files: &merge::Answer,
        cancellable: &gio::Cancellable,
    ) -> FmResult<(Settled, Self)> {
        let mut over = HashMap::new();
        let mut poured = Vec::new();
        for item in plan.items.iter().filter(|item| item.target().parent() == Some(folder)) {
            match answers.get(item.source()) {
                Some(Standing::Replace(seen)) => {
                    over.insert(item.target().to_path_buf(), seen.clone());
                }
                Some(Standing::Merge) => poured.push(item.target().to_path_buf()),
                None => {}
            }
        }
        let mut settled = merge::settle(plan, &poured, files, cancellable)?;
        over.extend(std::mem::take(&mut settled.over));
        let places = Places {
            folder: folder.to_path_buf(),
            over,
            into: std::mem::take(&mut settled.into),
            twins: twins(settled.plan.items.iter().map(CopyItem::target)),
            ..Places::default()
        };
        Ok((settled, places))
    }

    /// How item `index` goes. Its place is looked at where there was an answer about it, and
    /// nowhere else: a new file that meets something is refused by the disk itself.
    fn way(
        &self,
        items: &[CopyItem],
        index: usize,
        cancellable: &gio::Cancellable,
    ) -> FmResult<Way> {
        let target = items[index].target();
        let went = |earlier| !self.left_out.contains(&earlier);
        let target_of = |index: usize| items[index].target();
        if let Some(earlier) = taken_by(&self.twins, index, went, target_of, cancellable) {
            return Ok(Way::LeftOut(Clash::OneName(name_of(earlier))));
        }
        if self.into.contains(target) {
            return Ok(Way::Into);
        }
        let Some(seen) = self.over.get(target) else {
            return Ok(Way::New);
        };
        let there = match gfile::query(target, false, cancellable) {
            Ok(there) => there,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Way::New),
            Err(error) => {
                return Err(error)
                    .io_ctx(|| tr!("Metadata of {}", format_path_for_display(target)));
            }
        };
        if !there.still(seen) {
            return Ok(Way::LeftOut(Clash::Changed));
        }
        // Refused before anything was asked; were it to come here, a folder would be deleted
        // for a file of its name.
        let folder = matches!(items[index], CopyItem::Directory { .. });
        Ok(Clash::of_kinds(folder, there.kind).map_or(Way::Over, Way::LeftOut))
    }

    /// Why an item that was to be made new is left out: something is in its place.
    fn taken(&self, target: &Path) -> Clash {
        if self.over.contains_key(target) || self.into.contains(target) {
            Clash::Changed
        } else {
            Clash::Arrived
        }
    }

    /// Leaves item `index` out, with everything under it, and says which one comes next.
    fn leave_out(&mut self, items: &[CopyItem], index: usize, clash: Clash) -> usize {
        let target = items[index].target();
        info!(path = %target.display(), ?clash, "Left out of the copy: its place is taken");
        let under = items[index + 1..]
            .iter()
            .take_while(|item| item.target() != target && item.target().starts_with(target))
            .count();
        let next = index + 1 + under;
        self.left_out.extend(index..next);
        self.left.push(Mismatch { target: target.to_path_buf(), clash });
        next
    }

    /// Notes `target` done, for the places at the top: made where nothing stood, or written
    /// `over` what was there. Neither, it is a folder poured into, with nothing written yet.
    fn did(&mut self, target: &Path, new: bool, over: bool) {
        let at_the_top = target.parent() == Some(self.folder.as_path());
        if !new && !over {
            if at_the_top {
                self.poured = Some(target.to_path_buf());
            }
            return;
        }
        if at_the_top || over {
            crate::placed::note(target);
        }
        self.done.extend(self.poured.take());
        if at_the_top {
            self.done.push(target.to_path_buf());
            if new {
                self.made.push(target.to_path_buf());
            }
        }
    }

    /// The one place at the top of a move of one item, if it was left out: nothing went.
    pub fn nothing_went(&mut self) -> Option<Mismatch> {
        let top = self
            .left
            .iter()
            .position(|left| left.target.parent() == Some(self.folder.as_path()))?;
        Some(self.left.remove(top))
    }

    /// Takes out of `plan`, the one carried out, what was left out of it: what is there is not
    /// the copy's. A move would delete the sources of it, and a checksum pass compare them.
    pub fn drop_left_out(&self, plan: &mut CopyPlan) {
        if !self.left_out.is_empty() {
            plan.retain(|index, _| !self.left_out.contains(&index));
        }
    }

    /// Everything there now answered about: files and links to be written over, folders to be
    /// poured into. What most tests of the engine want.
    #[cfg(test)]
    pub(crate) fn over_everything(plan: &CopyPlan, folder: &Path) -> Self {
        let mut places = Places {
            folder: folder.to_path_buf(),
            twins: twins(plan.items.iter().map(CopyItem::target)),
            ..Places::default()
        };
        for item in &plan.items {
            let target = item.target().to_path_buf();
            match (item, gfile::query(&target, false, &gfile::never())) {
                (_, Err(_)) => {}
                (CopyItem::Directory { .. }, Ok(there)) if there.kind == Kind::Dir => {
                    places.into.insert(target);
                }
                (_, Ok(there)) => {
                    places.over.insert(target, there);
                }
            }
        }
        places
    }
}

/// Which of `targets` are called as an earlier one of them is — by the same name, as two
/// files on Google Drive may be, or by one that FAT, exFAT and a Windows share take for the
/// same: the case of the letters aside, and the ways of writing an accent. By their numbers,
/// each with that of the nearest before it.
///
/// They may be one place at the destination or two: [`taken_by`] asks it.
pub(crate) fn twins<'a>(targets: impl Iterator<Item = &'a Path>) -> HashMap<usize, usize> {
    use std::collections::hash_map::Entry;
    let mut last = HashMap::new();
    let mut twins = HashMap::new();
    for (index, target) in targets.enumerate() {
        match last.entry(folded(target)) {
            Entry::Vacant(place) => {
                place.insert(index);
            }
            Entry::Occupied(mut place) => {
                twins.insert(index, place.insert(index));
            }
        }
    }
    twins
}

/// The earlier one of the `twins` that has the place of item `index` already, if one has, of
/// those that `went` there; `target` says where each goes.
///
/// Every earlier one is asked about, and not the first alone: where the case of letters is
/// told, `X`, `x` and one more `x` — Google Drive allows two of a name — are two places, and
/// the third went over the second.
pub(crate) fn taken_by<'a>(
    twins: &HashMap<usize, usize>,
    index: usize,
    went: impl Fn(usize) -> bool,
    target: impl Fn(usize) -> &'a Path,
    cancellable: &gio::Cancellable,
) -> Option<&'a Path> {
    std::iter::successors(twins.get(&index), |earlier| twins.get(*earlier))
        .filter(|earlier| went(**earlier))
        .map(|earlier| target(*earlier))
        .find(|earlier| one_place(target(index), earlier, cancellable))
}

/// `path` with the case of the letters and the ways of writing an accent taken out of it.
fn folded(path: &Path) -> String {
    let path = path.to_string_lossy();
    if path.is_ascii() {
        path.to_ascii_lowercase()
    } else {
        glib::normalize(glib::casefold(path), glib::NormalizeMode::Default).into()
    }
}

/// Whether two of the [`twins`] are one place, now that the earlier is there: the disk has one
/// file for both names. Where it does not say which file is which, two that look the same are
/// taken for one: the item is left out then, and nothing is lost by that.
fn one_place(a: &Path, b: &Path, cancellable: &gio::Cancellable) -> bool {
    a == b
        || match (gfile::query(a, false, cancellable), gfile::query(b, false, cancellable)) {
            (Ok(a), Ok(b)) if a.file_id.is_some() && b.file_id.is_some() => a.file_id == b.file_id,
            (Ok(a), Ok(b)) => a.is_like(&b),
            _ => false,
        }
}

/// Carries out everything the plan names, reporting progress as it goes.
///
/// The plan lists directories before their contents, so the items are simply followed
/// front to back — one of those at the top at a time, with everything under it. The
/// permissions and the dates of the directories are the one thing that cannot be done in that
/// pass: a directory copied as `0555` would refuse to accept its own contents, and accepting
/// them would change its date, so both are given afterwards, deepest first.
///
/// A copy, F5's: the permissions are given as `cp` gives them ([`Carry::Copy`]). What
/// replacing a folder could not put back or clear away is said in `cleanup`.
pub fn execute_copy_plan(
    plan: &CopyPlan,
    reporter: &MultiFileProgressReporter,
    mode: WriteMode,
    places: &mut Places,
    cleanup: &Cleanup,
) -> FmResult<()> {
    reporter.set_total(plan.total_bytes, plan.file_count());
    Execution::of(plan, reporter, mode, Carry::Copy, places).run(cleanup)
}

/// Carries out a plan that is one part of a larger operation — a move of several items,
/// whose total the reporter already holds — and leaves the total alone. The permissions are
/// kept as `mv` keeps them ([`Carry::Move`]).
pub fn execute_copy_part(
    plan: &CopyPlan,
    reporter: &MultiFileProgressReporter,
    mode: WriteMode,
    places: &mut Places,
    cleanup: &Cleanup,
) -> FmResult<()> {
    Execution::of(plan, reporter, mode, Carry::Move, places).run(cleanup)
}

/// What became of one item.
enum Went {
    Done,
    /// Its place is taken.
    LeftOut(Clash),
    /// It could not be read, and the copy is to go on without it.
    Unread(Unread),
}

/// A plan being carried out.
struct Execution<'a> {
    items: &'a [CopyItem],
    reporter: &'a MultiFileProgressReporter,
    mode: WriteMode,
    carry: Carry,
    places: &'a mut Places,
    dates: Dates,
    /// The folder at the top that is being copied is to replace another: by name.
    replacing: Option<String>,
    /// Aligned whatever the mode: it costs one extra page, and it keeps a single buffer
    /// for both.
    buffer: AlignedBuffer,
}

impl<'a> Execution<'a> {
    fn of(
        plan: &'a CopyPlan,
        reporter: &'a MultiFileProgressReporter,
        mode: WriteMode,
        carry: Carry,
        places: &'a mut Places,
    ) -> Self {
        let buffer = AlignedBuffer::new(BUFFER_SIZE);
        Execution {
            items: &plan.items,
            reporter,
            mode,
            carry,
            places,
            dates: Dates::default(),
            replacing: None,
            buffer,
        }
    }

    fn run(mut self, cleanup: &Cleanup) -> FmResult<()> {
        let mut start = 0;
        while start < self.items.len() {
            let under = self.items[start + 1..]
                .iter()
                .take_while(|item| item.target().parent() != Some(self.places.folder.as_path()))
                .count();
            let end = start + 1 + under;
            self.one_of_the_top(start..end, cleanup)?;
            start = end;
        }
        Ok(())
    }

    /// Copies the item at the top that `group` begins with, and everything under it.
    ///
    /// A folder to be replaced is moved aside when its turn comes ([`Displaced`]), and thrown
    /// away as soon as the one that replaces it is whole. All of them used to be moved aside
    /// at the start: a copy stopped on the first of ten put the other nine back over whatever
    /// had come to their places meanwhile, and that was deleted.
    ///
    /// With something in it that could not be read it replaces nothing ([`crate::unreadable`]).
    fn one_of_the_top(&mut self, group: Range<usize>, cleanup: &Cleanup) -> FmResult<()> {
        if self.reporter.checkpoint() {
            return Err(FmError::Cancelled);
        }
        let first = group.start;
        let top = &self.items[first];
        self.places.poured = None;
        let mut way = self.places.way(self.items, first, &self.reporter.cancellable)?;
        let mut displaced = None;
        if matches!((top, &way), (CopyItem::Directory { .. }, Way::Over)) {
            displaced = Displaced::take(top.target(), cleanup)?;
            way = Way::New;
        }
        self.replacing = displaced.is_some().then(|| name_of(top.target()));
        let unread = self.places.unread.len();

        let mut made = Vec::new();
        let result = self
            .copy_group(group.clone(), way, &mut made, cleanup)
            .and_then(|()| self.finish_directories(&made));

        let Some(displaced) = displaced else { return result };
        let whole = self.places.unread.len() == unread;
        self.places.made.retain(|place| place != top.target());
        if result.is_ok() && whole && !self.places.left_out.contains(&first) {
            displaced.commit();
        } else {
            let made: Vec<&Path> = made.iter().map(|index| self.items[*index].target()).collect();
            displaced.put_back(&made, &self.places.traces);
            self.places.done.retain(|place| place != top.target());
            if !whole {
                self.places.left_out.extend(group);
                self.places.not_replaced.push(top.target().to_path_buf());
            }
        }
        result
    }

    /// Copies the items of `group`, the first of them the way `way` says. The numbers of those
    /// made where nothing was go into `made`, in order. Ends early, with no error, once something
    /// in a folder that was to replace another could not be read.
    fn copy_group(
        &mut self,
        group: Range<usize>,
        way: Way,
        made: &mut Vec<usize>,
        cleanup: &Cleanup,
    ) -> FmResult<()> {
        let mut first = Some(way);
        let mut index = group.start;
        while index < group.end {
            let way = match first.take() {
                Some(way) => way,
                None if self.reporter.checkpoint() => return Err(FmError::Cancelled),
                None => self.places.way(self.items, index, &self.reporter.cancellable)?,
            };
            let next = match self.copy_item(index, way, made, cleanup)? {
                Went::Done => {
                    index += 1;
                    continue;
                }
                Went::LeftOut(clash) => self.places.leave_out(self.items, index, clash),
                Went::Unread(unread) => {
                    self.places.unread.push(unread);
                    self.places.left_out.insert(index);
                    if self.replacing.is_some() { group.end } else { index + 1 }
                }
            };
            self.pass_over(index..next);
            index = next;
        }
        Ok(())
    }

    /// The files among `items` will not be copied: they are not what the bar goes by.
    fn pass_over(&self, items: Range<usize>) {
        let sizes = self.items[items].iter().filter_map(|item| match item {
            CopyItem::File { size, .. } => Some(*size),
            _ => None,
        });
        let (bytes, files) = sizes.fold((0, 0), |(bytes, files), size| (bytes + size, files + 1));
        self.reporter.pass_over(bytes, files);
    }

    /// Copies one item the way `way` says, and says what became of it.
    fn copy_item(
        &mut self,
        index: usize,
        way: Way,
        made: &mut Vec<usize>,
        cleanup: &Cleanup,
    ) -> FmResult<Went> {
        let (over, into) = match way {
            Way::LeftOut(clash) => return Ok(Went::LeftOut(clash)),
            Way::New => (false, false),
            Way::Over => (true, false),
            Way::Into => (false, true),
        };
        let item = &self.items[index];
        let cancellable = &self.reporter.cancellable;
        // Whether something was made where nothing was, and how it was left.
        let came = match item {
            CopyItem::Directory { target, .. } if into => make_directory(target, cancellable)
                .map(|new| (new, Trace::at(target, Trace::Folder))),
            CopyItem::Directory { target, .. } => gfile::make_dir(target, cancellable)
                .io_ctx(|| tr!("Creating the directory {}", format_path_for_display(target)))
                .map(|()| (true, Trace::at(target, Trace::Folder))),
            CopyItem::Symlink { target, link_target, modified, .. } => {
                let seen = self.places.over.get(target).filter(|_| over);
                create_symlink(link_target, target, seen, cleanup, cancellable).map(|()| {
                    Dates::carry_to_link(target, *modified, cancellable);
                    (!over, Trace::at(target, Trace::Link(link_target.clone())))
                })
            }
            CopyItem::File { source, target, display_name, size, .. } => {
                // The size comes straight off the plan, which measured it during the one
                // walk. It used to be announced by a pass over every item before the
                // loop, into a counter per file held in a map.
                self.reporter.begin_file(display_name, *size);
                let seen = self.places.over.get(target).filter(|_| over);
                let result = copy_file(
                    source,
                    target,
                    self.buffer.as_mut_slice(),
                    || self.reporter.checkpoint(),
                    |bytes| self.reporter.add_copied(bytes),
                    |wait| self.reporter.set_waiting(wait),
                    self.mode,
                    self.carry,
                    seen,
                    cleanup,
                    cancellable,
                )
                .map(|written| {
                    let written = written?;
                    if self.carry == Carry::Move && !written.created {
                        self.places.undated.insert(target.clone());
                    } else {
                        self.dates.carry(target, written.modified, cancellable);
                    }
                    written.data.left_at(target)
                });
                match result {
                    Err(error) if error.is_unreadable() => {
                        self.reporter.take_back_current_file();
                        let replacing = self.replacing.as_deref();
                        let unread = self.reporter.go_on_without(
                            source,
                            display_name,
                            false,
                            replacing,
                            error,
                        )?;
                        return Ok(Went::Unread(unread));
                    }
                    // Found out as late as the file was whole, once it had been counted.
                    Err(error) if error.is_already_there() => {
                        self.reporter.take_back_current_file();
                        Err(error)
                    }
                    Ok(None) => {
                        self.reporter.take_back_current_file();
                        Ok((!over, None))
                    }
                    // The file counts as dealt with whatever the outcome, so the dialog
                    // does not leave it spinning.
                    result => {
                        self.reporter.complete_current_file();
                        result.map(|trace| (!over, trace))
                    }
                }
            }
        };
        match came {
            Ok((_, None)) => Ok(Went::LeftOut(Clash::Gone)),
            Ok((new, Some(trace))) => {
                if new {
                    made.push(index);
                }
                self.places.traces.note(item.target(), trace);
                self.places.did(item.target(), new, over);
                Ok(Went::Done)
            }
            Err(error) if error.is_already_there() => {
                Ok(Went::LeftOut(self.places.taken(item.target())))
            }
            Err(error) => Err(error),
        }
    }

    /// Gives the directories the copy made their permissions and their dates, deepest first —
    /// `made`, and only those: a folder merged into keeps its own, as `cp` and Nautilus leave
    /// it. It used to take the source folder's, so a folder of `0700` merged with one of `0755`
    /// was opened to everyone.
    ///
    /// Deepest first because a read-only directory cannot be written into: applying the
    /// modes on the way down would lock the copy out of the very directories it is filling. And
    /// after everything else, because each thing made in a directory changes its date.
    ///
    /// What a directory is given is [`modes::carried`], and for a copy the set-group-id bit it
    /// was made with, too: the kernel gives it to a folder made inside a folder that has it, and
    /// in a folder a group shares, that is what makes everything made in there later the
    /// group's. A `chmod` without it took it away. So each one is looked at first, and left
    /// alone where it already has what it should; where its place keeps no permissions at
    /// all, there is nothing to set.
    ///
    /// A mode that cannot be applied is logged and not an error, for the same reason as for
    /// files in [`copy_file`]: the directories are there, and a destination that
    /// keeps no permissions of its own has not failed at anything. Nor is one an error whose
    /// source is not there any more to be asked: what was in it has been copied, or skipped.
    fn finish_directories(&self, made: &[usize]) -> FmResult<()> {
        let cancellable = &self.reporter.cancellable;
        for index in made.iter().rev() {
            let CopyItem::Directory { source, target } = &self.items[*index] else {
                continue;
            };
            if !gfile::is_far_itself(target) && !self.places.traces.still_at(target) {
                warn!(path = %target.display(), "Another folder is in the place of the one copied");
                continue;
            }
            let info = match gfile::query(source, true, cancellable) {
                Ok(info) => info,
                Err(error) if gfile::is_cancelled(&error) => return Err(FmError::Cancelled),
                Err(error) => {
                    warn!(path = %source.display(), %error, "What the copied directory was like could not be told");
                    continue;
                }
            };
            carry_attributes(source, target, self.carry, cancellable);
            apply_directory_mode(&info, target, self.carry, cancellable);
            self.dates.carry(target, info.modified, cancellable);
        }
        Ok(())
    }
}

/// Takes the folder a merge pours into — a real one only — or makes it, where it is gone since
/// the question, and says whether it made it. A link where a directory of the plan goes is
/// never walked into: merged into, a link to a folder poured the copy into wherever it led, far
/// outside the folder copied into. A merge leaves such a place out beforehand
/// ([`crate::merge::settle`]); this holds for anything that turned up in between.
fn make_directory(target: &Path, cancellable: &gio::Cancellable) -> FmResult<bool> {
    let context = || tr!("Creating the directory {}", format_path_for_display(target));
    match gfile::query(target, false, cancellable) {
        Ok(info) if info.kind == Kind::Dir => Ok(false),
        Ok(_) => Err(FmError::io(std::io::ErrorKind::AlreadyExists.into(), context())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            gfile::make_dir(target, cancellable).io_ctx(context).map(|()| true)
        }
        Err(error) => Err(error).io_ctx(context),
    }
}

/// Recreates a symbolic link — over the file or the link at `target`, where `over` is what the
/// user was shown of it.
///
/// Making a link refuses an existing name, so there the link is made under a temporary name
/// and moved over it — which also means an existing link is swapped as a whole rather than
/// followed. Where the backend has no links at all (WebDAV, mtp) this fails, and says so.
fn create_symlink(
    link_target: &Path,
    target: &Path,
    over: Option<&Info>,
    cleanup: &Cleanup,
    cancellable: &gio::Cancellable,
) -> FmResult<()> {
    let context = || tr!("Creating the symbolic link {}", format_path_for_display(target));

    let Some(seen) = over else {
        return gfile::make_symlink(target, link_target, cancellable).io_ctx(context);
    };

    let temp = gfile::temp_path_beside(target);
    gfile::make_symlink(&temp, link_target, cancellable).io_ctx(context)?;
    let swapped = put_in_place(&temp, target, seen, cleanup);
    if swapped.is_err() {
        let _ = gfile::delete(&temp, cleanup.until(&temp));
    }
    swapped
}

/// Gives the directory at `target`, a copy of the one `source` tells of, its permissions: one
/// of the steps of [`Execution::finish_directories`], which says what they are.
fn apply_directory_mode(
    source: &Info,
    target: &Path,
    carry: Carry,
    cancellable: &gio::Cancellable,
) {
    let made_as = match gfile::query(target, false, cancellable) {
        Ok(made_as) => made_as,
        Err(error) => {
            warn!(path = %target.display(), %error, "The copied directory could not be looked at");
            return;
        }
    };
    let Some(now) = made_as.mode else {
        return;
    };
    let same_owner = made_as.owner.is_some() && made_as.owner == source.owner;
    let mut permissions = modes::carried(source.mode, 0o777, carry, same_owner, modes::umask());
    if carry == Carry::Copy {
        permissions |= now & modes::SET_GROUP_ID;
    }
    if permissions == now & modes::PERMISSION_BITS {
        return;
    }
    if let Err(error) = gfile::set_mode(target, permissions, cancellable) {
        warn!(
            path = %target.display(),
            %error,
            "The permissions could not be applied to the copied directory"
        );
    }
}

// === Replacing a directory that is already at the destination ===

/// A directory moved out of the way so that a copy or a move can take its place.
///
/// "Replace" for a folder cannot simply delete it first. The copy that follows may be
/// cancelled or fail halfway, and the user would be left with neither the old folder
/// nor a complete new one — the very thing [`Destination`] prevents for a single file.
/// So the old folder is renamed aside, and only once the copy has succeeded is it thrown
/// away; anything else puts it back. Both renames stay within the folder
/// ([`gfile::rename_to`]), which is what lets this work on a phone too.
///
/// What it cannot do — put the folder back after a failure, delete the old one after
/// success — goes into `cleanup`, the caller's to say: either way a folder is left
/// beside its place under a hidden name, and only the user can see to it. It used to go to
/// the log alone. `Drop` puts the folder back and says so too, so an early return loses
/// nothing.
struct Displaced<'a> {
    /// Where the folder is now; `None` once it is dealt with.
    aside: Option<PathBuf>,
    original: PathBuf,
    /// It is a folder; a file or a link otherwise ([`put_in_place`]).
    folder: bool,
    cleanup: &'a Cleanup,
}

impl<'a> Displaced<'a> {
    /// Renames the folder at `target` aside. `None` where it is gone already: there is nothing
    /// in the way, and nothing to put back.
    fn take(target: &Path, cleanup: &'a Cleanup) -> FmResult<Option<Self>> {
        Self::take_with(target, true, cleanup, |target, aside| {
            gfile::rename_to(target, aside, cleanup.until(target))
        })
    }

    /// [`Self::take`], the folder renamed by `rename`.
    ///
    /// A rename that reports a failure is believed only once the disk agrees. One that had
    /// happened all the same — every rename in an administrator's place did, while
    /// [`gfile::rename_in_place`] asked for a path GIO had none of — left the folder hidden
    /// under its aside name, and nothing put it back. So a folder gone from its place and
    /// found under the aside name is put back. With the folder still in its place nothing is
    /// touched, whatever the aside name holds.
    ///
    /// A folder with another disk mounted in it is not replaced: the disk would go aside with it,
    /// and the old folder is deleted in the end.
    fn take_with(
        target: &Path,
        folder: bool,
        cleanup: &'a Cleanup,
        rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
    ) -> FmResult<Option<Self>> {
        let replacing = || match folder {
            true => tr!("Replacing the folder {}", format_path_for_display(target)),
            false => tr!("Replacing the file {}", format_path_for_display(target)),
        };
        if folder && let Some(disk) = crate::mounts::inside([target]).concat().first() {
            return Err(FmError::io(within::another_disk_at(disk), replacing()));
        }
        let aside = gfile::temp_path_beside(target);
        let displaced =
            |aside| Self { aside: Some(aside), original: target.to_path_buf(), folder, cleanup };
        let error = match rename(target, &aside) {
            Ok(()) => return Ok(Some(displaced(aside))),
            Err(error) => error,
        };
        let until = cleanup.until(target);
        if gfile::is_cancelled(&error) {
            cleanup.say(tr!(
                "\"{}\" was being put aside when the server or the disk stopped answering. If it is not in its place, it is beside it, under the name \"{}\".",
                format_path_for_display(target),
                name_of(&aside)
            ));
        } else if gfile::absent(target, until) && gfile::exists(&aside, until) {
            warn!(
                path = %target.display(),
                %error,
                "It was moved aside though the rename said it failed"
            );
            displaced(aside).put_back(&[], &Traces::default());
        } else if gfile::absent(target, until) {
            warn!(path = %target.display(), "What was to be replaced is gone already");
            return Ok(None);
        }
        Err(FmError::io(error, replacing()))
    }

    /// The copy succeeded: the old directory is no longer needed. One that cannot be
    /// deleted stays beside the new one, and is said.
    fn commit(mut self) {
        let Some(aside) = self.aside.take() else { return };
        let until = self.cleanup.until(&aside);
        if let Err(error) = within::delete_tree(&aside, until, || self.cleanup.heard()) {
            warn!(
                path = %self.original.display(),
                %error,
                "Failed to remove what was replaced"
            );
            let original = format_path_for_display(&self.original);
            let aside = name_of(&aside);
            self.cleanup.say(if self.folder {
                tr!(
                    "The old folder \"{}\" could not be deleted: it is beside the new one, under the name \"{}\" ({})",
                    original,
                    aside,
                    why(&error)
                )
            } else {
                tr!(
                    "The old file \"{}\" could not be deleted: it is beside the new one, under the name \"{}\" ({})",
                    original,
                    aside,
                    why(&error)
                )
            });
        }
    }

    /// The copy did not succeed: puts the old directory back where it was, and takes away what
    /// the copy had `made` in its place — what it made, in order, and nothing else: only what
    /// is still as the copy left it (`traces`).
    fn put_back(mut self, made: &[&Path], traces: &Traces) {
        self.restore(made, traces);
    }

    /// [`Self::put_back`].
    ///
    /// What stands in the folder's place is the copy's own only where the copy made it: a
    /// place that was empty for as long as the old folder stood aside may have been taken by
    /// another program, and after a move that failed — it moves whole or not at all — by
    /// nobody else. That is left where it is, and the old folder beside it. It used to be
    /// deleted as an unfinished copy, whatever it was, and so was everything another program
    /// had put into the copy's own folder.
    ///
    /// The copy's own is renamed out of the way first — an instant, as putting the old
    /// folder back is — and deleted last, since that can take a while: it used to be
    /// deleted first, and a window closed meanwhile left the old folder hidden. Where it
    /// cannot be renamed, it is deleted where it is.
    fn restore(&mut self, made: &[&Path], traces: &Traces) {
        let Some(aside) = self.aside.take() else { return };
        let original = self.original.as_path();
        let until = self.cleanup.until(original);

        let mut unfinished = None;
        if let Ok(there) = gfile::query(original, false, until) {
            if !traces.left(original, &there) {
                warn!(
                    path = %original.display(),
                    "Something stands where what was replaced was; it is left beside it"
                );
                self.cleanup.say(if self.folder {
                    tr!(
                        "The folder \"{}\" was not put back: something else is in its place now, and the old one is beside it, under the name \"{}\"",
                        format_path_for_display(original),
                        name_of(&aside)
                    )
                } else {
                    tr!(
                        "The file \"{}\" was not put back: something else is in its place now, and the old one is beside it, under the name \"{}\"",
                        format_path_for_display(original),
                        name_of(&aside)
                    )
                });
                return;
            }
            let out_of_the_way = gfile::temp_path_beside(original);
            match gfile::rename_to(original, &out_of_the_way, until) {
                Ok(()) => unfinished = Some(out_of_the_way),
                // Whatever of it stays keeps the old folder out, which is said below.
                Err(_) => drop(delete_made(made, traces, original, original, self.cleanup)),
            }
        }

        if let Err(error) = gfile::rename_to(&aside, original, until) {
            warn!(
                path = %original.display(),
                %error,
                "Failed to restore what was replaced after a failed copy"
            );
            self.cleanup.say(if self.folder {
                tr!(
                    "The folder \"{}\" could not be put back: the old one is beside it, under the name \"{}\" ({})",
                    format_path_for_display(original),
                    name_of(&aside),
                    why(&error)
                )
            } else {
                tr!(
                    "The file \"{}\" could not be put back: the old one is beside it, under the name \"{}\" ({})",
                    format_path_for_display(original),
                    name_of(&aside),
                    why(&error)
                )
            });
        }

        let Some(unfinished) = unfinished else { return };
        match delete_made(made, traces, original, &unfinished, self.cleanup) {
            Ok(true) => {}
            Ok(false) => {
                warn!(path = %unfinished.display(), "Files of others were in an unfinished copy");
                self.cleanup.say(tr!(
                    "While the folder \"{}\" was being copied, other files turned up in it. They are beside it, under the name \"{}\".",
                    format_path_for_display(original),
                    name_of(&unfinished)
                ));
            }
            Err(error) => {
                warn!(
                    path = %unfinished.display(),
                    %error,
                    "Failed to remove what a failed copy had written"
                );
                self.cleanup.say(tr!(
                    "The unfinished copy of \"{}\" could not be deleted: it is beside it, under the name \"{}\" ({})",
                    format_path_for_display(original),
                    name_of(&unfinished),
                    why(&error)
                ));
            }
        }
    }
}

impl Drop for Displaced<'_> {
    fn drop(&mut self) {
        // Still moved aside: neither `commit` nor `put_back` was reached — a move that failed,
        // an early return, a panic. It goes back, unless something is in its place.
        self.restore(&[], &Traces::default());
    }
}

/// Deletes what a copy `made` under `original`, all of it at `place` now: the last first, so
/// that each folder comes after what is in it, and nothing else. What is not as the copy left it
/// (`traces`) is somebody's by now, and stays, and a folder that something of somebody else's is
/// in stays with that. `false` where something is left at `place`.
fn delete_made(
    made: &[&Path],
    traces: &Traces,
    original: &Path,
    place: &Path,
    cleanup: &Cleanup,
) -> std::io::Result<bool> {
    let until = cleanup.until(place);
    let mut first_error = None;
    let mut around = Within::around(place, until)?.by_listings();
    for path in made.iter().rev() {
        let at = match path.strip_prefix(original) {
            Ok(below) if !below.as_os_str().is_empty() => place.join(below),
            _ => place.to_path_buf(),
        };
        let trace = traces.of(path).cloned();
        let is_it = move |now: &Info| trace.is_some_and(|trace| trace.is(now));
        if let Err(error) = around.delete(&at, is_it, until).inspect(|()| cleanup.heard())
            && error.kind() != std::io::ErrorKind::NotFound
            && !within::is_another(&error)
        {
            // Not empty is said by each backend in words of its own, so it is asked.
            if !gfile::holds_anything(&at, until).unwrap_or(false) {
                first_error.get_or_insert(error);
            }
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    match gfile::query(place, false, until) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// The last component of a path, as it is shown: what a folder left beside its place is
/// called there.
fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Moves `source` to `target` within one volume — over what is there only where the user
/// answered about it, and only while it is still that: `over`, as it was shown to them.
/// Anything else there fails the move with `AlreadyExists` ([`FmError::is_already_there`]),
/// as it would a copy ([`Places`]).
///
/// The same-volume twin of a copy that replaces a folder. `rename` on its own cannot do
/// that: it refuses a destination directory that is not empty, which is why "Replace" on a
/// folder used to end as "Nothing was moved" and no reason at all. So the old directory is
/// moved aside — not deleted — and thrown away only once the source has really arrived;
/// anything that goes wrong puts it back, and the source is still where it was. A file or a
/// link is replaced by the move itself.
///
/// A free function rather than an exported [`Displaced`]: that type is only correct if
/// `commit` is reached on exactly the successful path, and handing that contract to a
/// module full of continuations and thread guards invites getting it wrong. This hands out
/// the result instead. Runs on a worker thread — the renames are instant, but the
/// deletion that finally clears the displaced copy is not.
///
/// If the process dies between the displacement and the commit, the old folder survives as
/// a `.grustyfm-tmp-*` entry beside the destination. That is already true of every F5
/// replace, and it is the safe direction to fail in. What could not be put back or
/// cleared away while the process lived is said in `cleanup`.
///
/// **A move that says it failed is believed only once the disk agrees**, as a rename aside
/// is ([`Displaced::take_with`]): with the source gone and something in a place
/// that was empty before it — free, or its folder taken aside — the move happened, and is
/// done with as one. Putting the old folder back used to delete what stood there as an
/// unfinished copy, and that was the source, moved. A file put over a file is not judged
/// so: the file there before is no sign of anything.
///
/// **A file is not moved over another name of itself**, a hard link: `rename(2)` says it is done
/// and leaves both. Refused, as a copy is, where it was reported and journalled as moved.
///
/// `cancellable` stops it before the source is moved. The move itself is one request, which
/// either happens or does not, and a cancellation in the middle of it says nothing of which: so
/// it is waited for, as what is cleared away is ([`Cleanup::until`]).
pub(crate) fn rename_over(
    source: &Path,
    target: &Path,
    over: Option<&Info>,
    cleanup: &Cleanup,
    cancellable: &gio::Cancellable,
) -> FmResult<()> {
    if over.is_some() && gfile::same_object(source, target, cancellable) {
        return Err(FmError::SameFile(source.to_path_buf()));
    }
    let until =
        if gfile::is_far_itself(source) { cleanup.until(source) } else { cleanup.until(target) };
    let mv = |source: &Path, target: &Path, overwrite| {
        if overwrite {
            gfile::move_to(source, target, until)
        } else {
            gfile::move_new(source, target, until)
        }
    };
    let moved = rename_over_with(source, target, over, false, cleanup, cancellable, mv);
    if moved.as_ref().is_err_and(FmError::is_cancelled) && until.is_cancelled() {
        cleanup.say(tr!(
            "\"{}\" was being moved when the server or the disk stopped answering. Look whether it is in its old place or in the new one: \"{}\".",
            format_path_for_display(source),
            format_path_for_display(target)
        ));
    }
    moved
}

/// Puts the file at `whole`, written beside its place ([`Destination`]), there: `place`, over
/// what is `seen` there.
///
/// On this machine's disks that is one `rename(2)` over the old one. **On a server**
/// the old one is renamed aside, the new one to the name, and the old one deleted — three
/// renames within one folder, which every backend does ([`gfile::rename_to`]), and at every
/// moment both are whole under some name. A move over it would not do: sftp's deletes the file
/// there and then renames, mtp refuses one within a folder, and gphoto2 downloads the file and
/// uploads it again. In an administrator's place it is a move after all, `rename(2)` by the
/// backend: a file of the system's is not to be missing for a moment.
fn put_in_place(whole: &Path, place: &Path, seen: &Info, cleanup: &Cleanup) -> FmResult<()> {
    let at_once = crate::admin::is_admin(place) || gfile::file(place).is_native();
    let until = cleanup.until(place);
    rename_over_with(whole, place, Some(seen), !at_once, cleanup, until, |whole, place, over| {
        if over {
            gfile::move_to(whole, place, until)
        } else {
            gfile::rename_to(whole, place, until)
        }
    })
}

/// [`rename_over`], the source moved to the target by `move_`, which is told whether over the
/// file or the link there. `files_aside`: those are moved aside first too, as a folder is.
fn rename_over_with(
    source: &Path,
    target: &Path,
    over: Option<&Info>,
    files_aside: bool,
    cleanup: &Cleanup,
    cancellable: &gio::Cancellable,
    move_: impl Fn(&Path, &Path, bool) -> std::io::Result<()>,
) -> FmResult<()> {
    let context =
        || tr!("Moving {} to {}", format_path_for_display(source), format_path_for_display(target));
    let there = match over {
        None => None,
        Some(seen) => match gfile::query(target, false, cancellable) {
            Ok(there) if there.still(seen) => Some(there.kind),
            Ok(_) => {
                return Err(FmError::io(std::io::ErrorKind::AlreadyExists.into(), context()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error)
                    .io_ctx(|| tr!("Metadata of {}", format_path_for_display(target)));
            }
        },
    };
    if cancellable.is_cancelled() {
        return Err(FmError::Cancelled);
    }
    let displaced = match there {
        Some(kind) if files_aside || kind == Kind::Dir => {
            Displaced::take_with(target, kind == Kind::Dir, cleanup, |target, aside| {
                gfile::rename_to(target, aside, cleanup.until(target))
            })?
        }
        _ => None,
    };
    let overwrite = there.is_some_and(|kind| kind != Kind::Dir) && !files_aside;

    // On the `?` path `displaced` is dropped without `commit`, and its `Drop` puts the
    // old directory back — or leaves it beside what stands in its place.
    let moved = move_(source, target, overwrite);
    if let Err(error) = &moved
        && !overwrite
        && gfile::absent(source, cleanup.until(source))
        && gfile::exists(target, cleanup.until(target))
    {
        warn!(
            source = %source.display(),
            target = %target.display(),
            %error,
            "A move happened though the backend said it failed"
        );
    } else {
        moved.io_ctx(context)?;
    }

    crate::placed::note(target);

    if let Some(displaced) = displaced {
        displaced.commit();
    }
    Ok(())
}

// === Running a whole operation off the main thread ===

/// What a copy operation left behind.
///
/// The plan travels back to the caller because it is the only accurate record of what
/// was actually copied: the checksum pass verifies exactly these files, and the panel
/// refresh happens whatever the result. A bare `Result` could say only whether the
/// operation finished, not what it did.
pub struct CopyOutcome {
    pub plan: CopyPlan,
    pub result: FmResult<()>,
    /// What the copy did at the top, in the plan's order — of a copy stopped or failed
    /// halfway, only that: what the journal keeps of it ([`Places::done`]).
    pub done: Vec<PathBuf>,
    /// Of that, what it made where nothing stood before it, and was there at the end, with
    /// what it was like then ([`crate::fingerprint`]; `None` where that could not be
    /// told): what undoing it may take away, while it is still so. Not what it replaced or
    /// poured into — that would go with it.
    pub created: Vec<(PathBuf, Option<u64>)>,
    /// Files a merge found already there and left as they were, by the answer given.
    pub kept: Vec<PathBuf>,
    /// What was not copied, its place at the destination being taken: a folder where a file
    /// is, something nobody was asked about, a name the disk takes for another's.
    pub mismatches: Vec<Mismatch>,
    /// What could not be read, and the user had the copy go on without; and the folders that for
    /// that reason replaced nothing.
    pub unread: Vec<Unread>,
    pub not_replaced: Vec<PathBuf>,
    /// What the copy left for the user to see to ([`Cleanup`]).
    pub left_aside: Vec<String>,
}

impl CopyOutcome {
    /// A copy that came to nothing before it started.
    fn failed(error: FmError) -> Self {
        CopyOutcome {
            plan: CopyPlan::default(),
            result: Err(error),
            done: Vec::new(),
            created: Vec::new(),
            kept: Vec::new(),
            mismatches: Vec::new(),
            unread: Vec::new(),
            not_replaced: Vec::new(),
            left_aside: Vec::new(),
        }
    }
}

/// Works out the plan and carries it out, both off the main thread.
///
/// Two hops: a worker walks the source tree and builds the plan — doing that on the main
/// thread froze the window on a slow disk or a large tree, with no way to cancel — then
/// the same worker carries it out, and the result comes back through `on_complete` on the
/// main thread. Non-`Send` state that callback captures (the dialog, the panels) goes
/// through a [`Carried`](crate::thread_pool::Carried).
///
/// There used to be a third hop through the main thread in the middle, whose only job was
/// to build a widget row per file and *then* take the reporter, because the reporter
/// snapshotted those rows' counters. The dialog no longer holds a row per file, so the
/// reporter is a handful of `Arc`s that can be taken at any moment and simply handed in
/// here. It carries the file count to the window the same way it carries the byte total.
///
/// `rename` names the copy of a single source, see
/// [`crate::copy_plan::build_copy_plan_named`]. `answers` is all that may be written over at
/// the destination ([`Places`]).
#[allow(clippy::too_many_arguments)]
pub fn copy_async<C>(
    sources: Vec<PathBuf>,
    target_dir: PathBuf,
    rename: Option<std::ffi::OsString>,
    symlink_mode: crate::copy_plan::SymlinkMode,
    answers: Answers,
    write_mode: WriteMode,
    reporter: MultiFileProgressReporter,
    on_complete: C,
) where
    C: FnOnce(CopyOutcome) + Send + 'static,
{
    debug!(count = sources.len(), target = %target_dir.display(), ?symlink_mode, "Starting a copy");

    // A thread of its own, not one of the shared pool: a copy may be paused for as long as
    // the user likes, and several may run — see `crate::operations`.
    crate::thread_pool::spawn_own("operation", move || {
        let plan = match crate::copy_plan::build_copy_plan_named(
            &sources,
            &target_dir,
            rename.as_deref(),
            symlink_mode,
            &[],
            crate::copy_plan::Unreadable::Asked(&reporter, &answers.places),
            &reporter.cancellable,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                glib::idle_add_once(move || on_complete(CopyOutcome::failed(error)));
                return;
            }
        };

        let settled = Places::settle(
            plan,
            &target_dir,
            &answers.places,
            &answers.files,
            &reporter.cancellable,
        );
        let (settled, mut places) = match settled {
            Ok(settled) => settled,
            Err(error) => {
                glib::idle_add_once(move || on_complete(CopyOutcome::failed(error)));
                return;
            }
        };

        let cleanup = Cleanup::of(&reporter);
        let result = execute_copy_plan(&settled.plan, &reporter, write_mode, &mut places, &cleanup);

        // What the copy did not come to, or took away itself — a file left half-written by a
        // stop — is not there to be taken away by an undo.
        let created = made_by(std::mem::take(&mut places.made), &places.traces, &reporter);
        let mut plan = settled.plan;
        places.drop_left_out(&mut plan);
        let mut mismatches = settled.mismatches;
        mismatches.append(&mut places.left);
        let mut unread = std::mem::take(&mut plan.unread);
        unread.append(&mut places.unread);
        let mut not_replaced = std::mem::take(&mut plan.not_replaced);
        not_replaced.append(&mut places.not_replaced);

        glib::idle_add_once(move || {
            on_complete(CopyOutcome {
                plan,
                result,
                done: places.done,
                created,
                kept: settled.kept,
                mismatches,
                unread,
                not_replaced,
                left_aside: cleanup.into_messages(),
            });
        });
    });
}

/// What the copy `made`, each with what it is like now that the copy is over
/// ([`crate::fingerprint`]): what the copy left of it (`traces`), and not what others have put there
/// meanwhile. One no longer there is left out.
///
/// A copy that was stopped still made what it made, and undoing it needs to know what that was
/// like: so of one it is looked at after all, but for no longer than its patience lasts, and
/// all of it together. Stopped in the looking, a copy is still one that was made. What was not
/// looked at in time is kept without its likeness, and undoing it asks.
pub(crate) fn made_by(
    made: Vec<PathBuf>,
    traces: &Traces,
    reporter: &MultiFileProgressReporter,
) -> Vec<(PathBuf, Option<u64>)> {
    let until = if reporter.is_cancelled() {
        reporter.patience.over().clone()
    } else {
        reporter.cancellable.clone()
    };
    made.into_iter()
        .filter_map(|target| match crate::fingerprint::of_left(&target, traces, &until) {
            Ok(print) => Some((target, Some(print.value))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                warn!(path = %target.display(), %error, "What the copy made could not be looked at; undoing it will ask");
                Some((target, None))
            }
        })
        .collect()
}

/// Something done while a copy is in the middle of a file, its first block written and the end of
/// it not come to: for the tests that have the tree changed between the steps of an operation.
#[cfg(test)]
pub(crate) mod halfway {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    type Then = Box<dyn FnOnce()>;

    thread_local! {
        static THEN: RefCell<Vec<(PathBuf, Then)>> = const { RefCell::new(Vec::new()) };
    }

    /// Does `work`, and `then` as a copy made by it on this thread is halfway through the file
    /// `source`, which is not to be empty.
    pub fn through<T>(source: &Path, then: impl FnOnce() + 'static, work: impl FnOnce() -> T) -> T {
        THEN.with_borrow_mut(|waiting| waiting.push((source.to_path_buf(), Box::new(then))));
        let came = work();
        let left = THEN.take();
        assert!(left.is_empty(), "the copy never came to {:?}", left[0].0);
        came
    }

    pub(super) fn reached(source: &Path) {
        let then = THEN.with_borrow_mut(|waiting| {
            let at = waiting.iter().position(|(file, _)| file == source)?;
            Some(waiting.remove(at).1)
        });
        if let Some(then) = then {
            then();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn make_temp_file(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, content).unwrap();
        p
    }

    /// Every name in a directory, hidden ones included, sorted.
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    /// Copies with a 1 KB buffer and cancels the `Cancellable` once the first block is
    /// written — the copy is then interrupted inside GIO, halfway through the file, with
    /// a partial temporary file on disk.
    fn copy_cancelled_after_one_block(src: &Path, dst: &Path) -> FmError {
        use gio::prelude::CancellableExt;
        let cancellable = gio::Cancellable::new();
        let mut buf = vec![0u8; 1024];
        copy_file_buffered(
            src,
            dst,
            &mut buf,
            || false,
            |_| cancellable.cancel(),
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &cancellable,
        )
        .unwrap_err()
    }

    fn make_temp_dir(parent: &Path, name: &str) -> PathBuf {
        let p = parent.join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[cfg(unix)]
    fn make_symlink(target: &Path, link_path: &Path) {
        std::os::unix::fs::symlink(target, link_path).unwrap();
    }

    use crate::copy_plan::SymlinkMode;

    // === copy_file_buffered ===

    #[test]
    fn copy_file_buffered_copies_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"hello world");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        copy_file_buffered(
            &src,
            &dst,
            &mut buf,
            || false,
            |_| {},
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "hello world");
    }

    /// Copying a file onto itself is refused rather than attempted.
    #[test]
    fn copy_file_buffered_refuses_self_copy_and_keeps_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"important");
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(
            &src,
            &src,
            &mut buf,
            || false,
            |_| {},
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap_err();
        assert!(matches!(err, FmError::SameFile(_)), "got: {err:?}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "important");
    }

    #[cfg(unix)]
    #[test]
    fn copy_file_buffered_refuses_self_copy_through_symlink() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"important");
        let link = tmp.path().join("link.txt");
        make_symlink(&src, &link);
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(
            &src,
            &link,
            &mut buf,
            || false,
            |_| {},
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap_err();
        assert!(matches!(err, FmError::SameFile(_)), "got: {err:?}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "important");
    }

    #[cfg(unix)]
    #[test]
    fn copy_file_buffered_refuses_self_copy_through_hard_link() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"important");
        let twin = tmp.path().join("twin.txt");
        std::fs::hard_link(&src, &twin).unwrap();
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(
            &src,
            &twin,
            &mut buf,
            || false,
            |_| {},
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap_err();
        assert!(matches!(err, FmError::SameFile(_)), "got: {err:?}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "important");
    }

    #[test]
    fn copy_file_buffered_cancellation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"data");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(
            &src,
            &dst,
            &mut buf,
            || true,
            |_| {},
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap_err();
        assert!(err.is_cancelled());
        assert!(!dst.exists(), "a cancelled copy left a half-written destination");
    }

    /// The destination is written aside and renamed in, so an interrupted copy must
    /// leave the previous version untouched. It used to be opened with truncation
    /// before the first byte was read, which zeroed it before anything could go wrong.
    #[test]
    fn copy_file_buffered_cancellation_keeps_the_previous_destination() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"new content");
        let dst = make_temp_file(tmp.path(), "dst.txt", b"precious old content");
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(
            &src,
            &dst,
            &mut buf,
            || true,
            |_| {},
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap_err();

        assert!(err.is_cancelled());
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "precious old content");
    }

    /// Nothing of the abandoned copy may be left lying next to the destination.
    #[test]
    fn copy_file_buffered_cancellation_leaves_no_temporary_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"data");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        copy_file_buffered(
            &src,
            &dst,
            &mut buf,
            || true,
            |_| {},
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap_err();

        assert_eq!(entries(tmp.path()), vec!["src.txt"]);
    }

    /// A new file is written under its own name from the first byte, so a copy stopped
    /// halfway has to take it away again.
    #[test]
    fn a_new_file_cancelled_halfway_is_removed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.bin", &[7u8; 3000]);
        let dst = tmp.path().join("dst.bin");

        assert!(copy_cancelled_after_one_block(&src, &dst).is_cancelled());
        assert_eq!(entries(tmp.path()), vec!["src.bin"]);
    }

    /// Stopped halfway through replacing a file: the old content stays, and GIO's own
    /// temporary file goes. Dropping the stream unclosed instead would have let its
    /// finalizer complete the replacement with the partial content.
    #[test]
    fn a_replacement_cancelled_halfway_keeps_the_old_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.bin", &[7u8; 3000]);
        let dst = make_temp_file(tmp.path(), "dst.bin", b"precious old content");

        assert!(copy_cancelled_after_one_block(&src, &dst).is_cancelled());
        assert_eq!(std::fs::read(&dst).unwrap(), b"precious old content");
        assert_eq!(entries(tmp.path()), vec!["dst.bin", "src.bin"]);
    }

    /// A file that is there all the same — another program's, or one a look that failed could
    /// not see — is no file the copy made: it is not written over, and an abandoned copy must
    /// not delete it. Nor must one written over it, where that was the answer.
    #[test]
    fn a_file_the_copy_did_not_make_is_not_deleted_with_an_abandoned_copy() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dst = make_temp_file(tmp.path(), "dst.bin", b"somebody else's");

        let left_aside = Cleanup::default();
        let open =
            |over| Destination::open(&dst, WriteMode::Cached, over, &left_aside, &gfile::never());
        let refused = open(None).err().unwrap();
        assert!(refused.is_already_there(), "{refused}");
        {
            let mut destination = open(Some(&seen(&dst))).unwrap();
            destination.write_block(&[7u8; 100], &gfile::never()).unwrap();
            // Dropped without close — as on a failure or a cancellation.
        }

        assert_eq!(std::fs::read(&dst).unwrap(), b"somebody else's");
        assert_eq!(entries(tmp.path()), vec!["dst.bin"]);
    }

    /// ...while one it made is: a half-written copy under the file's own name would pass for
    /// the whole of it.
    #[test]
    fn a_file_the_copy_made_goes_with_an_abandoned_copy() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dst = tmp.path().join("dst.bin");

        {
            let left_aside = Cleanup::default();
            let mut destination =
                Destination::open(&dst, WriteMode::Cached, None, &left_aside, &gfile::never())
                    .unwrap();
            destination.write_block(&[7u8; 100], &gfile::never()).unwrap();
        }

        assert!(entries(tmp.path()).is_empty(), "the half-written copy stayed");
    }

    /// Between two far away places a copy brings over what it does between two folders here: a
    /// file of several blocks, an empty one, a link and the date, over a file that is there too.
    #[test]
    fn a_copy_between_far_places_is_the_copy_it_always_is() {
        let tmp = tempfile::TempDir::new().unwrap();
        let _far = crate::mounts::pretended::mounted_at(tmp.path());
        let tree = make_temp_dir(tmp.path(), "tree");
        let content: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
        set_date(&make_temp_file(&tree, "big.bin", &content), on_day(3));
        make_temp_file(&tree, "empty", b"");
        std::os::unix::fs::symlink("big.bin", tree.join("link")).unwrap();
        let dst = make_temp_dir(tmp.path(), "dst");
        let sources = [tree.clone()];

        copy_by(&sources, &dst, &Answers::default()).result.unwrap();
        let ran = copy_by(&sources, &dst, &replace(&sources, &dst));
        ran.result.unwrap();

        assert_eq!(ran.left_aside, Vec::<String>::new());
        assert_eq!(entries(&dst), ["tree"]);
        assert_eq!(entries(&dst.join("tree")), ["big.bin", "empty", "link"]);
        assert!(std::fs::read(dst.join("tree/big.bin")).unwrap() == content);
        assert_eq!(std::fs::read_link(dst.join("tree/link")).unwrap(), Path::new("big.bin"));
        let when = |path: PathBuf| std::fs::metadata(path).unwrap().modified().unwrap();
        assert_eq!(when(dst.join("tree/big.bin")), when(tree.join("big.bin")));
    }

    /// What a stopped copy has to clear away on a far disk is waited for while there is patience,
    /// and after that nothing more is touched there: it is said what stays, and why.
    #[test]
    fn what_a_far_disk_does_not_let_go_of_in_time_is_said() {
        let tmp = tempfile::TempDir::new().unwrap();
        let _far = crate::mounts::pretended::mounted_at(tmp.path());
        let dst = tmp.path().join("dst.bin");
        let old = make_temp_dir(tmp.path(), "old");
        let stopped = |patience_lost: bool| {
            let cleanup = Cleanup::default();
            {
                let nobody = gfile::never();
                let mut destination =
                    Destination::open(&dst, WriteMode::Cached, None, &cleanup, &nobody).unwrap();
                destination.write_block(b"a piece", &nobody).unwrap();
                let _aside = Displaced::take(&old, &cleanup).unwrap().unwrap();
                if patience_lost {
                    cleanup.patience.over().cancel();
                }
            }
            cleanup.into_messages()
        };

        assert_eq!(stopped(false), Vec::<String>::new());
        assert_eq!(entries(tmp.path()), ["old"]);

        let said = stopped(true);
        let left = entries(tmp.path());
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].contains("old") && said[0].contains(&left[0]), "{said:?} {left:?}");
        assert!(said[1].contains("dst.bin"), "{said:?}");
        let why = "the server or the disk does not answer";
        assert!(said.iter().all(|line| line.contains(why)), "{said:?}");
        assert_eq!((left.len(), left[1].as_str()), (2, "dst.bin"));
    }

    /// A stopped copy whose server does not say in time what the copies are like is a copy all
    /// the same: they are noted without it, and undoing them asks.
    #[test]
    fn a_copy_not_looked_at_in_time_is_noted_without_its_likeness() {
        let tmp = tempfile::TempDir::new().unwrap();
        let _far = crate::mounts::pretended::mounted_at(tmp.path());
        let copy = make_temp_file(tmp.path(), "a.txt", b"a");
        let mut reporter = MultiFileProgressReporter::detached();
        let traces = Traces::of_all_at(&copy);
        let made_by = |reporter: &_| made_by(vec![copy.clone()], &traces, reporter);
        assert!(matches!(made_by(&reporter)[..], [(_, Some(_))]));

        reporter.cancel();
        assert!(matches!(made_by(&reporter)[..], [(_, Some(_))]));
        reporter.patience = Patience::lost();
        assert_eq!(made_by(&reporter), [(copy.clone(), None)]);
    }

    /// Replaces `dst` by a file written beside it; what `then` does with it before it is closed
    /// or given up.
    fn replaced_beside(dst: &Path, then: impl FnOnce(&mut Destination)) -> Vec<String> {
        let left_aside = Cleanup::default();
        let shown = seen(dst);
        let (mode, never) = (WriteMode::Cached, gfile::never());
        let mut destination =
            Destination::open(dst, mode, Some(&shown), &left_aside, &never).unwrap();
        destination.write_block(b"the new", &gfile::never()).unwrap();
        then(&mut destination);
        drop(destination);
        left_aside.into_messages()
    }

    /// On a server a file given up is completed all the same: gvfsd takes the client's going
    /// for the end of it. "Replace" stopped halfway left a piece of the new file there and
    /// nothing of the old one. So the old one stays in its place until the new one is whole.
    #[test]
    fn what_replaces_a_file_leaves_the_old_one_until_it_is_whole() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dst = make_temp_file(tmp.path(), "dst.bin", b"the old");

        let left = replaced_beside(&dst, |_| {
            assert_eq!(std::fs::read(&dst).unwrap(), b"the old");
            assert_eq!(entries(tmp.path()).len(), 2);
        });
        assert_eq!(std::fs::read(&dst).unwrap(), b"the old");
        assert_eq!(entries(tmp.path()), ["dst.bin"]);

        let left_when_whole =
            replaced_beside(&dst, |destination| destination.close(&gfile::never()).unwrap());
        assert_eq!(std::fs::read(&dst).unwrap(), b"the new");
        assert_eq!(entries(tmp.path()), ["dst.bin"]);
        assert_eq!((left, left_when_whole), (Vec::new(), Vec::new()));
    }

    /// What has come to the place while the new file was being written is not what the user
    /// answered about: it stays, and the new file goes.
    #[test]
    fn a_file_changed_while_its_replacement_was_written_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dst = make_temp_file(tmp.path(), "dst.bin", b"the old");

        replaced_beside(&dst, |destination| {
            std::fs::write(&dst, b"somebody else's work").unwrap();
            let refused = destination.close(&gfile::never()).unwrap_err();
            assert!(refused.is_already_there(), "{refused}");
        });
        assert_eq!(std::fs::read(&dst).unwrap(), b"somebody else's work");
        assert_eq!(entries(tmp.path()), ["dst.bin"]);
    }

    /// The same of a whole copy with the answer "Replace", which a big file makes last for
    /// minutes: what was saved to the file at the destination meanwhile stays, and is said. It
    /// went with nothing said, the look at it being over before the first byte. The bar goes by
    /// what is left to copy.
    #[test]
    fn work_saved_to_a_file_while_it_was_being_replaced_stays() {
        use std::sync::atomic::Ordering::Relaxed;
        let tmp = tempfile::TempDir::new().unwrap();
        let (src, dst) = (make_temp_dir(tmp.path(), "src"), make_temp_dir(tmp.path(), "dst"));
        let sources = ["big.bin", "other.txt"].map(|name| make_temp_file(&src, name, b"new"));
        let theirs = make_temp_file(&dst, "big.bin", b"old");
        let answers = replace(&sources, &dst);
        let reporter = MultiFileProgressReporter::detached();
        let saved = theirs.clone();

        let ran = halfway::through(
            &sources[0],
            move || std::fs::write(saved, b"an hour of work").unwrap(),
            || copy_reported(&sources, &dst, &answers, &reporter, || {}),
        );

        ran.result.as_ref().unwrap();
        assert_eq!(std::fs::read(&theirs).unwrap(), b"an hour of work");
        assert_eq!(ran.left(&dst), [("big.bin".to_string(), Clash::Changed)]);
        assert_eq!(entries(&dst), ["big.bin", "other.txt"]);
        assert_eq!(ran.places.done, [dst.join("other.txt")]);
        assert_eq!((reporter.get_copied(), reporter.total_bytes.load(Relaxed)), (3, 3));
    }

    /// A file written to under a name that something of somebody else's has by the end is not
    /// the copy any more: what is there is not given the source's permissions and its date, and
    /// it is said that the copy is not there.
    #[test]
    fn a_file_put_in_the_place_of_the_one_being_copied_is_not_taken_for_it() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::Ordering::Relaxed;
        let tmp = tempfile::TempDir::new().unwrap();
        let (src, dst) = (make_temp_dir(tmp.path(), "src"), make_temp_dir(tmp.path(), "dst"));
        let sources = ["big.bin", "other.txt"].map(|name| make_temp_file(&src, name, b"new"));
        std::fs::set_permissions(&sources[0], std::fs::Permissions::from_mode(0o777)).unwrap();
        let theirs = dst.join("big.bin");
        let reporter = MultiFileProgressReporter::detached();
        let place = theirs.clone();

        let ran = halfway::through(
            &sources[0],
            move || {
                std::fs::rename(&place, place.with_file_name("taken.bin")).unwrap();
                std::fs::write(&place, b"yes").unwrap();
                std::fs::set_permissions(&place, std::fs::Permissions::from_mode(0o600)).unwrap();
            },
            || copy_reported(&sources, &dst, &Answers::default(), &reporter, || {}),
        );

        ran.result.as_ref().unwrap();
        assert_eq!(ran.left(&dst), [("big.bin".to_string(), Clash::Gone)]);
        assert_eq!(ran.places.made, [dst.join("other.txt")]);
        assert_eq!(std::fs::read(&theirs).unwrap(), b"yes");
        assert_eq!(theirs.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!((reporter.get_copied(), reporter.total_bytes.load(Relaxed)), (3, 3));
    }

    /// The same of a folder: another in its place is not given the permissions of the one copied.
    #[test]
    fn a_folder_put_in_the_place_of_the_one_being_copied_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let (src, dst) = (make_temp_dir(tmp.path(), "src"), make_temp_dir(tmp.path(), "dst"));
        let tree = make_temp_dir(&src, "tree");
        let source = make_temp_file(&tree, "a.txt", b"new");
        std::fs::set_permissions(&tree, std::fs::Permissions::from_mode(0o700)).unwrap();
        let place = dst.join("tree");
        let theirs = place.clone();

        let ran = halfway::through(
            &source,
            move || {
                std::fs::rename(&place, place.with_file_name("taken")).unwrap();
                std::fs::create_dir(&place).unwrap();
                std::fs::set_permissions(&place, std::fs::Permissions::from_mode(0o755)).unwrap();
            },
            || copy_into_free_places(std::slice::from_ref(&tree), &dst),
        );

        ran.result.as_ref().unwrap();
        assert_eq!(ran.left(&dst), [("tree/a.txt".to_string(), Clash::Gone)]);
        assert_eq!(theirs.metadata().unwrap().permissions().mode() & 0o777, 0o755);
    }

    /// Nor is a link put over what is not there any more to be replaced.
    #[test]
    fn a_link_goes_over_nothing_but_what_was_answered_about() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dst = make_temp_file(tmp.path(), "dst", b"old");
        let shown = seen(&dst);
        std::fs::write(&dst, b"somebody else's work").unwrap();

        let (left_aside, never) = (Cleanup::default(), gfile::never());
        let link = |over| create_symlink(Path::new("there"), &dst, Some(over), &left_aside, &never);
        assert!(link(&shown).unwrap_err().is_already_there());
        assert_eq!(std::fs::read(&dst).unwrap(), b"somebody else's work");
        assert_eq!(entries(tmp.path()), ["dst"]);

        link(&seen(&dst)).unwrap();
        assert_eq!(std::fs::read_link(&dst).unwrap(), Path::new("there"));
        assert_eq!(entries(tmp.path()), ["dst"]);
    }

    /// The file at `path` replaced through [`Destination::open`] by one holding `new`, on this
    /// machine's disk.
    fn replaced_here(path: &Path) -> FmResult<()> {
        let left_aside = Cleanup::default();
        let (mode, never) = (WriteMode::Cached, gfile::never());
        let shown = seen(path);
        let mut destination = Destination::open(path, mode, Some(&shown), &left_aside, &never)?;
        destination.write_block(b"new", &never).unwrap();
        let closed = destination.close(&never);
        drop(destination);
        assert_eq!(left_aside.len(), 0, "{left_aside:?}");
        closed
    }

    /// "Replace" about a file that is read-only ended in "Permission denied": GIO opens the old
    /// file for writing first. What may be done to a name is the folder's to say.
    #[test]
    fn a_read_only_file_is_replaced() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dst = make_temp_file(tmp.path(), "dst.bin", b"old");
        set_mode_of(&dst, 0o444);

        replaced_here(&dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"new");
        assert_eq!(entries(tmp.path()), ["dst.bin"]);
    }

    /// Neither may a program that is running be written to, and one is replaced all the same.
    #[test]
    fn a_running_program_is_replaced() {
        let tmp = tempfile::TempDir::new().unwrap();
        let program = tmp.path().join("sleep");
        std::fs::copy("/usr/bin/sleep", &program).unwrap();
        // One of another test's children, begun just then, may still hold the file open for
        // writing, and it cannot be run until that one is on its way.
        let mut running = (0..100)
            .find_map(|_| {
                std::thread::sleep(std::time::Duration::from_millis(5));
                std::process::Command::new(&program).arg("60").spawn().ok()
            })
            .expect("the program did not start");

        let replaced = replaced_here(&program);
        running.kill().unwrap();
        running.wait().unwrap();
        replaced.unwrap();
        assert_eq!(std::fs::read(&program).unwrap(), b"new");
        assert_eq!(entries(tmp.path()), ["sleep"]);
    }

    /// In a folder closed to writing nothing can be put beside the file either, and what is said
    /// is what was said of the file itself.
    #[test]
    fn a_read_only_file_in_a_read_only_folder_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = make_temp_dir(tmp.path(), "closed");
        let dst = make_temp_file(&folder, "dst.bin", b"old");
        set_mode_of(&dst, 0o444);
        set_mode_of(&folder, 0o555);
        // The superuser writes anywhere.
        let as_root = std::fs::File::options().write(true).open(&dst).is_ok();

        let replaced = replaced_here(&dst);
        set_mode_of(&folder, 0o755);
        if !as_root {
            let refused = replaced.unwrap_err().to_string();
            assert!(refused.contains("dst.bin") && !refused.contains(".grustyfm-tmp"), "{refused}");
            assert_eq!(std::fs::read(&dst).unwrap(), b"old");
            assert_eq!(entries(&folder), ["dst.bin"]);
        }
    }

    /// The new file whole and refused its place: the old one, aside by then, goes back.
    #[test]
    fn a_new_file_refused_its_place_leaves_the_old_one_there() {
        let tmp = tempfile::TempDir::new().unwrap();
        let whole = make_temp_file(tmp.path(), "whole", b"the new");
        let dst = make_temp_file(tmp.path(), "dst.bin", b"the old");
        let left_aside = Cleanup::default();

        let refused = rename_over_with(
            &whole,
            &dst,
            Some(&seen(&dst)),
            true,
            &left_aside,
            &gfile::never(),
            |_, _, over| {
                assert!(!over && !dst.exists(), "the old one is still in the way");
                Err(std::io::ErrorKind::PermissionDenied.into())
            },
        );

        assert!(refused.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"the old");
        assert_eq!(entries(tmp.path()), ["dst.bin", "whole"]);
        assert_eq!(left_aside.len(), 0, "{left_aside:?}");
    }

    /// Stopped in the very call that makes the file, a copy is stopped like any other: it said
    /// that it had failed, "Creating …: the operation was cancelled".
    #[test]
    fn a_copy_stopped_as_it_makes_the_file_is_cancelled() {
        use gio::prelude::CancellableExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let cancelled = gio::Cancellable::new();
        cancelled.cancel();
        let there = seen(tmp.path());
        for over in [None, Some(&there)] {
            let dst = tmp.path().join("dst.bin");
            let left_aside = Cleanup::default();
            let error = Destination::open(&dst, WriteMode::Cached, over, &left_aside, &cancelled);
            assert!(error.err().unwrap().is_cancelled(), "over: {}", over.is_some());
        }
    }

    /// Opening the destination by name follows a symbolic link, so replacing a link in
    /// the destination directory used to overwrite the file it pointed at — anywhere on
    /// the disk — and leave the link itself in place. The link must be replaced instead.
    #[cfg(unix)]
    #[test]
    fn copy_file_buffered_replaces_a_symlinked_destination_not_its_target() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"new content");
        let outsider = make_temp_file(tmp.path(), "outsider.txt", b"do not touch me");
        let dst = tmp.path().join("dst.txt");
        make_symlink(&outsider, &dst);
        let mut buf = vec![0u8; 1024];

        copy_file_buffered(
            &src,
            &dst,
            &mut buf,
            || false,
            |_| {},
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap();

        assert_eq!(std::fs::read_to_string(&outsider).unwrap(), "do not touch me");
        assert!(!dst.is_symlink(), "the link survived instead of being replaced");
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "new content");
    }

    /// A private file must not become readable by everyone, and an executable must stay
    /// executable. The mode used to be whatever the umask allowed.
    #[cfg(unix)]
    #[test]
    fn copy_file_buffered_carries_the_source_mode_over() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let mut buf = vec![0u8; 1024];

        for mode in [0o600, 0o700, 0o644] {
            let src = make_temp_file(tmp.path(), &format!("src{mode:o}"), b"data");
            std::fs::set_permissions(&src, std::fs::Permissions::from_mode(mode)).unwrap();
            let dst = tmp.path().join(format!("dst{mode:o}"));

            copy_file_buffered(
                &src,
                &dst,
                &mut buf,
                || false,
                |_| {},
                |_| {},
                WriteMode::Cached,
                Carry::Copy,
                &gfile::never(),
            )
            .unwrap();

            let copied = std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777;
            assert_eq!(copied, mode, "mode {mode:o} was not carried over");
        }
    }

    #[test]
    fn a_pace_holds_the_copy_to_its_rate() {
        let started = std::time::Instant::now();
        let mut pace = Pace::new(100_000_000);
        for _ in 0..20 {
            assert!(pace.wait(1_000_000, &|| false));
        }
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(190),
            "{:?}",
            started.elapsed()
        );
    }

    /// Behind its pace — paused, say — a copy goes on at it, not in a burst to catch up.
    #[test]
    fn a_pace_fallen_behind_makes_up_for_nothing() {
        let mut pace = Pace::new(100_000_000);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let started = std::time::Instant::now();
        for _ in 0..10 {
            assert!(pace.wait(1_000_000, &|| false));
        }
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(90),
            "{:?}",
            started.elapsed()
        );
    }

    /// A gigabyte at a megabyte a second is due in a quarter of an hour; a cancellation is
    /// taken at the first look.
    #[test]
    fn a_pace_gives_way_to_a_cancellation_at_once() {
        let started = std::time::Instant::now();
        let mut pace = Pace::new(1_000_000);
        assert!(!pace.wait(1_000_000_000, &|| true));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(100),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn copy_file_buffered_reports_progress() {
        let tmp = tempfile::TempDir::new().unwrap();
        let content = vec![42u8; 5000];
        let src = make_temp_file(tmp.path(), "src.bin", &content);
        let dst = tmp.path().join("dst.bin");
        let mut buf = vec![0u8; 1024];
        let total = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let total_c = total.clone();

        copy_file_buffered(
            &src,
            &dst,
            &mut buf,
            || false,
            move |bytes| {
                total_c.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
            },
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap();

        assert_eq!(total.load(std::sync::atomic::Ordering::Relaxed), 5000);
    }

    /// Every wait announced is withdrawn, and the flush is the last thing waited on —
    /// that is what lets the window name it while the bar already stands at 100%.
    #[test]
    fn copy_file_buffered_announces_its_waits_and_ends_on_the_flush() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.bin");
        let dst = dir.path().join("dst.bin");
        std::fs::write(&src, vec![7u8; 3000]).unwrap();
        let mut buf = vec![0u8; 1024];
        let waits = std::cell::RefCell::new(Vec::new());

        copy_file_buffered(
            &src,
            &dst,
            &mut buf,
            || false,
            |_| {},
            |wait| {
                waits.borrow_mut().push(wait);
            },
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap();

        let waits = waits.into_inner();
        assert!(waits.chunks(2).all(|pair| pair[0].is_some() && pair[1].is_none()));
        assert_eq!(waits[waits.len() - 2], Some(Wait::Flushing));
        assert!(waits.contains(&Some(Wait::Writing)));
    }

    /// Through the cache a copy waits for no disk — the `fsync` at the end of every file
    /// made a thousand small files onto a stick take many times as long as `cp` — and past
    /// it, asked for so that done means on the disk, each file still ends with one. Each
    /// is announced as the flush; the other flush is the `close`.
    #[test]
    fn only_a_copy_past_the_cache_waits_for_the_disk_at_the_end_of_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.bin");
        std::fs::write(&src, vec![7u8; 3000]).unwrap();
        let flushes = |mode, name: &str| {
            let waits = std::cell::RefCell::new(Vec::new());
            let mut buf = AlignedBuffer::new(BUFFER_SIZE);
            copy_file_buffered(
                &src,
                &dir.path().join(name),
                buf.as_mut_slice(),
                || false,
                |_| {},
                |wait| {
                    waits.borrow_mut().push(wait);
                },
                mode,
                Carry::Copy,
                &gfile::never(),
            )
            .unwrap();
            waits.into_inner().iter().filter(|wait| **wait == Some(Wait::Flushing)).count()
        };

        assert_eq!(
            flushes(WriteMode::Cached, "cached.bin"),
            1,
            "a copy through the cache waited for the disk"
        );
        assert_eq!(
            flushes(WriteMode::Direct, "direct.bin"),
            2,
            "a copy past the cache did not wait for it"
        );
    }

    /// Sizes that exercise every path of the direct write: nothing, less than one sector,
    /// whole sectors only, a tail after whole buffers, and a file that is exactly one
    /// buffer. The temporary directory is on the disk the tests run from (ext4 here), so
    /// `O_DIRECT` is really used; on a filesystem that refuses it, the same test runs the
    /// `O_DSYNC` fallback instead, and the content must come out the same either way.
    #[test]
    fn a_direct_copy_is_byte_for_byte_the_source() {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut buffer = AlignedBuffer::new(BUFFER_SIZE);
        for size in [0, 100, DIRECT_ALIGN * 3, BUFFER_SIZE * 2 + 12345, BUFFER_SIZE] {
            let content: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
            let src = make_temp_file(dir.path(), &format!("src-{size}"), &content);
            let dst = dir.path().join(format!("dst-{size}"));

            copy_file_buffered(
                &src,
                &dst,
                buffer.as_mut_slice(),
                || false,
                |_| {},
                |_| {},
                WriteMode::Direct,
                Carry::Copy,
                &gfile::never(),
            )
            .unwrap();

            assert_eq!(std::fs::read(&dst).unwrap(), content, "size {size}");
        }
    }

    #[test]
    fn the_aligned_buffer_is_aligned() {
        let mut buffer = AlignedBuffer::new(BUFFER_SIZE);
        let slice = buffer.as_mut_slice();
        assert_eq!(slice.as_ptr() as usize % DIRECT_ALIGN, 0);
        assert_eq!(slice.len(), BUFFER_SIZE);
    }

    /// A reader that hands out at most 1000 bytes a call, as a network mount may.
    #[test]
    fn read_full_fills_the_buffer_from_short_reads() {
        struct Trickle(std::io::Cursor<Vec<u8>>);
        impl Read for Trickle {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(1000);
                self.0.read(&mut buf[..n])
            }
        }
        let mut reader = Trickle(std::io::Cursor::new(vec![1u8; 10_000]));
        let mut buffer = vec![0u8; 4096];

        assert_eq!(read_full(&mut reader, &mut buffer).unwrap(), 4096);
        assert_eq!(read_full(&mut reader, &mut buffer).unwrap(), 4096);
        assert_eq!(read_full(&mut reader, &mut buffer).unwrap(), 10_000 - 8192);
        assert_eq!(read_full(&mut reader, &mut buffer).unwrap(), 0);
    }

    #[test]
    fn copy_file_buffered_empty_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "empty.txt", b"");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        copy_file_buffered(
            &src,
            &dst,
            &mut buf,
            || false,
            |_| {},
            |_| {},
            WriteMode::Cached,
            Carry::Copy,
            &gfile::never(),
        )
        .unwrap();
        assert_eq!(std::fs::read(&dst).unwrap().len(), 0);
    }

    // === execute_copy_plan: the engine end to end, without GTK ===

    /// Builds a plan and carries it out, the way a real F5 does.
    fn copy_through_plan(
        sources: &[PathBuf],
        target_dir: &Path,
        mode: SymlinkMode,
    ) -> FmResult<()> {
        let plan = crate::copy_plan::build_copy_plan(sources, target_dir, mode, &gfile::never())?;
        over_everything(&plan, target_dir)
    }

    /// Carries out `plan`, a copy into `folder`, over whatever is there.
    fn over_everything(plan: &CopyPlan, folder: &Path) -> FmResult<()> {
        execute_copy_plan(
            plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Places::over_everything(plan, folder),
            &Cleanup::default(),
        )
    }

    /// What `sources` meet in `folder`, all of it answered `standing`: the answers as the
    /// questions would give them now.
    fn answered(
        sources: &[PathBuf],
        folder: &Path,
        standing: impl Fn(Info) -> Standing,
    ) -> HashMap<PathBuf, Standing> {
        let there =
            |source: &PathBuf| gfile::query(&at(folder, source), false, &gfile::never()).ok();
        sources
            .iter()
            .filter_map(|source| Some((source.clone(), standing(there(source)?))))
            .collect()
    }

    /// Where `source` goes in `folder`.
    fn at(folder: &Path, source: &Path) -> PathBuf {
        folder.join(source.file_name().unwrap())
    }

    /// A copy, or the copying a move does, with nothing left of the thread and the window
    /// round it.
    struct Ran {
        result: FmResult<()>,
        places: Places,
        left_aside: Vec<String>,
    }

    impl Ran {
        /// What was left out and why, by its path below `folder`.
        fn left(&self, folder: &Path) -> Vec<(String, Clash)> {
            let below = |target: &Path| target.strip_prefix(folder).unwrap().display().to_string();
            self.places.left.iter().map(|left| (below(&left.target), left.clash.clone())).collect()
        }
    }

    /// Carries out the copy of `sources` into `folder` by `answers`, as [`copy_async`] does.
    fn copy_by(sources: &[PathBuf], folder: &Path, answers: &Answers) -> Ran {
        copy_reported(sources, folder, answers, &MultiFileProgressReporter::detached(), || {})
    }

    /// [`copy_by`] with a `reporter` to stop it by, and `planned` run once the plan is made.
    fn copy_reported(
        sources: &[PathBuf],
        folder: &Path,
        answers: &Answers,
        reporter: &MultiFileProgressReporter,
        planned: impl FnOnce(),
    ) -> Ran {
        let plan = crate::copy_plan::build_copy_plan(
            sources,
            folder,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        let (settled, mut places) =
            Places::settle(plan, folder, &answers.places, &answers.files, &gfile::never()).unwrap();
        planned();
        let left_aside = Cleanup::default();
        let result =
            execute_copy_plan(&settled.plan, reporter, WriteMode::Cached, &mut places, &left_aside);
        places.left.splice(0..0, settled.mismatches);
        Ran { result, places, left_aside: left_aside.into_messages() }
    }

    /// The answers "Replace" about everything `sources` meet at the top of `folder`.
    fn replace(sources: &[PathBuf], folder: &Path) -> Answers {
        Answers { places: answered(sources, folder, Standing::Replace), ..Answers::default() }
    }

    /// Copies `sources` into `target_dir`, every one of them going into a place that was free
    /// when it was asked about: what is there turned up meanwhile.
    fn copy_into_free_places(sources: &[PathBuf], target_dir: &Path) -> Ran {
        copy_by(sources, target_dir, &Answers::default())
    }

    /// `src/tree` with files of two bytes, `closed.txt` of them one that nobody may read, and
    /// `dst` to copy into.
    fn tree_with_a_closed_file(tmp: &Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let tree = make_temp_dir(&make_temp_dir(tmp, "src"), "tree");
        for name in ["a.txt", "closed.txt", "z.txt"] {
            make_temp_file(&tree, name, b"12");
        }
        let closed = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(tree.join("closed.txt"), closed).unwrap();
        (tree, make_temp_dir(tmp, "dst"))
    }

    /// A pipe that has come to the place of a file since the plan was made is not waited for:
    /// nothing but its writer would have ended that, "Cancel" least of all. It cannot be read, as
    /// any other such file.
    #[test]
    fn a_pipe_in_the_place_of_a_file_is_not_waited_for() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(&make_temp_dir(tmp.path(), "src"), "tree");
        let file = make_temp_file(&tree, "a.txt", b"12");
        let dst = make_temp_dir(tmp.path(), "dst");

        let (sender, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let reporter = MultiFileProgressReporter::detached();
            let ran = copy_reported(&[tree], &dst, &Answers::default(), &reporter, || {
                std::fs::remove_file(&file).unwrap();
                let name = std::ffi::CString::new(file.as_os_str().as_bytes()).unwrap();
                // SAFETY: a path that ends in a zero, alive for the call.
                assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            });
            sender.send((ran.result.unwrap_err(), entries(&dst.join("tree")))).ok();
        });

        let waited = std::time::Duration::from_secs(5);
        let (error, there) = answer.recv_timeout(waited).expect("the pipe was waited for");
        assert!(error.is_unreadable(), "{error:?}");
        assert!(there.is_empty(), "{there:?}");
    }

    /// One file nobody may read stopped the copy, and everything after it was not copied. The
    /// bar goes by the others.
    #[test]
    fn a_copy_goes_on_without_a_file_that_cannot_be_read() {
        use crate::unreadable::{Answer, tests::answering};
        let tmp = tempfile::TempDir::new().unwrap();
        let (tree, dst) = tree_with_a_closed_file(tmp.path());
        let last = make_temp_file(tree.parent().unwrap(), "zz.txt", b"12");
        let reporter = MultiFileProgressReporter::new();
        let sources = [tree.clone(), last];

        let (asked, ran) = answering(
            &reporter,
            |_| Some(Answer::Skip),
            || copy_reported(&sources, &dst, &Answers::default(), &reporter, || {}),
        );

        ran.result.unwrap();
        assert_eq!(entries(&dst.join("tree")), ["a.txt", "z.txt"]);
        assert!(dst.join("zz.txt").exists());
        assert_eq!(asked.len(), 1);
        let unread = &asked[0].what;
        assert_eq!((unread.name.as_str(), unread.folder), ("tree/closed.txt", false));
        assert_eq!(unread.source, tree.join("closed.txt"));
        assert_eq!(ran.places.unread, std::slice::from_ref(unread));
        assert!(ran.places.left.is_empty() && ran.places.not_replaced.is_empty());
        assert_eq!(ran.places.done, [dst.join("tree"), dst.join("zz.txt")]);
        use std::sync::atomic::Ordering::Relaxed;
        assert_eq!((reporter.total_bytes.load(Relaxed), reporter.get_copied()), (6, 6));
        assert_eq!(reporter.files_done.load(Relaxed), reporter.file_count.load(Relaxed));
        // What was skipped is taken out of the plan: a move deletes the sources of the rest.
        let mut plan = crate::copy_plan::build_copy_plan(
            &sources,
            &dst,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        ran.places.drop_left_out(&mut plan);
        assert_eq!(plan.file_display_names(), ["tree/a.txt", "tree/z.txt", "zz.txt"]);
    }

    /// A read that fails in the middle — here at the first block — leaves no piece of the file.
    #[test]
    fn what_was_written_of_a_file_that_could_not_be_read_is_taken_away() {
        use crate::unreadable::{Answer, tests::answering};
        let tmp = tempfile::TempDir::new().unwrap();
        let reporter = MultiFileProgressReporter::new();
        let (asked, ran) = answering(
            &reporter,
            |_| Some(Answer::SkipAll),
            || {
                copy_reported(
                    &["/proc/self/mem".into()],
                    tmp.path(),
                    &Answers::default(),
                    &reporter,
                    || {},
                )
            },
        );
        ran.result.unwrap();
        assert_eq!((asked.len(), ran.places.unread.len()), (1, 1));
        assert!(entries(tmp.path()).is_empty());
        assert!(ran.places.done.is_empty());
    }

    /// "Stop", and a copy with nobody to ask, which fails as it always did.
    #[test]
    fn a_copy_stops_at_what_cannot_be_read_when_told_to() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (tree, dst) = tree_with_a_closed_file(tmp.path());
        let reporter = MultiFileProgressReporter::new();
        let sources = [tree];
        let (asked, ran) = crate::unreadable::tests::answering(
            &reporter,
            |_| None,
            || copy_reported(&sources, &dst, &Answers::default(), &reporter, || {}),
        );
        assert!(ran.result.unwrap_err().is_cancelled());
        assert_eq!(asked.len(), 1);
        assert_eq!(entries(&dst.join("tree")), ["a.txt"]);

        let dst = make_temp_dir(tmp.path(), "another");
        let error = copy_into_free_places(&sources, &dst).result.unwrap_err();
        assert!(error.is_unreadable() && error.to_string().contains("closed.txt"), "{error}");
    }

    /// With the new folder in part and the old one deleted, what was only in the skipped file
    /// would be nowhere. The items after it are copied.
    #[test]
    fn a_folder_with_something_skipped_replaces_nothing() {
        use crate::unreadable::{Answer, tests::answering};
        let tmp = tempfile::TempDir::new().unwrap();
        let (tree, dst) = tree_with_a_closed_file(tmp.path());
        let last = make_temp_file(tree.parent().unwrap(), "zz.txt", b"12");
        make_temp_file(&make_temp_dir(&dst, "tree"), "old.txt", b"old");
        let sources = [tree, last];
        let answers = replace(&sources, &dst);
        let reporter = MultiFileProgressReporter::new();

        let (asked, ran) = answering(
            &reporter,
            |_| Some(Answer::Skip),
            || copy_reported(&sources, &dst, &answers, &reporter, || {}),
        );

        ran.result.unwrap();
        assert_eq!(entries(&dst), ["tree", "zz.txt"]);
        assert_eq!(entries(&dst.join("tree")), ["old.txt"]);
        assert_eq!(asked[0].replacing.as_deref(), Some("tree"));
        // Nor is the rest of it copied for nothing: "a.txt", and what came after the folder.
        assert_eq!(reporter.get_copied(), 4);
        assert_eq!(ran.places.not_replaced, [dst.join("tree")]);
        assert_eq!(ran.places.done, [dst.join("zz.txt")]);
        assert_eq!(ran.places.made, [dst.join("zz.txt")]);
        let mut plan = crate::copy_plan::build_copy_plan(
            &sources,
            &dst,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        ran.places.drop_left_out(&mut plan);
        assert_eq!(plan.file_display_names(), ["zz.txt"]);
        assert!(ran.left_aside.is_empty(), "{:?}", ran.left_aside);
    }

    /// A copy waiting for its disk behind another one wrote over what that one had put in
    /// the place that was free at the question. Now what turned up is left as it is, and
    /// the rest of the copy goes on.
    #[test]
    fn a_file_that_turned_up_in_a_free_place_is_left_as_it_is() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "src");
        let a = make_temp_file(&src, "a.jpg", b"second card");
        let b = make_temp_file(&src, "b.jpg", b"b");
        let dst = make_temp_dir(tmp.path(), "dst");
        make_temp_file(&dst, "a.jpg", b"first card");

        let ran = copy_into_free_places(&[a, b], &dst);

        assert_eq!(ran.left(&dst), [("a.jpg".into(), Clash::Arrived)]);
        ran.result.unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("a.jpg")).unwrap(), "first card");
        assert_eq!(std::fs::read_to_string(dst.join("b.jpg")).unwrap(), "b");
    }

    /// A folder that turned up is no folder anyone agreed to merge into: nothing goes into
    /// it, and nothing in it is touched.
    #[test]
    fn a_folder_that_turned_up_in_a_free_place_is_not_poured_into() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "photos");
        make_temp_file(&src, "a.jpg", b"second card");
        make_temp_file(&make_temp_dir(&src, "sub"), "b.jpg", b"b");
        let dst = make_temp_dir(tmp.path(), "dst");
        let there = make_temp_dir(&dst, "photos");
        make_temp_file(&there, "a.jpg", b"first card");

        let ran = copy_into_free_places(std::slice::from_ref(&src), &dst);

        assert_eq!(ran.left(&dst), [("photos".into(), Clash::Arrived)]);
        ran.result.unwrap();
        assert_eq!(std::fs::read_to_string(there.join("a.jpg")).unwrap(), "first card");
        assert_eq!(entries(&there), vec!["a.jpg"]);
    }

    /// A link is made only where nothing is, as a file is: not swapped in over what is there.
    #[test]
    fn a_link_into_a_free_place_does_not_replace_what_turned_up() {
        let tmp = tempfile::TempDir::new().unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink("/nowhere", &link).unwrap();
        let dst = make_temp_dir(tmp.path(), "dst");
        make_temp_file(&dst, "link", b"a file of that name");

        let ran = copy_into_free_places(std::slice::from_ref(&link), &dst);

        assert_eq!(ran.left(&dst), [("link".into(), Clash::Arrived)]);
        ran.result.unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("link")).unwrap(), "a file of that name");
    }

    /// What a copy did at the top is what the journal keeps of it: all of it when it went
    /// through, what turned up in a free place left out of it.
    #[test]
    fn what_was_done_at_the_top_is_noted_in_order() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "src");
        let folder = make_temp_dir(&src, "folder");
        make_temp_file(&folder, "inside.txt", b"inside");
        let a = make_temp_file(&src, "a.txt", b"a");
        let b = make_temp_file(&src, "b.txt", b"b");
        let dst = make_temp_dir(tmp.path(), "dst");
        make_temp_file(&dst, "b.txt", b"turned up");

        let ran = copy_into_free_places(&[folder, a, b], &dst);

        assert_eq!(ran.left(&dst), [("b.txt".into(), Clash::Arrived)]);
        ran.result.unwrap();
        assert_eq!(ran.places.done, [dst.join("folder"), dst.join("a.txt")]);
        assert_eq!(ran.places.made, ran.places.done);
    }

    /// Merged into a folder that has every file already, each kept by the answer, a copy did
    /// nothing, and nothing is noted: Ctrl+Z after it said that it could not be undone, and
    /// came no further. With one file written there, it did.
    #[test]
    fn a_folder_poured_into_is_done_once_something_is_written_there() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(tmp.path(), "tree");
        let sub = make_temp_dir(&tree, "sub");
        make_temp_file(&sub, "there.txt", b"mine");
        let last = make_temp_file(tmp.path(), "z.txt", b"after it");
        let dst = make_temp_dir(tmp.path(), "dst");
        let theirs = make_temp_dir(&make_temp_dir(&dst, "tree"), "sub");
        make_temp_file(&theirs, "there.txt", b"theirs");
        let answers = |sources: &[PathBuf]| Answers {
            places: answered(sources, &dst, |_| Standing::Merge),
            files: merge::Answer::default(),
        };

        // Another item written after it does not count for the folder.
        let sources = [tree.clone(), last];
        let ran = copy_by(&sources, &dst, &answers(&sources[..1]));
        ran.result.unwrap();
        assert_eq!(ran.places.done, [dst.join("z.txt")]);
        assert_eq!(std::fs::read(theirs.join("there.txt")).unwrap(), b"theirs");

        make_temp_file(&sub, "new.txt", b"new");
        let ran = copy_by(&sources[..1], &dst, &answers(&sources[..1]));
        ran.result.unwrap();
        assert_eq!(ran.places.done, [dst.join("tree")]);
        assert!(ran.places.made.is_empty());
    }

    /// A copy that failed halfway did only what came before: what it did not come to is
    /// not noted done.
    #[test]
    fn a_copy_that_failed_halfway_did_only_what_came_before() {
        let tmp = tempfile::TempDir::new().unwrap();
        let a = make_temp_file(tmp.path(), "a.txt", b"a");
        let b = make_temp_file(tmp.path(), "b.txt", b"b");
        let c = make_temp_file(tmp.path(), "c.txt", b"c");
        let dst = make_temp_dir(tmp.path(), "dst");
        let sources = [a, b.clone(), c];
        let plan = crate::copy_plan::build_copy_plan(
            &sources,
            &dst,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        // Gone between the plan and the copy: the copy fails on it.
        std::fs::remove_file(&b).unwrap();

        let mut places = Places::over_everything(&plan, &dst);
        let result = execute_copy_plan(
            &plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut places,
            &Cleanup::default(),
        );

        assert!(result.is_err());
        assert_eq!(places.done, [dst.join("a.txt")]);
        // What the copy made and is there is noted with what it is like; what it did not
        // make, or made and took away again, is not.
        let made = made_by(
            places.made.into_iter().chain([dst.join("b.txt")]).collect(),
            &places.traces,
            &MultiFileProgressReporter::detached(),
        );
        let print = crate::fingerprint::of(&dst.join("a.txt"), &gfile::never()).unwrap();
        assert_eq!(made, vec![(dst.join("a.txt"), Some(print.value))]);
        assert!(!dst.join("b.txt").exists());
    }

    /// What was answered "Replace" — no free place — is written over as before.
    #[test]
    fn a_place_that_was_answered_about_is_written_over() {
        let tmp = tempfile::TempDir::new().unwrap();
        let a = make_temp_file(tmp.path(), "a.txt", b"new");
        let dst = make_temp_dir(tmp.path(), "dst");
        make_temp_file(&dst, "a.txt", b"old");

        copy_through_plan(&[a], &dst, SymlinkMode::Preserve).unwrap();

        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "new");
    }

    /// Copying an empty folder used to report success and create nothing at all: the
    /// list that drove the copy held files only.
    #[test]
    fn plan_execution_creates_an_empty_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "empty");
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_through_plan(&[src], &dst, SymlinkMode::Preserve).unwrap();

        assert!(dst.join("empty").is_dir());
    }

    #[test]
    fn plan_execution_keeps_empty_subdirectories_of_a_tree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&src, "a.txt", b"aaa");
        make_temp_dir(&src, "hollow");
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_through_plan(&[src], &dst, SymlinkMode::Preserve).unwrap();

        assert_eq!(std::fs::read_to_string(dst.join("tree/a.txt")).unwrap(), "aaa");
        assert!(dst.join("tree/hollow").is_dir(), "the empty subdirectory was lost");
    }

    #[test]
    fn plan_execution_copies_a_nested_tree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "src");
        make_temp_file(&src, "a.txt", b"aaa");
        let sub = make_temp_dir(&src, "sub");
        make_temp_file(&sub, "b.txt", b"bbb");
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_through_plan(&[src], &dst, SymlinkMode::Preserve).unwrap();

        assert_eq!(std::fs::read_to_string(dst.join("src/a.txt")).unwrap(), "aaa");
        assert_eq!(std::fs::read_to_string(dst.join("src/sub/b.txt")).unwrap(), "bbb");
    }

    #[cfg(unix)]
    #[test]
    fn plan_execution_recreates_a_nested_symlink() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "tree");
        let outside = make_temp_file(tmp.path(), "outside.txt", b"content");
        make_symlink(&outside, &src.join("link.txt"));
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_through_plan(&[src], &dst, SymlinkMode::Preserve).unwrap();

        let copied = dst.join("tree/link.txt");
        assert!(copied.is_symlink(), "the nested link was lost");
        assert_eq!(std::fs::read_link(&copied).unwrap(), outside);
    }

    #[cfg(unix)]
    #[test]
    fn plan_execution_recreates_a_directly_selected_symlink() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outside = make_temp_file(tmp.path(), "outside.txt", b"content");
        let link = tmp.path().join("link.txt");
        make_symlink(&outside, &link);
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_through_plan(&[link], &dst, SymlinkMode::Preserve).unwrap();

        let copied = dst.join("link.txt");
        assert!(copied.is_symlink(), "Preserve copied the target's content instead");
        assert_eq!(std::fs::read_link(&copied).unwrap(), outside);
    }

    #[cfg(unix)]
    #[test]
    fn plan_execution_skips_a_directly_selected_symlink_in_skip_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outside = make_temp_file(tmp.path(), "outside.txt", b"content");
        let link = tmp.path().join("link.txt");
        make_symlink(&outside, &link);
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_through_plan(&[link], &dst, SymlinkMode::Skip).unwrap();

        assert!(dst.join("link.txt").symlink_metadata().is_err());
    }

    /// A link to a directory must be skipped even in Follow mode: that is what keeps a
    /// link loop from sending the copy round for ever.
    #[cfg(unix)]
    #[test]
    fn plan_execution_does_not_hang_on_a_link_loop() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&src, "a.txt", b"aaa");
        make_symlink(&src, &src.join("loop"));
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_through_plan(&[src], &dst, SymlinkMode::FollowFiles).unwrap();

        assert_eq!(std::fs::read_to_string(dst.join("tree/a.txt")).unwrap(), "aaa");
        assert!(dst.join("tree/loop").symlink_metadata().is_err());
    }

    /// A link already occupying the destination name must be replaced, not written
    /// through: `symlink()` refuses an existing name, so this used to be an error.
    #[cfg(unix)]
    #[test]
    fn plan_execution_replaces_an_existing_link_at_the_destination() {
        let tmp = tempfile::TempDir::new().unwrap();
        let old_target = make_temp_file(tmp.path(), "old.txt", b"old");
        let new_target = make_temp_file(tmp.path(), "new.txt", b"new");
        let link = tmp.path().join("link.txt");
        make_symlink(&new_target, &link);
        let dst = make_temp_dir(tmp.path(), "dst");
        make_symlink(&old_target, &dst.join("link.txt"));

        copy_through_plan(&[link], &dst, SymlinkMode::Preserve).unwrap();

        assert_eq!(std::fs::read_link(dst.join("link.txt")).unwrap(), new_target);
        assert_eq!(std::fs::read_to_string(&old_target).unwrap(), "old");
    }

    #[cfg(unix)]
    #[test]
    fn plan_execution_carries_directory_modes_over() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&src, "a.txt", b"aaa");
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o700)).unwrap();
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_through_plan(&[src], &dst, SymlinkMode::Preserve).unwrap();

        let mode = std::fs::metadata(dst.join("tree")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    /// A read-only directory must still receive its contents: its mode is applied only
    /// after everything inside it has been written.
    #[cfg(unix)]
    #[test]
    fn plan_execution_fills_a_read_only_directory_before_locking_it() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&src, "a.txt", b"aaa");
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o555)).unwrap();
        let dst = make_temp_dir(tmp.path(), "dst");

        let result = copy_through_plan(std::slice::from_ref(&src), &dst, SymlinkMode::Preserve);

        let copied = dst.join("tree");
        // Reopen both directories before asserting, so a failure still leaves a
        // removable temporary directory behind.
        let mode = std::fs::metadata(&copied).map(|m| m.permissions().mode() & 0o777);
        std::fs::set_permissions(&copied, std::fs::Permissions::from_mode(0o755)).ok();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).ok();

        result.unwrap();
        assert_eq!(mode.unwrap(), 0o555);
        assert_eq!(std::fs::read_to_string(copied.join("a.txt")).unwrap(), "aaa");
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[cfg(unix)]
    fn set_mode_of(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A tree with a sticky folder, a set-user-id program and a file anyone may write to.
    #[cfg(unix)]
    fn special_tree(parent: &Path) -> PathBuf {
        let tree = make_temp_dir(parent, "tree");
        set_mode_of(&make_temp_file(&tree, "run", b"#!/bin/sh\n"), 0o4755);
        set_mode_of(&make_temp_file(&tree, "open", b"anyone's"), 0o666);
        set_mode_of(&tree, 0o1777);
        tree
    }

    /// A copy is given what `cp` gives one: no set-user-id, set-group-id or sticky — a
    /// program of the user's copied into an administrator's place ran as root — and the
    /// umask taken off.
    #[cfg(unix)]
    #[test]
    fn a_copy_takes_neither_the_special_bits_nor_what_the_umask_keeps_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = special_tree(tmp.path());
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_through_plan(&[tree], &dst, SymlinkMode::Preserve).unwrap();

        let umask = crate::modes::umask();
        assert_eq!(mode_of(&dst.join("tree")), 0o777 & !umask);
        assert_eq!(mode_of(&dst.join("tree/run")), 0o755 & !umask);
        assert_eq!(mode_of(&dst.join("tree/open")), 0o666 & !umask);
    }

    /// A move that copies keeps the permissions as `mv` keeps them — the special bits too,
    /// the copy being its owner's, as the source is.
    #[cfg(unix)]
    #[test]
    fn a_move_that_copies_keeps_the_permissions_as_they_were() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = special_tree(tmp.path());
        let dst = make_temp_dir(tmp.path(), "dst");
        let plan = crate::copy_plan::build_copy_plan(
            &[tree],
            &dst,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();

        execute_copy_part(
            &plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Places::over_everything(&plan, &dst),
            &Cleanup::default(),
        )
        .unwrap();

        assert_eq!(mode_of(&dst.join("tree")), 0o1777);
        assert_eq!(mode_of(&dst.join("tree/run")), 0o4755);
        assert_eq!(mode_of(&dst.join("tree/open")), 0o666);
    }

    /// `days` after the epoch, and a part of a second.
    fn on_day(days: u64) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::new(days * 86_400, 123_456_789)
    }

    /// Dates a file or a folder; a folder after what is in it.
    fn set_date(path: &Path, date: std::time::SystemTime) {
        std::fs::File::open(path).unwrap().set_modified(date).unwrap();
    }

    /// The date of what is at `path` itself, a link's its own.
    fn date_of(path: &Path) -> std::time::SystemTime {
        std::fs::symlink_metadata(path).unwrap().modified().unwrap()
    }

    /// Carries out the plan of `sources` into `target_dir` as F5 does, or as the part of an
    /// F6 that copies, where whatever is there may be written over.
    fn copy_or_move(sources: &[PathBuf], target_dir: &Path, carry: Carry) -> (CopyPlan, Places) {
        let plan = crate::copy_plan::build_copy_plan(
            sources,
            target_dir,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        let reporter = MultiFileProgressReporter::detached();
        let mut places = Places::over_everything(&plan, target_dir);
        let execute = match carry {
            Carry::Copy => execute_copy_plan,
            Carry::Move => execute_copy_part,
        };
        execute(&plan, &reporter, WriteMode::Cached, &mut places, &Cleanup::default()).unwrap();
        (plan, places)
    }

    /// A copy lost where a download had come from, and a move to another disk took a file away
    /// from whom it was shared with by its list. A file closed to writing is given them all the
    /// same, and a folder.
    #[test]
    fn a_copy_keeps_the_attributes_of_its_source_and_a_move_its_lists() {
        use crate::attributes::tests::{a_list, give, of};
        for carry in [Carry::Copy, Carry::Move] {
            let tmp = tempfile::TempDir::new().unwrap();
            let tree = make_temp_dir(tmp.path(), "tree");
            let file = make_temp_file(&tree, "a.txt", b"aaa");
            let given = [&file, &tree].map(|path| {
                give(path, c"user.origin", b"there")
                    .and_then(|()| give(path, c"system.posix_acl_access", &a_list()))
            });
            if given.iter().any(Result::is_err) {
                return;
            }
            // The list lets nobody into the folder, its owner included.
            set_mode_of(&tree, 0o770);
            set_mode_of(&file, 0o440);
            let dst = make_temp_dir(tmp.path(), "dst");
            let list = of(&file, c"system.posix_acl_access");

            copy_or_move(std::slice::from_ref(&tree), &dst, carry);

            for path in [dst.join("tree"), dst.join("tree/a.txt")] {
                assert_eq!(of(&path, c"user.origin").unwrap(), b"there", "{carry:?}");
            }
            let copied = of(&dst.join("tree/a.txt"), c"system.posix_acl_access");
            assert_eq!(copied, list.filter(|_| carry == Carry::Move), "{carry:?}");
            let folders = of(&dst.join("tree"), c"system.posix_acl_access");
            assert_eq!(folders.is_some(), carry == Carry::Move, "{carry:?}");
        }
    }

    /// Everything copied was dated today, and a move to another disk lost the dates for good.
    /// The file a link points at keeps its own: GIO, asked to date the link, dates that file.
    #[test]
    fn a_copy_keeps_the_dates_of_its_source() {
        for carry in [Carry::Copy, Carry::Move] {
            let tmp = tempfile::TempDir::new().unwrap();
            let outsider = make_temp_file(tmp.path(), "outsider", b"not in the tree");
            set_date(&outsider, on_day(1_000));
            let tree = make_temp_dir(tmp.path(), "tree");
            let sub = make_temp_dir(&tree, "sub");
            let file = make_temp_file(&sub, "a.txt", b"aaa");
            make_symlink(&outsider, &tree.join("link"));
            let on = on_day(2_000).duration_since(std::time::UNIX_EPOCH).unwrap();
            let on = gfile::Modified { seconds: on.as_secs(), nanos: on.subsec_nanos() };
            gfile::set_link_modified(&tree.join("link"), on, &gfile::never()).unwrap();
            set_date(&file, on_day(3_000));
            set_mode_of(&file, 0o444);
            set_date(&sub, on_day(4_000));
            set_mode_of(&sub, 0o555);
            set_date(&tree, on_day(5_000));
            let dst = make_temp_dir(tmp.path(), "dst");

            copy_or_move(std::slice::from_ref(&tree), &dst, carry);

            let copy = dst.join("tree");
            let dates = ["link", "sub/a.txt", "sub", ""].map(|name| date_of(&copy.join(name)));
            // Open again before asserting, for the temporary folder to be removable.
            for sub in [&sub, &copy.join("sub")] {
                set_mode_of(sub, 0o755);
            }
            assert_eq!(dates, [2_000, 3_000, 4_000, 5_000].map(on_day), "{carry:?}");
            assert_eq!(date_of(&outsider), on_day(1_000), "{carry:?}: the link was followed");
        }
    }

    /// A folder poured into is not the source's: what went into it changed it now.
    #[test]
    fn a_folder_merged_into_does_not_take_the_date_of_the_source() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&tree, "a.txt", b"merged in");
        set_date(&tree, on_day(1_000));
        let dst = make_temp_dir(tmp.path(), "dst");
        make_temp_dir(&dst, "tree");
        let before = std::time::SystemTime::now() - std::time::Duration::from_secs(60);

        copy_or_move(&[tree], &dst, Carry::Copy);

        assert!(date_of(&dst.join("tree")) > before);
    }

    /// The start of 1970 is no date but the want of one, and today's is no worse.
    #[test]
    fn a_date_a_place_does_not_know_is_not_carried() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = make_temp_file(tmp.path(), "a.txt", b"aaa");
        set_date(&file, std::time::UNIX_EPOCH);
        let dst = make_temp_dir(tmp.path(), "dst");

        copy_or_move(&[file], &dst, Carry::Copy);

        assert!(date_of(&dst.join("a.txt")) > on_day(1_000));
    }

    /// A project a week old is copied to a stick, worked on yesterday, and the stick merged
    /// back with "Replace older": the copy, dated the day it was made, was the newer one, and
    /// yesterday's work was replaced with the contents of a week ago.
    #[test]
    fn an_old_copy_merged_back_does_not_replace_later_work() {
        let tmp = tempfile::TempDir::new().unwrap();
        let day = std::time::Duration::from_secs(86_400);
        let now = std::time::SystemTime::now();
        let project = make_temp_dir(&make_temp_dir(tmp.path(), "home"), "project");
        let file = make_temp_file(&project, "a.txt", b"a week ago");
        set_date(&file, now - 7 * day);
        let stick = make_temp_dir(tmp.path(), "stick");
        copy_or_move(std::slice::from_ref(&project), &stick, Carry::Copy);
        std::fs::write(&file, "yesterday").unwrap();
        set_date(&file, now - day);

        let back = crate::copy_plan::build_copy_plan(
            &[stick.join("project")],
            project.parent().unwrap(),
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        let folder = project.parent().unwrap();
        let answers = HashMap::from([(stick.join("project"), Standing::Merge)]);
        let findings = merge::look(&back, std::slice::from_ref(&project), &gfile::never()).unwrap();
        let files = merge::Answer {
            policy: merge::ExistingFiles::ReplaceOlder,
            about: findings.meetings.into_iter().map(|met| (met.target, met.there)).collect(),
        };
        let (settled, mut places) =
            Places::settle(back, folder, &answers, &files, &gfile::never()).unwrap();
        execute_copy_plan(
            &settled.plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut places,
            &Cleanup::default(),
        )
        .unwrap();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "yesterday");
        assert_eq!(settled.kept, [file]);
    }

    /// A move over a file leaves the copy's date for later: see [`Places::undated`]. A copy has
    /// no source to delete, and a file made where nothing was cannot be its own source.
    #[test]
    fn a_move_over_a_file_leaves_its_date_until_the_source_is_looked_at() {
        for (carry, waits) in [(Carry::Copy, false), (Carry::Move, true)] {
            let tmp = tempfile::TempDir::new().unwrap();
            let over = make_temp_file(tmp.path(), "over.txt", b"new");
            let fresh = make_temp_file(tmp.path(), "fresh.txt", b"new");
            for file in [&over, &fresh] {
                set_date(file, on_day(1_000));
            }
            let dst = make_temp_dir(tmp.path(), "dst");
            make_temp_file(&dst, "over.txt", b"old");

            let (_, places) = copy_or_move(&[over, fresh], &dst, carry);

            assert_eq!(places.undated.contains(&dst.join("over.txt")), waits, "{carry:?}");
            assert_eq!(date_of(&dst.join("over.txt")) == on_day(1_000), !waits, "{carry:?}");
            assert_eq!(date_of(&dst.join("fresh.txt")), on_day(1_000), "{carry:?}");
        }
    }

    /// A folder merged into keeps its own permissions, a copy's as a move's: it used to take
    /// the source folder's, and a private folder merged with an open one was opened to all.
    #[cfg(unix)]
    #[test]
    fn a_folder_merged_into_keeps_its_own_permissions() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&tree, "a.txt", b"merged in");
        set_mode_of(&make_temp_dir(&tree, "new"), 0o750);
        set_mode_of(&tree, 0o755);
        let dst = make_temp_dir(tmp.path(), "dst");
        let private = make_temp_dir(&dst, "tree");
        set_mode_of(&private, 0o700);

        copy_through_plan(std::slice::from_ref(&tree), &dst, SymlinkMode::Preserve).unwrap();
        assert_eq!(mode_of(&private), 0o700, "merged by a copy");
        assert!(private.join("a.txt").is_file());

        let plan = crate::copy_plan::build_copy_plan(
            &[tree],
            &dst,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        std::fs::remove_dir(private.join("new")).unwrap();
        execute_copy_part(
            &plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Places::over_everything(&plan, &dst),
            &Cleanup::default(),
        )
        .unwrap();
        assert_eq!(mode_of(&private), 0o700, "merged by a move");
        assert_eq!(
            mode_of(&private.join("new")),
            0o750,
            "what the move made is given the source's"
        );
    }

    /// A folder made inside a set-group-id folder keeps the bit the kernel gave it: in a
    /// folder a group shares, it is what makes what is made in there later the group's. A
    /// `chmod` to the source's permissions took it away.
    #[cfg(unix)]
    #[test]
    fn a_folder_made_in_a_shared_folder_keeps_its_set_group_id() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(tmp.path(), "tree");
        set_mode_of(&make_temp_dir(&tree, "inner"), 0o755);
        set_mode_of(&tree, 0o750);
        let shared = make_temp_dir(tmp.path(), "shared");
        set_mode_of(&shared, 0o2775);

        copy_through_plan(&[tree], &shared, SymlinkMode::Preserve).unwrap();

        let umask = crate::modes::umask();
        assert_eq!(mode_of(&shared.join("tree")), 0o2000 | (0o750 & !umask));
        assert_eq!(mode_of(&shared.join("tree/inner")), 0o2000 | (0o755 & !umask));
    }

    // === Displaced: replacing a folder without a window of loss ===

    #[test]
    fn displaced_directory_is_gone_while_the_copy_runs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"old");

        let left_aside = Cleanup::default();
        let displaced = Displaced::take(&victim, &left_aside).unwrap().unwrap();
        assert!(!victim.exists(), "the old folder is still in the way");

        displaced.commit();
        assert!(!victim.exists());
        assert!(entries(tmp.path()).is_empty());
        assert_eq!(left_aside.len(), 0, "{left_aside:?}");
    }

    /// A folder to replace that has gone since it was asked about is nothing to take
    /// aside — and no reason to stop.
    #[test]
    fn a_folder_gone_since_the_question_is_nothing_to_take_aside() {
        let tmp = tempfile::TempDir::new().unwrap();
        let left_aside = Cleanup::default();
        let taken = Displaced::take(&tmp.path().join("gone"), &left_aside).unwrap();
        assert!(taken.is_none());
        drop(taken);
        assert!(entries(tmp.path()).is_empty());
        assert_eq!(left_aside.len(), 0, "{left_aside:?}");
    }

    /// The whole point of moving it aside rather than deleting it: a copy that fails or
    /// is cancelled must leave the user's folder exactly as it was.
    #[test]
    fn displaced_directory_comes_back_when_the_copy_does_not_succeed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        let left_aside = Cleanup::default();
        {
            let _displaced = Displaced::take(&victim, &left_aside).unwrap().unwrap();
            // Dropped without commit — as on an early return.
        }

        assert_eq!(std::fs::read_to_string(victim.join("old.txt")).unwrap(), "precious");
        assert_eq!(left_aside.len(), 0, "{left_aside:?}");
    }

    /// A half-written replacement is in the way when the old folder is restored; it is
    /// incomplete by definition and must not survive.
    #[test]
    fn restoring_clears_whatever_the_failed_copy_left() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        let left_aside = Cleanup::default();
        let displaced = Displaced::take(&victim, &left_aside).unwrap().unwrap();
        // The interrupted copy got as far as creating the directory and one file.
        std::fs::create_dir_all(&victim).unwrap();
        let half = victim.join("half.txt");
        std::fs::write(&half, b"incomplete").unwrap();
        displaced.put_back(&[&victim, &half], &Traces::of_all_at(&victim));

        assert_eq!(std::fs::read_to_string(victim.join("old.txt")).unwrap(), "precious");
        assert!(!victim.join("half.txt").exists(), "the half-written copy survived");
        // Moved out of the way before the old folder came back, then deleted: nothing of it
        // is left under a name of ours.
        assert_eq!(entries(tmp.path()), vec!["victim"]);
        assert_eq!(left_aside.len(), 0, "{left_aside:?}");
    }

    /// A folder that cannot be put back after a failure is said, with the name it is
    /// beside its place under: it used to go to the log alone.
    #[test]
    fn a_folder_that_cannot_be_put_back_is_said_with_where_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let parent = make_temp_dir(tmp.path(), "parent");
        let victim = make_temp_dir(&parent, "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        let left_aside = Cleanup::default();
        let displaced = Displaced::take(&victim, &left_aside).unwrap().unwrap();
        // The interrupted copy made the folder again; then the folder above it stopped
        // taking changes.
        std::fs::create_dir(&victim).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        displaced.put_back(&[&victim], &Traces::of_all_at(&victim));
        // Write access back before the assertions, so the temporary folder can go.
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();

        let aside = entries(&parent)
            .into_iter()
            .find(|name| name.starts_with(".grustyfm-tmp-"))
            .expect("the old folder is gone");
        assert_eq!(
            std::fs::read_to_string(parent.join(&aside).join("old.txt")).unwrap(),
            "precious"
        );
        assert_eq!(left_aside.len(), 1, "{left_aside:?}");
        let said = left_aside.into_messages();
        assert!(said[0].contains(&aside), "{}", said[0]);
    }

    /// With another disk mounted in it a folder is not replaced: it would be deleted in the end,
    /// and what is on the disk with it.
    #[test]
    fn a_folder_with_a_disk_inside_is_not_moved_aside() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        let disk = make_temp_dir(&victim, "disk");
        make_temp_file(&disk, "kept.txt", b"x");
        let _disk = crate::mounts::pretended::disks_at(&[&disk]);

        let cleanup = Cleanup::default();
        let error = Displaced::take(&victim, &cleanup).err().unwrap().to_string();
        assert!(error.contains("disk"), "{error}");
        assert_eq!((entries(tmp.path()), cleanup.len()), (vec!["victim".to_owned()], 0));

        assert!(within::delete_tree(&victim, &gfile::never(), || ()).is_err());
        assert!(disk.join("kept.txt").exists());
    }

    /// An old folder that cannot be deleted once the copy is done stays beside the new one,
    /// and is said.
    #[test]
    fn an_old_folder_that_cannot_be_deleted_is_said_with_where_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        let locked = make_temp_dir(&victim, "locked");
        make_temp_file(&locked, "x.txt", b"x");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();

        let left_aside = Cleanup::default();
        Displaced::take(&victim, &left_aside).unwrap().unwrap().commit();

        let aside = entries(tmp.path()).into_iter().find(|name| name.starts_with(".grustyfm-tmp-"));
        // Write access back before the assertions, so the temporary folder can go.
        let locked = aside.as_ref().map_or(locked, |aside| tmp.path().join(aside).join("locked"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let aside = aside.expect("the old folder was deleted after all");
        assert_eq!(left_aside.len(), 1, "{left_aside:?}");
        let said = left_aside.into_messages();
        assert!(said[0].contains(&aside), "{}", said[0]);
    }

    /// A rename that reports a failure after it has happened — every rename in an
    /// administrator's place did — must not leave the folder hidden under its aside name.
    #[test]
    fn a_folder_moved_aside_by_a_rename_that_said_it_failed_is_put_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        let left_aside = Cleanup::default();
        let result = Displaced::take_with(&victim, true, &left_aside, |target, aside| {
            std::fs::rename(target, aside)?;
            Err(std::io::Error::other("the renamed file has no local path"))
        });

        assert!(result.is_err());
        drop(result);
        assert_eq!(std::fs::read_to_string(victim.join("old.txt")).unwrap(), "precious");
        let names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["victim"], "the folder stayed hidden beside itself");
    }

    /// ...while one that failed with the folder still in its place leaves it there,
    /// whatever turned up under the aside name.
    #[test]
    fn a_rename_that_failed_with_the_folder_still_in_place_touches_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        let left_aside = Cleanup::default();
        let result = Displaced::take_with(&victim, true, &left_aside, |_, aside| {
            std::fs::create_dir(aside)?;
            Err(std::io::Error::other("refused halfway"))
        });

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(victim.join("old.txt")).unwrap(), "precious");
    }

    #[test]
    fn plan_execution_stops_on_cancellation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&src, "a.txt", b"aaa");
        let dst = make_temp_dir(tmp.path(), "dst");

        let plan =
            crate::copy_plan::build_copy_plan(&[src], &dst, SymlinkMode::Preserve, &gfile::never())
                .unwrap();
        let err = execute_copy_plan(
            &plan,
            &MultiFileProgressReporter::detached_cancelled(),
            WriteMode::Cached,
            &mut Places::over_everything(&plan, &dst),
            &Cleanup::default(),
        )
        .unwrap_err();

        assert!(err.is_cancelled());
    }

    // === Nothing goes over what nobody answered about ===

    /// Dates a file and gives it back: what a question shows of it.
    fn dated(path: PathBuf, days: u64) -> PathBuf {
        set_date(&path, on_day(days));
        path
    }

    /// "Replace" was answered about one file, and whatever stood there when the copy's turn
    /// came was replaced: of two cards copied one after the other, the first one's photo under
    /// the second one's. Files, links and folders alike, each seen by its date, its size or
    /// where it points.
    #[test]
    fn what_changed_after_the_question_is_not_replaced() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "src");
        let dst = make_temp_dir(tmp.path(), "dst");
        let same = dated(make_temp_file(&src, "same.jpg", b"card two"), 3);
        let file = dated(make_temp_file(&src, "file.jpg", b"card two"), 3);
        let link = src.join("link");
        make_symlink(Path::new("/two"), &link);
        let folder = make_temp_dir(&src, "folder");
        make_temp_file(&folder, "two.jpg", b"card two");
        dated(make_temp_file(&dst, "same.jpg", b"asked about"), 1);
        dated(make_temp_file(&dst, "file.jpg", b"asked about"), 1);
        make_symlink(Path::new("/asked"), &dst.join("link"));
        dated(make_temp_dir(&dst, "folder"), 1);
        let sources = [same, file, link, folder];
        let answers = replace(&sources, &dst);

        // The first card's, in the meantime. The file is as long as the one asked about.
        dated(make_temp_file(&dst, "file.jpg", b"card one..."), 2);
        std::fs::remove_file(dst.join("link")).unwrap();
        make_symlink(Path::new("/one"), &dst.join("link"));
        dated(make_temp_file(&dst.join("folder"), "one.jpg", b"card one"), 2);
        let ran = copy_by(&sources, &dst, &answers);

        assert_eq!(
            ran.left(&dst),
            ["file.jpg", "link", "folder"].map(|name| (name.to_string(), Clash::Changed))
        );
        ran.result.unwrap();
        assert_eq!(std::fs::read(dst.join("same.jpg")).unwrap(), b"card two");
        assert_eq!(std::fs::read(dst.join("file.jpg")).unwrap(), b"card one...");
        assert_eq!(std::fs::read_link(dst.join("link")).unwrap(), Path::new("/one"));
        assert_eq!(entries(&dst.join("folder")), ["one.jpg"]);
        assert_eq!(ran.places.done, [dst.join("same.jpg")]);
        assert!(ran.places.made.is_empty(), "it was replaced, not made");
    }

    /// Replaced by nothing: what was asked about is gone, and the copy is made as anywhere
    /// nothing is — undoing it takes it away.
    #[test]
    fn a_place_emptied_after_the_question_is_a_free_one() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "src");
        let dst = make_temp_dir(tmp.path(), "dst");
        let sources = [
            make_temp_file(&src, "a.txt", b"new"),
            make_temp_dir(&src, "replaced"),
            make_temp_dir(&src, "merged"),
        ];
        make_temp_file(&dst, "a.txt", b"old");
        make_temp_dir(&dst, "replaced");
        make_temp_dir(&dst, "merged");
        let mut answers = replace(&sources, &dst);
        answers.places.insert(sources[2].clone(), Standing::Merge);
        std::fs::remove_dir_all(&dst).unwrap();
        std::fs::create_dir(&dst).unwrap();

        let ran = copy_by(&sources, &dst, &answers);

        ran.result.unwrap();
        assert!(ran.places.left.is_empty(), "{:?}", ran.places.left);
        assert_eq!(ran.places.made, sources.map(|source| at(&dst, &source)));
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"new");
    }

    /// Two copies in the queue, both answered "Replace" about one file: the second does not go
    /// over what the first has put there.
    #[test]
    fn of_two_copies_answered_about_one_file_the_second_leaves_the_first() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dst = make_temp_dir(tmp.path(), "dst");
        dated(make_temp_file(&dst, "a.jpg", b"old"), 1);
        let cards = ["one", "two"].map(|card| {
            let folder = make_temp_dir(tmp.path(), card);
            [dated(make_temp_file(&folder, "a.jpg", card.as_bytes()), 2)]
        });
        let answers = [0, 1].map(|card| replace(&cards[card], &dst));

        let first = copy_by(&cards[0], &dst, &answers[0]);
        let second = copy_by(&cards[1], &dst, &answers[1]);

        assert!(first.places.left.is_empty());
        assert_eq!(second.left(&dst), [("a.jpg".into(), Clash::Changed)]);
        assert_eq!(std::fs::read(dst.join("a.jpg")).unwrap(), b"one");
    }

    /// A plan of `tree`, holding `names`, into `dst`, the second of the items of the top level
    /// of it given the place of the first: what a disk that takes the two names for one makes
    /// of them. The items under a folder go with it.
    fn one_place_for_two(tree: &Path, names: [&str; 2], dst: &Path) -> CopyPlan {
        let mut plan = crate::copy_plan::build_copy_plan(
            &[tree.to_path_buf()],
            dst,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        let [first, second] = names.map(|name| at(dst, tree).join(name));
        for item in &mut plan.items {
            let (CopyItem::Directory { target, .. }
            | CopyItem::Symlink { target, .. }
            | CopyItem::File { target, .. }) = item;
            if let Ok(below) = target.strip_prefix(&second) {
                *target =
                    if below.as_os_str().is_empty() { first.clone() } else { first.join(below) };
            }
        }
        plan
    }

    /// `IMG_1.jpg` and `img_1.JPG` are one name on FAT, exFAT and a Windows share, and two
    /// files on Google Drive may have one title. The second went over the first, in silence,
    /// and a move then deleted both originals. Now the second is left out, and named with the
    /// first; its original is no part of what the copy took.
    #[test]
    fn of_two_files_with_one_place_the_second_is_left_out() {
        for carry in [Carry::Copy, Carry::Move] {
            let tmp = tempfile::TempDir::new().unwrap();
            let tree = make_temp_dir(tmp.path(), "tree");
            make_temp_file(&tree, "a.jpg", b"first");
            let second = make_temp_file(&tree, "b.jpg", b"second");
            make_temp_file(&tree, "c.jpg", b"third");
            let dst = make_temp_dir(tmp.path(), "dst");
            let mut plan = one_place_for_two(&tree, ["a.jpg", "b.jpg"], &dst);
            let mut places = Places::over_everything(&plan, &dst);

            let execute = match carry {
                Carry::Copy => execute_copy_plan,
                Carry::Move => execute_copy_part,
            };
            let reporter = MultiFileProgressReporter::detached();
            execute(&plan, &reporter, WriteMode::Cached, &mut places, &Cleanup::default()).unwrap();
            places.drop_left_out(&mut plan);

            assert_eq!(std::fs::read(dst.join("tree/a.jpg")).unwrap(), b"first", "{carry:?}");
            assert_eq!(entries(&dst.join("tree")), ["a.jpg", "c.jpg"], "{carry:?}");
            let clash = Clash::OneName("a.jpg".into());
            assert_eq!(places.left, [Mismatch { target: dst.join("tree/a.jpg"), clash }]);
            assert_eq!(plan.items.len(), 3, "{carry:?}");
            assert!(plan.items.iter().all(|item| item.source() != second), "{carry:?}");
            assert_eq!(plan.total_bytes, 10, "{carry:?}");
        }
    }

    /// Of two folders the second is left out whole: poured into the first, it would be one
    /// folder for two, and nobody asked for that.
    #[test]
    fn of_two_folders_with_one_place_the_second_is_left_out_whole() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&make_temp_dir(&tree, "a"), "one.txt", b"first");
        make_temp_file(&make_temp_dir(&make_temp_dir(&tree, "b"), "sub"), "two.txt", b"second");
        make_temp_file(&tree, "c.txt", b"after them");
        let dst = make_temp_dir(tmp.path(), "dst");
        let mut plan = one_place_for_two(&tree, ["a", "b"], &dst);
        let mut places = Places::over_everything(&plan, &dst);

        let reporter = MultiFileProgressReporter::detached();
        execute_copy_plan(&plan, &reporter, WriteMode::Cached, &mut places, &Cleanup::default())
            .unwrap();
        places.drop_left_out(&mut plan);

        assert_eq!(entries(&dst.join("tree")), ["a", "c.txt"]);
        assert_eq!(entries(&dst.join("tree/a")), ["one.txt"]);
        let clash = Clash::OneName("a".into());
        assert_eq!(places.left, [Mismatch { target: dst.join("tree/a"), clash }]);
        assert!(plan.items.iter().all(|item| !item.source().starts_with(tree.join("b"))));
        assert!(plan.items.iter().any(|item| item.source() == tree.join("a/one.txt")));
    }

    /// The two names were both in the question, the file there being the place of both. The
    /// first replaces it — with a copy of the same size and date, as it is when a folder is
    /// copied there again, so nothing about the file tells that it was replaced — and the
    /// second does not go over that.
    #[test]
    fn an_answer_given_for_two_names_of_one_place_replaces_it_once() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(tmp.path(), "tree");
        dated(make_temp_file(&tree, "a.jpg", b"first."), 1);
        dated(make_temp_file(&tree, "b.jpg", b"second"), 1);
        let dst = make_temp_dir(tmp.path(), "dst");
        dated(make_temp_file(&make_temp_dir(&dst, "tree"), "a.jpg", b"first."), 1);
        let plan = one_place_for_two(&tree, ["a.jpg", "b.jpg"], &dst);
        let mut places = Places::over_everything(&plan, &dst);

        let reporter = MultiFileProgressReporter::detached();
        execute_copy_plan(&plan, &reporter, WriteMode::Cached, &mut places, &Cleanup::default())
            .unwrap();

        assert_eq!(std::fs::read(dst.join("tree/a.jpg")).unwrap(), b"first.");
        assert_eq!(places.left.len(), 1);
        assert_eq!(places.left[0].clash, Clash::OneName("a.jpg".into()));
    }

    #[test]
    fn names_a_disk_may_take_for_one_are_twins() {
        let names = [
            "d/IMG_1.jpg",
            "d/other.jpg",
            "d/img_1.JPG",
            "e/IMG_1.jpg",
            "d/Отчёт",
            // The same word, its ё written as an е and the dots over it, in capitals.
            "d/ОТЧЕ\u{308}Т",
            "d/Img_1.jpg",
            "d/other.jpg",
        ];
        let twins = twins(names.iter().map(Path::new));
        assert_eq!(twins, HashMap::from([(2, 0), (5, 4), (6, 2), (7, 1)]));
    }

    /// Three names that fold to one, on a disk that tells the case of letters: the first has a
    /// place of its own, and the second and the third have one between them, as two files of
    /// one name on Google Drive do. The third was compared with the first alone, and went over
    /// the second where what it was to replace looked the same.
    #[test]
    fn a_name_is_compared_with_every_earlier_one_it_may_be() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(tmp.path(), "tree");
        for (name, content) in [("A.jpg", "first."), ("a.jpg", "second"), ("b.jpg", "third.")] {
            dated(make_temp_file(&tree, name, content.as_bytes()), 1);
        }
        let dst = make_temp_dir(tmp.path(), "dst");
        dated(make_temp_file(&make_temp_dir(&dst, "tree"), "a.jpg", b"second"), 1);
        let plan = one_place_for_two(&tree, ["a.jpg", "b.jpg"], &dst);
        let mut places = Places::over_everything(&plan, &dst);

        let reporter = MultiFileProgressReporter::detached();
        execute_copy_plan(&plan, &reporter, WriteMode::Cached, &mut places, &Cleanup::default())
            .unwrap();

        assert_eq!(std::fs::read(dst.join("tree/A.jpg")).unwrap(), b"first.");
        assert_eq!(std::fs::read(dst.join("tree/a.jpg")).unwrap(), b"second");
        let clash = Clash::OneName("a.jpg".into());
        assert_eq!(places.left, [Mismatch { target: dst.join("tree/a.jpg"), clash }]);
    }

    /// On a disk that tells the case of letters two such names are two files, and both go.
    #[test]
    fn twins_with_a_place_each_are_both_copied() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&tree, "Makefile", b"one");
        make_temp_file(&tree, "makefile", b"two");
        let dst = make_temp_dir(tmp.path(), "dst");

        for _ in 0..2 {
            copy_through_plan(std::slice::from_ref(&tree), &dst, SymlinkMode::Preserve).unwrap();
            assert_eq!(std::fs::read(dst.join("tree/Makefile")).unwrap(), b"one");
            assert_eq!(std::fs::read(dst.join("tree/makefile")).unwrap(), b"two");
        }
    }

    /// The names as a real disk has them: `GRUSTYFM_CASEFOLD_DIR` is a folder on one that does
    /// not tell the case of letters. A tmpfs is, where the kernel can (6.13 and later), in a
    /// namespace of one's own, with no root needed:
    ///
    /// ```text
    /// unshare -Urm bash -c 'd=$(mktemp -d); mount -t tmpfs -o casefold=utf8-12.1.0 none "$d"
    ///   mkdir "$d/x"; chattr +F "$d/x"
    ///   GRUSTYFM_CASEFOLD_DIR="$d/x" cargo test casefold_probe -- --ignored --nocapture'
    /// ```
    #[test]
    #[ignore]
    fn casefold_probe() {
        let Ok(base) = std::env::var("GRUSTYFM_CASEFOLD_DIR") else {
            panic!("set GRUSTYFM_CASEFOLD_DIR to a folder that does not tell the case of letters");
        };
        // A folder of its own, whatever there is in the one given.
        let own = tempfile::Builder::new().prefix("copies-").tempdir_in(base).unwrap();
        let base = own.path();
        make_temp_file(base, "probe", b"");
        assert!(
            gfile::exists(&base.join("PROBE"), &gfile::never()),
            "this one tells the case of letters"
        );

        let tmp = tempfile::TempDir::new().unwrap();
        let tree = make_temp_dir(tmp.path(), "tree");
        for (name, day) in [("IMG_1.jpg", 1), ("img_1.JPG", 2), ("Отчёт", 1), ("отчёт", 2)]
        {
            dated(make_temp_file(&tree, name, name.as_bytes()), day);
        }
        make_temp_file(&make_temp_dir(&tree, "Net"), "one.txt", b"Net");
        make_temp_file(&make_temp_dir(&tree, "net"), "two.txt", b"net");
        let sources = [tree.clone()];
        let named = [("tree/img_1.JPG", "IMG_1.jpg"), ("tree/net", "Net"), ("tree/отчёт", "Отчёт")]
            .map(|(second, first)| (second.to_string(), Clash::OneName(first.into())));
        let as_the_first_left_it = || {
            assert_eq!(std::fs::read(base.join("tree/IMG_1.jpg")).unwrap(), b"IMG_1.jpg");
            assert_eq!(std::fs::read(base.join("tree/Отчёт")).unwrap(), "Отчёт".as_bytes());
            assert_eq!(entries(&base.join("tree/Net")), ["one.txt"]);
        };

        let ran = copy_by(&sources, base, &Answers::default());
        ran.result.as_ref().unwrap();
        assert_eq!(ran.left(base), named, "copied where nothing was");
        as_the_first_left_it();

        // Again, merged into what is there with "Replace all": both names of each are in the
        // question, and one file is.
        let plan = crate::copy_plan::build_copy_plan(
            &sources,
            base,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        let findings = merge::look(&plan, &[base.join("tree")], &gfile::never()).unwrap();
        assert_eq!(findings.meetings.len(), 5, "{findings:?}");
        let answers = Answers {
            places: answered(&sources, base, |_| Standing::Merge),
            files: merge::Answer {
                policy: merge::ExistingFiles::Replace,
                about: findings.meetings.into_iter().map(|met| (met.target, met.there)).collect(),
            },
        };
        let ran = copy_by(&sources, base, &answers);
        ran.result.as_ref().unwrap();
        assert_eq!(ran.left(base), named, "merged with Replace all");
        as_the_first_left_it();

        // And replacing the whole folder.
        let ran = copy_by(&sources, base, &replace(&sources, base));
        ran.result.as_ref().unwrap();
        assert_eq!(ran.left(base), named, "replaced");
        as_the_first_left_it();
        assert_eq!(entries(base), ["probe", "tree"], "something was left beside");
    }

    // === Folders replaced one at a time ===

    /// Folders `a` and `b` to be copied, a file `new.txt` in each, and the two there already,
    /// each with a file `old.txt`; answered "Replace" about both.
    fn two_to_replace(tmp: &Path) -> ([PathBuf; 2], PathBuf, Answers) {
        let src = make_temp_dir(tmp, "src");
        let dst = make_temp_dir(tmp, "dst");
        let sources = ["a", "b"].map(|name| {
            make_temp_file(&make_temp_dir(&dst, name), "old.txt", b"old");
            let folder = make_temp_dir(&src, name);
            make_temp_file(&folder, "new.txt", b"new");
            folder
        });
        let answers = replace(&sources, &dst);
        (sources, dst, answers)
    }

    /// Copies `sources` as [`copy_by`] does and stops the copy while it reads `file`, having
    /// run `meanwhile`.
    fn copy_stopped_at(
        file: &Path,
        sources: &[PathBuf],
        folder: &Path,
        answers: &Answers,
        meanwhile: impl FnOnce() + 'static,
    ) -> Ran {
        let reporter = MultiFileProgressReporter::detached();
        let copy = || copy_reported(sources, folder, answers, &reporter, || {});
        stopped_at(file, &reporter, meanwhile, copy)
    }

    /// What a copy of `tree` into `dest` takes, in the order it goes: the folder, then the files
    /// as the disk lists them.
    pub(crate) fn order_of(tree: &Path, dest: &Path) -> Vec<PathBuf> {
        let sources = [tree.to_path_buf()];
        let never = crate::gfile::never();
        let plan = crate::copy_plan::build_copy_plan(&sources, dest, SymlinkMode::Preserve, &never);
        plan.unwrap().items.iter().map(|item| item.source().to_path_buf()).collect()
    }

    /// Does `work`, a copy with `reporter`, and stops it in the middle of `file`, having run
    /// `meanwhile`.
    pub(crate) fn stopped_at<T>(
        file: &Path,
        reporter: &MultiFileProgressReporter,
        meanwhile: impl FnOnce() + 'static,
        work: impl FnOnce() -> T,
    ) -> T {
        let reporter = reporter.clone();
        let then = move || {
            meanwhile();
            reporter.cancel();
        };
        halfway::through(file, then, work)
    }

    /// What is noted of a copy for undoing it is what it made: with a file that somebody has put
    /// into the new folder while it was being filled, or saved over one of the copy's, the folder
    /// is not what the copy left, and undoing it is to leave that alone.
    #[test]
    fn what_others_put_into_a_folder_being_copied_is_no_part_of_the_copy() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (src, dst) = (make_temp_dir(tmp.path(), "src"), make_temp_dir(tmp.path(), "dst"));
        let tree = make_temp_dir(&src, "tree");
        for name in ["1.txt", "2.txt"] {
            make_temp_file(&tree, name, b"new");
        }
        let order = order_of(&tree, &dst);
        let there = dst.join("tree");
        let saved = there.join(order[1].file_name().unwrap());
        let reporter = MultiFileProgressReporter::detached();
        let copied = |theirs: PathBuf| {
            let _ = std::fs::remove_dir_all(&there);
            let ran = halfway::through(
                &order[2],
                move || std::fs::write(theirs, b"an hour of work").unwrap(),
                || copy_into_free_places(std::slice::from_ref(&tree), &dst),
            );
            ran.result.unwrap();
            let made = made_by(ran.places.made, &ran.places.traces, &reporter);
            let now = crate::fingerprint::of(&there, &gfile::never()).unwrap().value;
            (made, now)
        };

        let theirs = there.join("theirs.txt");
        let (made, now) = copied(theirs.clone());
        assert_ne!(made, [(there.clone(), Some(now))]);
        std::fs::remove_file(theirs).unwrap();
        let without = crate::fingerprint::of(&there, &gfile::never()).unwrap().value;
        assert_eq!(made, [(there.clone(), Some(without))]);

        let (made, now) = copied(saved);
        assert!(made[0].1.is_some() && made[0].1 != Some(now));
    }

    /// Two copies to the place of one folder, each answered "Replace" about that one, on a server
    /// that does not say when a thing was made: the folder the first has made is of the same date,
    /// and the second does not take it for the one asked about.
    #[test]
    fn a_folder_another_copy_has_put_there_is_not_replaced_by_an_answer_before_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let date = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_577_836_800);
        let folder = |at: &str| {
            std::fs::create_dir_all(tmp.path().join(at)).unwrap();
            make_temp_file(&tmp.path().join(at), "a.txt", at.as_bytes());
            std::fs::File::open(tmp.path().join(at)).unwrap().set_modified(date).unwrap();
            tmp.path().join(at)
        };
        let there = folder("server/project");
        let copies = ["one/project", "two/project"].map(|at| {
            let sources = [folder(at)];
            let mut answers = replace(&sources, there.parent().unwrap());
            for answer in answers.places.values_mut() {
                let Standing::Replace(seen) = answer else { unreachable!() };
                seen.created = None;
            }
            (sources, answers)
        });

        let [first, second] =
            copies.map(|(sources, answers)| copy_by(&sources, there.parent().unwrap(), &answers));

        first.result.as_ref().unwrap();
        assert!(first.places.left.is_empty());
        assert_eq!(second.left(there.parent().unwrap()), [("project".to_string(), Clash::Changed)]);
        assert_eq!(std::fs::read(there.join("a.txt")).unwrap(), b"one/project");
    }

    /// A copy that is stopped clears away the file it was writing — that one, whatever has its
    /// name by then. A file put there meanwhile was deleted for the unfinished one.
    #[test]
    fn a_copy_stopped_does_not_delete_what_has_taken_the_place_of_its_file() {
        for far in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let (src, dst) = (make_temp_dir(tmp.path(), "src"), make_temp_dir(tmp.path(), "dst"));
            let source = make_temp_file(&src, "big.bin", b"new");
            let _far = far.then(|| crate::mounts::pretended::mounted_at(&dst));
            let place = dst.join("big.bin");
            let theirs = place.clone();
            let sources = std::slice::from_ref(&source);

            let nothing = || {};
            let ran = copy_stopped_at(&source, sources, &dst, &Answers::default(), nothing);
            assert!(ran.result.unwrap_err().is_cancelled());
            assert_eq!((entries(&dst), ran.left_aside), (vec![], vec![]), "far: {far}");

            let ran = copy_stopped_at(&source, sources, &dst, &Answers::default(), move || {
                std::fs::remove_file(&theirs).unwrap();
                std::fs::write(&theirs, b"an hour of work").unwrap();
            });
            assert!(ran.result.unwrap_err().is_cancelled());
            assert_eq!(std::fs::read(&place).unwrap(), b"an hour of work", "far: {far}");
            assert_eq!(ran.left_aside.len(), 1, "{:?}", ran.left_aside);
            assert!(ran.left_aside[0].contains("big.bin"), "{}", ran.left_aside[0]);
        }
    }

    /// And of a folder that was to replace another it takes away what it has made there, but not
    /// a file somebody has saved over one of those since.
    #[test]
    fn a_folder_given_up_keeps_what_was_saved_over_its_files() {
        for far in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let (src, dst) = (make_temp_dir(tmp.path(), "src"), make_temp_dir(tmp.path(), "dst"));
            let folder = make_temp_dir(&src, "a");
            for name in ["1.txt", "2.txt"] {
                make_temp_file(&folder, name, b"new");
            }
            make_temp_file(&make_temp_dir(&dst, "a"), "old.txt", b"old");
            let sources = [folder];
            let order = order_of(&sources[0], &dst);
            let answers = replace(&sources, &dst);
            let _far = far.then(|| crate::mounts::pretended::mounted_at(&dst));
            let saved = dst.join("a").join(order[1].file_name().unwrap());

            let ran = copy_stopped_at(&order[2], &sources, &dst, &answers, move || {
                std::fs::write(&saved, b"an hour of work").unwrap();
            });

            assert!(ran.result.unwrap_err().is_cancelled());
            assert_eq!(entries(&dst.join("a")), ["old.txt"], "far: {far}");
            let aside = entries(&dst).into_iter().find(|name| name != "a").expect("it is gone");
            let kept = dst.join(&aside);
            assert_eq!(entries(&kept), [order[1].file_name().unwrap().to_str().unwrap()]);
            assert!(
                ran.left_aside.iter().any(|said| said.contains(&aside)),
                "{:?}",
                ran.left_aside
            );
        }
    }

    /// Stopped on the second folder: the first is the new one, whole, the second the old one,
    /// put back — and no part of what the copy did, or Ctrl+Z would stop on it.
    #[test]
    fn a_copy_stopped_on_the_second_folder_leaves_the_first_replaced() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (sources, dst, answers) = two_to_replace(tmp.path());

        let ran = copy_stopped_at(&sources[1].join("new.txt"), &sources, &dst, &answers, || {});

        let error = ran.result.unwrap_err();
        assert!(error.is_cancelled(), "{error:?}");
        assert_eq!(entries(&dst), ["a", "b"], "something was left beside");
        assert_eq!(entries(&dst.join("a")), ["new.txt"]);
        assert_eq!(entries(&dst.join("b")), ["old.txt"]);
        assert_eq!(ran.places.done, [dst.join("a")]);
        assert!(ran.places.made.is_empty());
        assert!(ran.left_aside.is_empty(), "{:?}", ran.left_aside);
    }

    /// Stopped on the first: the second is where it was all the while, and whatever another
    /// program has done with it stays. It used to be moved aside with the first before
    /// anything was copied, and what came to its place was deleted when it was put back.
    #[test]
    fn a_copy_stopped_on_the_first_folder_has_not_touched_the_second() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (sources, dst, answers) = two_to_replace(tmp.path());
        let theirs = dst.join("b/theirs.txt");

        let ran = copy_stopped_at(&sources[0].join("new.txt"), &sources, &dst, &answers, || {
            std::fs::write(theirs, b"theirs").unwrap();
        });

        let error = ran.result.unwrap_err();
        assert!(error.is_cancelled(), "{error:?}");
        assert_eq!(entries(&dst), ["a", "b"]);
        assert_eq!(entries(&dst.join("a")), ["old.txt"]);
        assert_eq!(entries(&dst.join("b")), ["old.txt", "theirs.txt"]);
        assert!(ran.places.done.is_empty(), "{:?}", ran.places.done);
        assert!(ran.left_aside.is_empty(), "{:?}", ran.left_aside);
    }

    /// Another program's file in the unfinished folder is not deleted with it: what the copy
    /// made goes, the rest stays beside the old folder, and is said with the name it is under.
    #[test]
    fn a_file_of_somebody_elses_in_an_unfinished_folder_is_kept_and_named() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (sources, dst, answers) = two_to_replace(tmp.path());
        make_temp_file(&make_temp_dir(&sources[0], "a-first"), "before.txt", b"copied before");
        let theirs = dst.join("a/theirs.txt");

        let ran =
            copy_stopped_at(&sources[0].join("new.txt"), &sources[..1], &dst, &answers, || {
                std::fs::write(theirs, b"theirs").unwrap();
            });

        let error = ran.result.unwrap_err();
        assert!(error.is_cancelled(), "{error:?}");
        assert_eq!(entries(&dst.join("a")), ["old.txt"]);
        let beside = entries(&dst)
            .into_iter()
            .find(|name| name.starts_with(".grustyfm-tmp-"))
            .expect("the other program's file is gone");
        assert_eq!(entries(&dst.join(&beside)), ["theirs.txt"]);
        assert_eq!(ran.left_aside.len(), 1, "{:?}", ran.left_aside);
        assert!(ran.left_aside[0].contains(&beside), "{}", ran.left_aside[0]);
    }

    /// A server, or a disk the system mounted, that falls silent in the middle of an operation:
    /// its daemon is stopped by a signal, and the operation cancelled. It has to end — at once
    /// where it only reads, in [`Patience`]'s time where something is left to clear away — and
    /// to say what it left; and what wakes with the daemon must delete nothing more.
    ///
    /// Off by default: it needs a mount of its own, in a session of its own, by its daemon's
    /// process id, with the mounted folder on this machine.
    ///
    /// ```text
    /// GRUSTYFM_FAR_DIR=<the folder as it is mounted> GRUSTYFM_FAR_BACK=<the same folder> \
    ///   GRUSTYFM_FAR_PIDS=<pid,…> GRUSTYFM_TEST_COPY_MBPS=20 GRUSTYFM_TEST_ENTRIES_PER_SECOND=500 \
    ///   cargo test silent_server_probe -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore]
    fn silent_server_probe() {
        use std::time::{Duration, Instant};

        let setting = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
        // In a folder of its own, which must not be there yet.
        let [far, back] = ["GRUSTYFM_FAR_DIR", "GRUSTYFM_FAR_BACK"]
            .map(|name| PathBuf::from(setting(name)).join("grustyfm-probe"));
        std::fs::create_dir(&back).unwrap();
        let pids: Vec<i32> = setting("GRUSTYFM_FAR_PIDS")
            .split(',')
            .map(|pid| pid.trim().parse().unwrap())
            .collect();
        assert!(gfile::is_far(&far), "{} is not far away", far.display());
        let signal = |signal| {
            for pid in &pids {
                // SAFETY: a plain call; the processes are the ones the probe was given.
                assert_eq!(unsafe { libc::kill(*pid, signal) }, 0, "no process {pid}");
            }
        };

        let here = tempfile::TempDir::new().unwrap();
        let big = make_temp_file(here.path(), "big.bin", &vec![7u8; 100_000_000]);
        make_temp_file(&back, "read.bin", &vec![7u8; 100_000_000]);
        make_temp_file(&back, "old.bin", b"the old");
        for tree in ["tree", "deleted"] {
            for folder in 0..100 {
                let folder = back.join(tree).join(folder.to_string());
                std::fs::create_dir_all(&folder).unwrap();
                for file in 0..20 {
                    make_temp_file(&folder, &file.to_string(), b"x");
                }
            }
        }

        type Work = Box<dyn FnOnce(&MultiFileProgressReporter) -> String + Send>;
        let copy = |sources: Vec<PathBuf>, folder: PathBuf, answers: Option<Answers>| -> Work {
            Box::new(move |reporter| {
                let nobody = gfile::never();
                let mode = SymlinkMode::Preserve;
                let plan =
                    crate::copy_plan::build_copy_plan(&sources, &folder, mode, &nobody).unwrap();
                let answers = answers.unwrap_or_default();
                let (settled, mut places) =
                    Places::settle(plan, &folder, &answers.places, &answers.files, &nobody)
                        .unwrap();
                let cleanup = Cleanup::of(reporter);
                let plan = settled.plan;
                let result =
                    execute_copy_plan(&plan, reporter, WriteMode::Cached, &mut places, &cleanup);
                format!("{result:?}, said {:?}", cleanup.into_messages())
            })
        };
        let new_old = make_temp_file(&make_temp_dir(here.path(), "new"), "old.bin", &[7; 50 << 20]);
        let answers = replace(std::slice::from_ref(&new_old), &far);
        let (walked, printed) = (far.join("tree"), far.join("tree"));
        let traces = Traces::of_all_at(&printed);
        let deleted = vec![far.join("deleted")];
        let received = make_temp_dir(here.path(), "received");

        let cases: Vec<(&str, u64, Work)> = vec![
            ("a file written there", 12, copy(vec![big], far.clone(), None)),
            ("a file replaced there", 12, copy(vec![new_old], far.clone(), Some(answers))),
            ("a file read from there", 2, copy(vec![far.join("read.bin")], received.clone(), None)),
            (
                "a folder gone through",
                2,
                Box::new(move |reporter| {
                    loop {
                        let asked = &reporter.cancellable;
                        let (folders, mode) =
                            (std::slice::from_ref(&walked), SymlinkMode::Preserve);
                        let plan =
                            crate::copy_plan::build_copy_plan(folders, Path::new("/"), mode, asked);
                        if let Err(error) = plan {
                            break error.to_string();
                        }
                    }
                }),
            ),
            (
                "the copies looked at",
                2,
                Box::new(move |reporter| {
                    loop {
                        let made = made_by(vec![printed.clone()], &traces, reporter);
                        if made[0].1.is_none() {
                            break "noted without its likeness".to_owned();
                        }
                    }
                }),
            ),
            (
                "a folder deleted",
                2,
                Box::new(move |reporter| {
                    let asked = crate::deletion::asked_about(&deleted);
                    format!("{:?}", crate::deletion::delete(&asked, reporter))
                }),
            ),
        ];
        let count = |tree: &str| {
            gfile::contents_first(&back.join(tree), None, &gfile::never(), || true)
                .map_or(0, |entries| entries.len())
        };

        for (name, limit, work) in cases {
            let reporter = std::sync::Arc::new(MultiFileProgressReporter::detached());
            let (ended, end) = std::sync::mpsc::channel();
            let given = reporter.clone();
            std::thread::spawn(move || ended.send(work(&given)));
            std::thread::sleep(Duration::from_millis(700));
            signal(libc::SIGSTOP);
            let early = end.recv_timeout(Duration::from_millis(600));
            assert!(early.is_err(), "{name}: over before the server fell silent: {early:?}");

            let cancelled = Instant::now();
            reporter.cancel();
            let outcome = end.recv_timeout(Duration::from_secs(30));
            let took = cancelled.elapsed();
            // The same names are somebody's again by the time the server wakes.
            let left = count("deleted");
            signal(libc::SIGCONT);
            println!("{name}: {:.1} s, {outcome:?}", took.as_secs_f32());
            assert!(took < Duration::from_secs(limit), "{name}: it went on for {took:?}");
            assert!(outcome.is_ok(), "{name}: it never ended");

            std::thread::sleep(Duration::from_millis(1500));
            // At most the one deletion the server had been asked for.
            let left_now = count("deleted");
            assert!(
                left - left_now <= 1,
                "{name}: {left} before the server woke, {left_now} after"
            );
            assert_eq!(std::fs::read(back.join("old.bin")).unwrap(), b"the old", "{name}");
            println!("    there now: {:?}; here: {:?}", entries(&back), entries(&received));
        }
    }

    /// A run of the real engine against a real gvfs location. Off by default: it needs a
    /// phone or a server plugged in, and it writes to it.
    ///
    /// Paths are built the way the application builds them: a write goes to
    /// `<folder>/<name>`, and what was found there is addressed by the name its listing
    /// gave — which on Google Drive is an id, not the title. So the folders it copies back
    /// and moves are picked out of a listing by title ([`child_titled`]), as a user picks
    /// them out of the panel.
    ///
    /// ```text
    /// GRUSTYFM_GVFS_DIR="/run/user/1000/gvfs/mtp:host=…/Internal shared storage/Download" \
    ///   cargo test gvfs_probe -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore]
    fn gvfs_probe() {
        use std::time::Instant;

        let Ok(base) = std::env::var("GRUSTYFM_GVFS_DIR") else {
            panic!("set GRUSTYFM_GVFS_DIR to a writable folder on a gvfs mount");
        };
        // Made by the probe or not used at all: it is deleted at the end, with all there is in it.
        let remote = Path::new(&base).join("grustyfm-probe");
        assert!(gfile::absent(&remote, &gfile::never()), "{} may be there", remote.display());
        crate::gfile::make_dir(&remote, &gfile::never()).unwrap();

        let local = tempfile::TempDir::new().unwrap();
        let source = local.path().join("probe.bin");
        let content: Vec<u8> = (0..8 * 1024 * 1024).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(&source, &content).unwrap();

        let copy = |what: &str| {
            let plan = crate::copy_plan::build_copy_plan(
                std::slice::from_ref(&source.to_path_buf()),
                &remote,
                SymlinkMode::Preserve,
                &gfile::never(),
            )
            .unwrap();
            let started = Instant::now();
            over_everything(&plan, &remote).unwrap();
            println!("{what}: {:?}", started.elapsed());
        };

        copy("copy of 8 MB onto the device");
        let back = std::fs::read(remote.join("probe.bin")).unwrap();
        assert_eq!(back.len(), content.len());
        assert_eq!(back, content, "the copy differs from the source");

        // The same file again, over the one that is now there.
        copy("replacing it");
        assert_eq!(std::fs::read(remote.join("probe.bin")).unwrap().len(), content.len());

        // F2.
        let started = Instant::now();
        crate::gfile::rename_in_place(&remote.join("probe.bin"), "renamed.bin", &gfile::never())
            .unwrap();
        println!("rename: {:?}", started.elapsed());
        assert!(gfile::exists(&remote.join("renamed.bin"), &gfile::never()));
        assert!(!gfile::exists(&remote.join("probe.bin"), &gfile::never()));

        // F2 by the name the listing gives, and back as undoing it goes: on Drive that name
        // is an id, which F2 leaves as it is, and the title goes back on the same path
        // (`way_back` in app/undo.rs).
        let listed = child_titled(&remote, "renamed.bin");
        crate::gfile::rename_in_place(&listed, "titled.bin", &gfile::never()).unwrap();
        let titled = child_titled(&remote, "titled.bin");
        println!(
            "F2 by the listed name: the path {}",
            if titled == listed { "stayed" } else { "changed" }
        );
        crate::gfile::rename_in_place(&titled, "renamed.bin", &gfile::never()).unwrap();
        child_titled(&remote, "renamed.bin");

        // F6 within the device: a native move into a subfolder, or the fallback. Under the
        // name the listing gives, as `transfer_look` names a move: on Drive that is the id,
        // and the title has to survive it.
        crate::gfile::make_dir_all(&remote.join("inner"), &gfile::never()).unwrap();
        let inner = child_titled(&remote, "inner");
        let file = child_titled(&remote, "renamed.bin");
        let started = Instant::now();
        match crate::gfile::move_to(&file, &inner.join(file.file_name().unwrap()), &gfile::never())
        {
            Ok(()) => {
                println!("native move: {:?}", started.elapsed());
                child_titled(&inner, "renamed.bin");
            }
            Err(error) => println!(
                "native move refused after {:?}: {error} (gio code {:?}) — the app falls back to copying",
                started.elapsed(),
                crate::gfile::gio_code(&error)
            ),
        }

        // F5 of a folder there: a file, a subfolder, an empty folder.
        let tree = local.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::create_dir_all(tree.join("empty")).unwrap();
        std::fs::write(tree.join("a.txt"), b"aaa").unwrap();
        std::fs::write(tree.join("sub/b.txt"), b"bbb").unwrap();
        for name in ["a.txt", "sub/b.txt", "sub", "empty", ""] {
            set_date(&tree.join(name), on_day(18_000));
        }
        let seconds = on_day(18_000).duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let kept = |path: &Path| {
            let dated = gfile::query(path, false, &gfile::never()).unwrap().modified;
            if dated.is_some_and(|dated| dated.seconds == seconds) { "kept" } else { "not kept" }
        };
        let copy_tree = || {
            let plan = crate::copy_plan::build_copy_plan(
                std::slice::from_ref(&tree),
                &remote,
                SymlinkMode::Preserve,
                &gfile::never(),
            )
            .unwrap();
            over_everything(&plan, &remote).unwrap();
        };
        let started = Instant::now();
        copy_tree();
        println!("copy of a folder tree onto the device: {:?}", started.elapsed());
        let there = child_titled(&remote, "tree");
        println!(
            "the dates there: a file's {}, a folder's {}",
            kept(&child_titled(&there, "a.txt")),
            kept(&child_titled(&there, "sub"))
        );

        // "Replace" on that folder: the old one aside, the copy, then the old one gone. One
        // "tree" must be left, and nothing beside it.
        let started = Instant::now();
        let sources = std::slice::from_ref(&tree);
        let ran = copy_by(sources, &remote, &replace(sources, &remote));
        ran.result.unwrap();
        assert_eq!((ran.places.left, ran.left_aside), (Vec::new(), Vec::new()));
        println!("replacing the folder: {:?}", started.elapsed());
        child_titled(&remote, "tree");
        let titles: Vec<String> = gfile::list_children(&remote, &gfile::never())
            .unwrap()
            .entries
            .into_iter()
            .map(|child| title_of(&child))
            .collect();
        // renamed.bin is still here where the backend refused the move above.
        assert_eq!(titles.iter().filter(|title| *title == "tree").count(), 1, "{titles:?}");
        assert!(
            titles.iter().all(|title| ["inner", "tree", "renamed.bin"].contains(&title.as_str())),
            "replacing the folder left something behind: {titles:?}"
        );

        // F5 back: from the folder as listed, to this machine. What arrives has to carry the
        // names the user saw, not the ids the paths are made of.
        let back = local.path().join("back");
        std::fs::create_dir(&back).unwrap();
        let started = Instant::now();
        let plan = crate::copy_plan::build_copy_plan(
            &[child_titled(&remote, "tree")],
            &back,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        over_everything(&plan, &back).unwrap();
        println!("copy of the folder tree back: {:?}", started.elapsed());
        assert_eq!(std::fs::read(back.join("tree/a.txt")).unwrap(), b"aaa");
        assert_eq!(std::fs::read(back.join("tree/sub/b.txt")).unwrap(), b"bbb");
        assert!(back.join("tree/empty").is_dir());
        println!(
            "the dates back here: a file's {}, a folder's {}",
            kept(&back.join("tree/a.txt")),
            kept(&back.join("tree/sub"))
        );

        // F8.
        let started = Instant::now();
        crate::within::delete_tree(&remote, &gfile::never(), || {}).unwrap();
        println!("recursive delete: {:?}", started.elapsed());
        assert!(!gfile::exists(&remote, &gfile::never()));
    }

    /// What a listing calls an entry: its title where the backend has one.
    fn title_of(child: &gfile::Child) -> String {
        child
            .titles
            .display_name
            .clone()
            .unwrap_or_else(|| child.name.to_string_lossy().into_owned())
    }

    /// Asks `look` until it answers, for up to 20 s.
    ///
    /// Google Drive lists what it has been told about only eventually: gvfs keeps its own
    /// cache of a folder, and once that expires — a minute into this probe — the folder is
    /// fetched again from Google, which can leave out something created seconds before.
    /// Measured: the replaced "tree" was missing from the listing right after the
    /// replacement and back a few seconds later, contents intact.
    fn eventually<T>(what: &str, look: impl Fn() -> Option<T>) -> T {
        let started = std::time::Instant::now();
        loop {
            if let Some(found) = look() {
                return found;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(20), "never saw {what}");
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }

    /// The path of the entry in `dir` that the listing shows as `title`, made of the name
    /// the listing gives — the id, on Google Drive.
    fn child_titled(dir: &Path, title: &str) -> PathBuf {
        eventually(&format!("\"{title}\" in {}", dir.display()), || {
            gfile::list_children(dir, &gfile::never())
                .unwrap()
                .entries
                .into_iter()
                .find(|child| title_of(child) == title)
                .map(|child| dir.join(&child.name))
        })
    }

    // === rename_over ===

    /// What is at `path`, as a question would show it now.
    fn seen(path: &Path) -> Info {
        gfile::query(path, false, &gfile::never()).unwrap()
    }

    /// "Replace" on a folder within one volume. `rename` alone refuses a destination
    /// directory that is not empty, which is why this used to report "Nothing was moved"
    /// and give no reason at all.
    #[test]
    fn renaming_over_a_folder_leaves_nothing_of_the_old_one() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        make_temp_file(&source, "new.txt", b"new");

        let target = make_temp_dir(tmp.path(), "target");
        make_temp_file(&target, "old.txt", b"old");

        rename_over(&source, &target, Some(&seen(&target)), &Cleanup::default(), &gfile::never())
            .unwrap();

        assert!(!source.exists(), "the source was left where it was");
        assert!(target.join("new.txt").exists());
        assert!(!target.join("old.txt").exists(), "the replaced folder's contents survived");
    }

    /// The whole reason the old folder is moved aside rather than deleted: if the rename
    /// does not happen, the user must still have what they had. Forced deterministically
    /// with a source that does not exist, so the displacement succeeds and the rename
    /// cannot.
    #[test]
    fn a_failed_rename_puts_the_replaced_folder_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = make_temp_dir(tmp.path(), "target");
        make_temp_file(&target, "precious.txt", b"precious");

        let missing = tmp.path().join("no_such_source");
        rename_over(&missing, &target, Some(&seen(&target)), &Cleanup::default(), &gfile::never())
            .unwrap_err();

        assert!(target.is_dir(), "the replaced folder was not put back");
        assert_eq!(std::fs::read_to_string(target.join("precious.txt")).unwrap(), "precious");
    }

    #[test]
    fn a_file_is_not_moved_over_another_name_of_itself() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_file(tmp.path(), "a.txt", b"one file");
        let target = tmp.path().join("b.txt");
        std::fs::hard_link(&source, &target).unwrap();
        let onto = |target: &Path| {
            let seen = seen(target);
            rename_over(&source, target, Some(&seen), &Cleanup::default(), &gfile::never())
        };

        let error = onto(&target).unwrap_err();
        assert!(matches!(error, FmError::SameFile(_)), "{error:?}");
        assert_eq!(entries(tmp.path()), ["a.txt", "b.txt"]);

        // A link that leads to it is a thing of its own, and is replaced.
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        onto(&link).unwrap();
        assert_eq!(entries(tmp.path()), ["b.txt", "link"]);
        assert!(!link.is_symlink());
    }

    #[test]
    fn renaming_with_nothing_to_replace_is_a_plain_rename() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_file(tmp.path(), "a.txt", b"data");
        let target = tmp.path().join("b.txt");

        rename_over(&source, &target, None, &Cleanup::default(), &gfile::never()).unwrap();

        assert!(!source.exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "data");
    }

    /// Where nobody answered about anything at the target, the move does not go over what
    /// has turned up there: two files of one name moved into one folder went one over the
    /// other, and the first was gone for good.
    #[test]
    fn renaming_into_a_free_place_leaves_what_turned_up_there() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_file(tmp.path(), "a.txt", b"second");
        let target = make_temp_file(tmp.path(), "b.txt", b"first");

        let error =
            rename_over(&source, &target, None, &Cleanup::default(), &gfile::never()).unwrap_err();

        assert!(error.is_already_there(), "{error}");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "second");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "first");
    }

    /// The answer was about what was there then: a file or a folder that has come to the
    /// target's place since stays, and so does the source. Gone, it leaves the place free.
    #[test]
    fn renaming_over_what_changed_after_the_question_leaves_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = make_temp_file(tmp.path(), "file", b"moved");
        let folder = make_temp_dir(tmp.path(), "folder");
        let target = dated(make_temp_file(tmp.path(), "target", b"asked"), 1);
        let asked = seen(&target);
        dated(make_temp_file(tmp.path(), "target", b"other"), 2);
        let refused =
            rename_over(&file, &target, Some(&asked), &Cleanup::default(), &gfile::never())
                .unwrap_err();
        assert!(refused.is_already_there(), "{refused}");
        assert_eq!(std::fs::read(&target).unwrap(), b"other");

        std::fs::remove_file(&target).unwrap();
        dated(make_temp_dir(tmp.path(), "target"), 1);
        let asked = seen(&target);
        make_temp_file(&target, "theirs.txt", b"theirs");
        let refused =
            rename_over(&folder, &target, Some(&asked), &Cleanup::default(), &gfile::never())
                .unwrap_err();
        assert!(refused.is_already_there(), "{refused}");
        assert_eq!(entries(&target), ["theirs.txt"]);
        assert_eq!(entries(tmp.path()), ["file", "folder", "target"]);

        std::fs::remove_dir_all(&target).unwrap();
        rename_over(&file, &target, Some(&asked), &Cleanup::default(), &gfile::never()).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"moved");
    }

    /// A backend that moves and answers with an error: the move happened, and is a move —
    /// the old folder goes as after any, and nothing is put back over what arrived. It
    /// used to be deleted as an unfinished copy, and the old folder put back in its place.
    #[test]
    fn a_move_that_happened_though_it_said_it_failed_is_a_move() {
        let said_failed = |source: &Path, target: &Path, _| {
            std::fs::rename(source, target)?;
            Err(std::io::Error::other("the backend answered with an error"))
        };

        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        make_temp_file(&source, "new.txt", b"new");
        let target = make_temp_dir(tmp.path(), "target");
        make_temp_file(&target, "old.txt", b"old");
        let left_aside = Cleanup::default();
        let there = seen(&target);
        rename_over_with(
            &source,
            &target,
            Some(&there),
            false,
            &left_aside,
            &gfile::never(),
            said_failed,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(target.join("new.txt")).unwrap(), "new");
        assert_eq!(entries(tmp.path()), vec!["target"], "the old folder is still about");
        assert_eq!(left_aside.len(), 0, "{left_aside:?}");

        // Into a free place, the same.
        let free = tmp.path().join("free");
        rename_over_with(&target, &free, None, false, &left_aside, &gfile::never(), said_failed)
            .unwrap();
        assert_eq!(std::fs::read_to_string(free.join("new.txt")).unwrap(), "new");
    }

    /// A file put over a file is not judged by the disk: the file there before is no sign
    /// that the move happened. It stays a failure, and nothing is deleted.
    #[test]
    fn a_file_over_a_file_that_said_it_failed_stays_a_failure() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_file(tmp.path(), "a.txt", b"new");
        let target = make_temp_file(tmp.path(), "b.txt", b"old");

        let there = seen(&target);
        let result = rename_over_with(
            &source,
            &target,
            Some(&there),
            false,
            &Cleanup::default(),
            &gfile::never(),
            |a, b, _| {
                std::fs::rename(a, b)?;
                Err(std::io::Error::other("the backend answered with an error"))
            },
        );

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    }

    /// A move that did not happen, with something turned up in the folder's place: it is
    /// not the move's, and stays; the old folder stays beside it, said with the name it is
    /// under, and the source is where it was.
    #[test]
    fn a_failed_move_deletes_nothing_in_the_folders_place() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        make_temp_file(&source, "new.txt", b"new");
        let target = make_temp_dir(tmp.path(), "target");
        make_temp_file(&target, "old.txt", b"old");

        let left_aside = Cleanup::default();
        let there = seen(&target);
        let result = rename_over_with(
            &source,
            &target,
            Some(&there),
            false,
            &left_aside,
            &gfile::never(),
            |_, b, _| {
                std::fs::create_dir(b)?;
                std::fs::write(b.join("theirs.txt"), b"theirs")?;
                Err(std::io::Error::other("refused"))
            },
        );

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(source.join("new.txt")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(target.join("theirs.txt")).unwrap(), "theirs");
        let aside = entries(tmp.path())
            .into_iter()
            .find(|name| name.starts_with(".grustyfm-tmp-"))
            .expect("the old folder is gone");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(&aside).join("old.txt")).unwrap(),
            "old"
        );
        assert_eq!(left_aside.len(), 1, "{left_aside:?}");
        let said = left_aside.into_messages();
        assert!(said[0].contains(&aside), "{}", said[0]);
    }

    #[test]
    fn renaming_over_a_folder_leaves_no_temporary_directory_behind() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        let target = make_temp_dir(tmp.path(), "target");
        make_temp_file(&target, "old.txt", b"old");

        rename_over(&source, &target, Some(&seen(&target)), &Cleanup::default(), &gfile::never())
            .unwrap();

        assert_eq!(entries(tmp.path()), vec!["target"]);
    }

    /// The seam between the engine and the dialog: the calls the loop makes have to line
    /// up with what the plan measured, or the window counts one thing and the disk does
    /// another.
    #[test]
    fn a_copy_reports_every_file_and_every_byte() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        make_temp_file(&source, "a.txt", b"aaaa");
        make_temp_file(&source, "b.txt", b"bbbbbb");
        // An empty directory is part of the plan but not a file, so it must not be
        // counted as one.
        make_temp_dir(&source, "hollow");
        let dest = make_temp_dir(tmp.path(), "dest");

        let plan = crate::copy_plan::build_copy_plan(
            std::slice::from_ref(&source),
            &dest,
            SymlinkMode::Preserve,
            &gfile::never(),
        )
        .unwrap();
        let reporter = MultiFileProgressReporter::detached();

        let mut places = Places::over_everything(&plan, &dest);
        execute_copy_plan(&plan, &reporter, WriteMode::Cached, &mut places, &Cleanup::default())
            .unwrap();

        assert_eq!(reporter.file_count.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(reporter.files_done.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(reporter.get_copied(), plan.total_bytes);
        assert_eq!(plan.total_bytes, 10);
    }

    /// A file copied onto a folder of its name must never get that folder moved aside —
    /// moved aside, it was deleted once the file had arrived. Only a folder that a folder
    /// replaces is. Refused before anything is asked; here, an answer about it all the same.
    #[test]
    fn only_a_folder_a_folder_replaces_is_moved_aside() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        let file = make_temp_file(&source, "a", b"a file");
        let folder = make_temp_dir(&source, "d");
        let dest = make_temp_dir(tmp.path(), "dest");
        let kept = make_temp_dir(&dest, "a");
        make_temp_file(&kept, "precious.txt", b"keep");
        make_temp_file(&make_temp_dir(&dest, "d"), "old.txt", b"old");

        let sources = [file, folder];
        let ran = copy_by(&sources, &dest, &replace(&sources, &dest));

        assert_eq!(ran.left(&dest), [("a".into(), Clash::FileOntoFolder)]);
        ran.result.unwrap();
        assert_eq!(std::fs::read(kept.join("precious.txt")).unwrap(), b"keep");
        assert!(entries(&dest.join("d")).is_empty(), "the folder was not replaced");
    }

    /// A folder of the plan where a link to a folder is: it is left out rather than
    /// poured into wherever the link leads — a merge into it overwrote what was there, far
    /// outside the folder copied into.
    #[cfg(unix)]
    #[test]
    fn a_folder_is_never_copied_through_a_link_in_its_place() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&source, "a.txt", b"copied");
        let elsewhere = make_temp_dir(tmp.path(), "elsewhere");
        make_temp_file(&elsewhere, "a.txt", b"elsewhere");
        let dest = make_temp_dir(tmp.path(), "dest");
        make_symlink(&elsewhere, &dest.join("tree"));

        // Answered "Merge" while a folder was there; the link has come to its place since.
        let answers = Answers {
            places: HashMap::from([(source.clone(), Standing::Merge)]),
            ..Answers::default()
        };
        let ran = copy_by(&[source], &dest, &answers);

        assert!(ran.left(&dest).contains(&("tree".into(), Clash::Changed)), "{:?}", ran.places);
        assert_eq!(std::fs::read(elsewhere.join("a.txt")).unwrap(), b"elsewhere");
    }
}
