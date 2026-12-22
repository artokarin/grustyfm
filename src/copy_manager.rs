// SPDX-License-Identifier: GPL-3.0-or-later

//! Carrying out a copy plan: the file loop, the directory and link creation, and the
//! wrapper that runs the whole thing off the main thread.
//!
//! What to copy is decided in [`crate::copy_plan`]; this module only does it.

use crate::copy_plan::{CopyItem, CopyPlan};
use crate::errors::{FmError, FmResult, IoContext};
use crate::gfile;
use crate::modes::{self, Carry};
use crate::progress_dialog::{MultiFileProgressReporter, Wait};
use gio::prelude::*;
use gtk::glib;
use std::io::Read;
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{debug, info, warn};

const BUFFER_SIZE: usize = 1024 * 1024; // 1MB read buffer

/// What `O_DIRECT` asks of every write: the buffer's address, the length and the file
/// offset all multiples of the device's logical block. 4096 covers both block sizes in
/// use (512 and 4096), and the 1 MB buffer is a multiple of it.
const DIRECT_ALIGN: usize = 4096;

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

/// A buffer whose start is aligned for `O_DIRECT`.
///
/// `Vec<u8>` promises an alignment of 1, so the vector is over-allocated by one block
/// and the aligned window inside it is what gets used.
pub(crate) struct AlignedBuffer {
    storage: Vec<u8>,
    offset: usize,
    len: usize,
}

impl AlignedBuffer {
    pub(crate) fn new(len: usize) -> Self {
        let storage = vec![0u8; len + DIRECT_ALIGN];
        let offset = storage.as_ptr().align_offset(DIRECT_ALIGN);
        Self { storage, offset, len }
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.storage[self.offset..self.offset + self.len]
    }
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

/// Distinguishes the temporary names of concurrent operations within one process.
static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The file a copy is writing, and what it takes to give it up cleanly.
///
/// A `g_file_replace` stream ([`gfile::replace`]), and what that does with a file already
/// at the destination is the backend's business — and exactly what is wanted here. Locally
/// the content goes to `.goutputstream-XXXXXX` beside it and replaces the old file only on
/// `close`, so a copy that is cancelled or fails leaves the previous version as it was, and
/// a link in the destination is replaced rather than written through. A *new* file is
/// written under its own name from the first byte, so on every way out other than success
/// it is deleted here.
///
/// There used to be a temporary file of our own and a `rename` at the end, over the FUSE
/// path gvfs publishes. That `rename` is `g_file_move` inside gvfsd-fuse, which mtp refuses
/// within one folder — every copy onto a phone failed with EIO — and which gphoto2 carries
/// out by downloading the file and uploading it again.
struct Destination {
    stream: Option<gio::FileOutputStream>,
    path: PathBuf,
    /// The file was made here (`g_file_create`): an abandoned copy is deleted rather than
    /// left behind. Nothing else is ever deleted.
    created: bool,
    /// The descriptor underneath, where the destination is a local file.
    fd: Option<RawFd>,
    /// Still under `O_DIRECT`, so every block must be a whole number of sectors.
    direct: bool,
    /// `O_DIRECT` was refused here: each block is followed by an `fdatasync` instead.
    sync_each_block: bool,
    /// Written past the cache, as asked ([`WriteMode::Direct`]): the end of the file waits
    /// for the disk too ([`Self::sync`]). Through the cache nothing is waited for.
    waits_for_the_disk: bool,
    /// Closed successfully; nothing is left for `Drop` to undo.
    finished: bool,
}

impl Destination {
    fn open(
        path: &Path,
        mode: WriteMode,
        fresh: bool,
        cancellable: Option<&gio::Cancellable>,
    ) -> FmResult<Self> {
        if fresh {
            return Self::open_new(path, mode, cancellable);
        }
        Self::open_after_looking(path, gfile::absent(path, cancellable), mode, cancellable)
    }

    /// [`Self::open`] in a place at the top nothing was in when it was asked about
    /// ([`Tops`]): made only as a new file, `g_file_create`, and never by `replace`. What has
    /// turned up there since fails with `AlreadyExists` and is left as it is — a copy waiting
    /// for its disk behind another one used to write over what that one had put there. A
    /// backend that cannot create at all is given `replace`, where a look finds nothing.
    fn open_new(
        path: &Path,
        mode: WriteMode,
        cancellable: Option<&gio::Cancellable>,
    ) -> FmResult<Self> {
        let context = || tr!("Creating {}", path.display());
        let (stream, created) = match gfile::create(path, cancellable) {
            Ok(stream) => (stream, true),
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                if !gfile::absent(path, cancellable) {
                    let there = std::io::Error::new(std::io::ErrorKind::AlreadyExists, error);
                    return Err(FmError::io(there, context()));
                }
                (gfile::replace(path, cancellable).io_ctx(context)?, false)
            }
            Err(error) => return Err(FmError::io(error, context())),
        };
        Self::opened(path, stream, created, mode)
    }

    /// [`Self::open`], once looking at `path` has answered whether nothing is there —
    /// handed in, so that a test can have it answer wrongly, as a race does.
    ///
    /// Whether the file is new — and so deleted, should the copy not complete — is the
    /// backend's word, never a guess. It used to be a separate `exists()`, which took a look
    /// that failed (a server timing out, a `stat` refused) for nothing there: the file there
    /// was then written over and, when the copy failed, deleted. Now a file is made with
    /// `g_file_create`, which refuses a name already taken, and only one made so is ever
    /// deleted. Asked only where the look found nothing: there `replace` would make a new
    /// file all the same, so a backend whose `create` checked nothing would change nothing.
    fn open_after_looking(
        path: &Path,
        absent: bool,
        mode: WriteMode,
        cancellable: Option<&gio::Cancellable>,
    ) -> FmResult<Self> {
        let replace =
            || gfile::replace(path, cancellable).io_ctx(|| tr!("Creating {}", path.display()));
        let (stream, created) = if absent {
            match gfile::create(path, cancellable) {
                Ok(stream) => (stream, true),
                // Something arrived after the look, in a place a merge or an answer lets the
                // copy go over — another program's: replaced as any file there is, and
                // never deleted. A backend that cannot create but can replace is given the
                // same answer. A place nobody answered about is `open_new`'s.
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::Unsupported
                    ) =>
                {
                    (replace()?, false)
                }
                Err(error) => return Err(FmError::io(error, tr!("Creating {}", path.display()))),
            }
        } else {
            (replace()?, false)
        };
        Self::opened(path, stream, created, mode)
    }

    /// The destination around a stream just opened at `path`: `O_DIRECT` set where `mode`
    /// asks for it.
    fn opened(
        path: &Path,
        stream: gio::FileOutputStream,
        created: bool,
        mode: WriteMode,
    ) -> FmResult<Self> {
        let fd = stream
            .dynamic_cast_ref::<gio_unix::FileDescriptorBased>()
            .map(|based| based.as_raw_fd());

        let mut destination = Self {
            stream: Some(stream),
            path: path.to_path_buf(),
            created,
            fd,
            direct: false,
            sync_each_block: false,
            waits_for_the_disk: mode == WriteMode::Direct && fd.is_some(),
            finished: false,
        };

        if let (WriteMode::Direct, Some(fd)) = (mode, fd) {
            match set_direct(fd, true) {
                Ok(()) => destination.direct = true,
                Err(error) if error.raw_os_error() == Some(libc::EINVAL) => {
                    debug!(path = %path.display(), "O_DIRECT refused here; syncing every block instead");
                    destination.sync_each_block = true;
                }
                // `destination` is dropped on the way out, which removes what was created.
                Err(error) => return Err(FmError::io(error, tr!("Creating {}", path.display()))),
            }
        }

        Ok(destination)
    }

    /// Writes one block, leaving `O_DIRECT` first if the block is not a whole number of
    /// sectors. That happens once, for the tail of the file — `read_full` sees to it — and
    /// the descriptor stays buffered afterwards, which costs nothing: there is nothing after.
    fn write_block(
        &mut self,
        block: &[u8],
        cancellable: Option<&gio::Cancellable>,
    ) -> std::io::Result<()> {
        if self.direct && !block.len().is_multiple_of(DIRECT_ALIGN) {
            if let Some(fd) = self.fd {
                set_direct(fd, false)?;
            }
            self.direct = false;
        }

        let stream = self.stream.as_ref().expect("the stream is taken only by close");
        match stream.write_all(block, cancellable) {
            Ok((_, None)) => {}
            Ok((_, Some(error))) | Err(error) => return Err(gfile::to_io(error)),
        }

        if let (true, Some(fd)) = (self.sync_each_block, self.fd) {
            // SAFETY: a descriptor the stream owns and keeps open until close.
            if unsafe { libc::fdatasync(fd) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Waits until everything written has reached the disk — for a copy written past the
    /// cache only ([`Self::waits_for_the_disk`]): its last short block went through the
    /// cache ([`Self::write_block`]), and the file's size and its place in the folder are
    /// written by no `O_DIRECT`.
    ///
    /// Through the cache a copy waits for no disk, as `cp` and Nautilus wait for none: an
    /// `fsync` at the end of every file made a thousand small files onto a USB stick take
    /// many times as long as theirs. A file replaced is safe all the same — `g_file_replace`
    /// syncs the new content itself before its rename over the old (strace, GLib 2.88; a
    /// file it creates it does not). A gvfs stream has no descriptor; its backend decides
    /// when data is written, and `close` is where it finishes.
    fn sync(&self) -> std::io::Result<()> {
        match self.fd {
            // SAFETY: as in write_block.
            Some(fd) if unsafe { libc::fsync(fd) } != 0 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Completes the file. Locally that is the rename of the temporary file over the old
    /// one; on a camera it is the whole upload (gphoto2 buffers everything until here).
    fn close(&mut self, cancellable: Option<&gio::Cancellable>) -> std::io::Result<()> {
        let stream = self.stream.take().expect("close runs once");
        stream.close(cancellable).map_err(gfile::to_io)?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for Destination {
    /// Every way out other than a successful `close`.
    ///
    /// The stream is closed with a cancelled `Cancellable` rather than dropped: its
    /// finalizer would close it *normally*, completing the replacement with whatever had
    /// been written so far. Closed cancelled, GIO discards the temporary file and the old
    /// content stays (checked on a local file).
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if let Some(stream) = self.stream.take() {
            let cancelled = gio::Cancellable::new();
            cancelled.cancel();
            let _ = stream.close(Some(&cancelled));
        }
        if self.created
            && let Err(error) = gfile::delete(&self.path, None)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            warn!(
                path = %self.path.display(),
                %error,
                "Failed to remove the incomplete copy"
            );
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

/// A name nothing else holds, in the destination's own directory.
///
/// Used for what has to be put aside and possibly put back — a directory being replaced,
/// a link being swapped — so it never leaves the folder: a rename within one folder is the
/// one rename every backend performs properly ([`gfile::rename_to`]).
fn temp_path_beside(target: &Path) -> PathBuf {
    let parent = target.parent().unwrap_or(Path::new("."));
    let counter = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    parent.join(format!(".grustyfm-tmp-{}-{}", std::process::id(), counter))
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
    cancellable: Option<&gio::Cancellable>,
) -> FmResult<()> {
    let fresh = false;
    copy_file(
        source_path,
        target_path,
        buffer,
        is_cancelled,
        on_bytes_copied,
        on_wait,
        mode,
        carry,
        fresh,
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
}

/// Copies one file block by block, checking for cancellation and reporting progress.
/// `is_cancelled` reads the cancellation flag.
/// `on_bytes_copied` is called after every block is written.
/// `carry` says what of the source's permissions the copy is given.
/// `fresh`: nothing was at `target_path` when it was asked about, so nothing there may be
/// written over ([`Tops`]); what is there fails the file with `AlreadyExists`.
/// `cancellable` goes to every GIO call, so a cancellation interrupts the call in flight.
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
    fresh: bool,
    cancellable: Option<&gio::Cancellable>,
) -> FmResult<Written> {
    // Copying a file onto itself is refused outright. Objects are compared rather than
    // paths: both a symbolic link and a hard link produce the same collision.
    if crate::utils::is_same_file(source_path, target_path) {
        return Err(FmError::SameFile(source_path.to_path_buf()));
    }

    // Followed, as opening the file follows: a link copied as a file takes the mode of
    // what it points at.
    let source_info = gfile::query(source_path, true, cancellable)
        .io_ctx(|| tr!("Metadata of {}", source_path.display()))?;
    let mut reader = gfile::read(source_path, cancellable)
        .io_ctx(|| tr!("Opening {}", source_path.display()))?;

    let mut destination = Destination::open(target_path, mode, fresh, cancellable)?;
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
        let bytes_read = bytes_read.io_ctx(|| tr!("Reading {}", source_path.display()))?;
        if bytes_read == 0 {
            break;
        }

        // Blocks, rather than returns at once, when the kernel's cache of unwritten pages
        // is full: from then on the copy runs at the pace of the disk, not of memory.
        on_wait(Some(Wait::Writing));
        let written = destination.write_block(&buffer[..bytes_read], cancellable);
        on_wait(None);
        written.io_ctx(|| tr!("Writing {}", target_path.display()))?;
        on_bytes_copied(bytes_read as u64);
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
        synced.io_ctx(|| tr!("Flushing the buffer of {}", target_path.display()))?;
    }

    // A wait of the kind the window calls flushing: the camera's upload happens here.
    on_wait(Some(Wait::Flushing));
    let closed = destination.close(cancellable);
    on_wait(None);
    closed.io_ctx(|| tr!("Writing {}", target_path.display()))?;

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

    Ok(Written { modified: source_info.modified, created: destination.created })
}

/// Whether the copy at `target` has the owner and the group of the source `source` was
/// read from — asked only where the answer decides anything: a move of something
/// set-user-id, set-group-id or sticky.
fn same_owner(source: &gfile::Info, target: &Path, cancellable: Option<&gio::Cancellable>) -> bool {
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
        cancellable: Option<&gio::Cancellable>,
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
    fn carry_to_link(target: &Path, modified: Option<gfile::Modified>) {
        let Some(modified) = Self::known(modified) else {
            return;
        };
        match gfile::set_link_modified(target, modified) {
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

/// The places at the top of the folder a copy goes into: which of them were free when the
/// user was asked about them, what turned up in those all the same, and which the copy did.
///
/// Nobody answered what to do with anything in a free place, so nothing there is written
/// over: each is made only as new — `g_file_create`, `g_file_make_directory`, a link made
/// without one swapped in. What has turned up in one by the time the copy comes to it is
/// left as it is, with everything the plan puts under it, and named at the end
/// ([`crate::merge::Clash::Arrived`]). The question is asked once, before the copy starts;
/// a copy that waited for its disk behind another one wrote over what that one had put
/// there — a move from a second camera card over the first card's photos, which the first
/// move had already taken off it.
///
/// What was done is what the journal keeps of the copy: a copy stopped halfway used to be
/// journalled with everything the plan held at the top, done or not, and undoing it failed
/// on what was never there.
#[derive(Debug, Default)]
pub struct Tops {
    /// The folder copied into; `None` where nothing done is asked about.
    folder: Option<PathBuf>,
    /// The free places, as the plan names them.
    pub free: std::collections::HashSet<PathBuf>,
    /// Those in which something had turned up: left out, with what is under them.
    pub arrived: Vec<PathBuf>,
    /// The places the copy did, in the plan's order: a file written, a link made, a folder
    /// made or poured into, whatever became of what is under it.
    pub done: Vec<PathBuf>,
    /// The files a move wrote over what was there, not given their source's date yet: that is
    /// done once the source has been seen to be what it was, just before it is deleted.
    ///
    /// One file can be reached by two ways that nothing tells apart — a share mounted under
    /// `/mnt` and open through gvfs as well — and moved onto itself. What shows it then is that
    /// writing the copy changed the source's own date, and dating the copy would put it back:
    /// the source would pass for untouched and be deleted, the only one there is. A file the
    /// move made where nothing was cannot be its own source, and is dated at once.
    pub undated: std::collections::HashSet<PathBuf>,
}

impl Tops {
    /// The places the plan's items at the top of `folder` go to, those of `sources` free.
    pub fn of(plan: &CopyPlan, folder: &Path, sources: &[PathBuf]) -> Self {
        let free = plan
            .items
            .iter()
            .filter(|item| item.target().parent() == Some(folder))
            .filter(|item| sources.iter().any(|source| source == item.source()))
            .map(|item| item.target().to_path_buf())
            .collect();
        Tops { folder: Some(folder.to_path_buf()), free, ..Tops::default() }
    }

    /// Whether `target` is left out with a place something turned up in.
    fn left_out(&self, target: &Path) -> bool {
        self.arrived.iter().any(|place| target.starts_with(place))
    }

    /// Notes `target` done, if it is a place at the top.
    fn did(&mut self, target: &Path) {
        if self.folder.is_some() && target.parent() == self.folder.as_deref() {
            self.done.push(target.to_path_buf());
        }
    }
}

/// Carries out everything the plan names, reporting progress as it goes.
///
/// The plan lists directories before their contents, so the items are simply followed
/// front to back. The permissions and the dates of the directories are the one thing that
/// cannot be done in that pass: a directory copied as `0555` would refuse to accept its own
/// contents, and accepting them would change its date, so both are given afterwards, deepest
/// first.
///
/// A copy, F5's: the permissions are given as `cp` gives them ([`Carry::Copy`]).
pub fn execute_copy_plan(
    plan: &CopyPlan,
    reporter: &MultiFileProgressReporter,
    mode: WriteMode,
    tops: &mut Tops,
) -> FmResult<()> {
    reporter.set_total(plan.total_bytes, plan.file_count());
    execute_copy_items(plan, reporter, mode, Carry::Copy, tops)
}

/// Carries out a plan that is one part of a larger operation — a move of several items,
/// whose total the reporter already holds: replacing the folders `replace_dirs` names as
/// [`copy_async`] does, and leaving the total alone. What replacing them could not put
/// back or clear away is said in `left_aside`. The permissions are kept as `mv` keeps
/// them ([`Carry::Move`]).
pub fn execute_copy_part(
    plan: &CopyPlan,
    replace_dirs: &[PathBuf],
    reporter: &MultiFileProgressReporter,
    mode: WriteMode,
    left_aside: &mut Vec<String>,
    tops: &mut Tops,
) -> FmResult<()> {
    DisplacedDirs::displace(&displaceable(plan, replace_dirs), left_aside).and_then(|displaced| {
        let result = execute_copy_items(plan, reporter, mode, Carry::Move, tops);
        if result.is_ok() {
            displaced.commit();
        }
        // Otherwise Drop puts the old directories back.
        result
    })
}

fn execute_copy_items(
    plan: &CopyPlan,
    reporter: &MultiFileProgressReporter,
    mode: WriteMode,
    carry: Carry,
    tops: &mut Tops,
) -> FmResult<()> {
    let cancellable = Some(&reporter.cancellable);
    // The folders this copy made, as against those it merged into: only these are given
    // the source's permissions.
    let mut made = std::collections::HashSet::new();
    let dates = Dates::default();

    // Aligned whatever the mode: it costs one extra page, and it keeps a single buffer
    // for both.
    let mut buffer = AlignedBuffer::new(BUFFER_SIZE);
    let buffer = buffer.as_mut_slice();

    for item in &plan.items {
        if reporter.checkpoint() {
            return Err(FmError::Cancelled);
        }
        if tops.left_out(item.target()) {
            continue;
        }
        let free = tops.free.contains(item.target());

        let done = match item {
            CopyItem::Directory { target, .. } if free => {
                let made_here = gfile::make_dir(target, cancellable);
                if made_here.is_ok() {
                    made.insert(target.as_path());
                }
                made_here.io_ctx(|| tr!("Creating the directory {}", target.display()))
            }
            CopyItem::Directory { target, .. } => {
                if make_directory(target, cancellable)? {
                    made.insert(target.as_path());
                }
                Ok(())
            }
            CopyItem::Symlink { target, link_target, modified, .. } => {
                let made_here = if free {
                    gfile::make_symlink(target, link_target, cancellable)
                        .io_ctx(|| tr!("Creating the symbolic link {}", target.display()))
                } else {
                    create_symlink(link_target, target, cancellable)
                };
                made_here.map(|()| Dates::carry_to_link(target, *modified))
            }
            CopyItem::File { source, target, display_name, size, .. } => {
                // The size comes straight off the plan, which measured it during the one
                // walk. It used to be announced by a pass over every item before the
                // loop, into a counter per file held in a map.
                reporter.begin_file(display_name, *size);
                let result = copy_file(
                    source,
                    target,
                    buffer,
                    || reporter.checkpoint(),
                    |bytes| reporter.add_copied(bytes),
                    |wait| reporter.set_waiting(wait),
                    mode,
                    carry,
                    free,
                    cancellable,
                );
                // The file counts as dealt with whatever the outcome, so the dialog
                // does not leave it spinning.
                reporter.complete_current_file();
                result.map(|written| {
                    if carry == Carry::Move && !written.created {
                        tops.undated.insert(target.clone());
                    } else {
                        dates.carry(target, written.modified, cancellable);
                    }
                })
            }
        };
        match done {
            Ok(()) => tops.did(item.target()),
            // Something turned up in a free place: left as it is ([`Tops`]).
            Err(error) if free && error.is_already_there() => {
                info!(path = %item.target().display(), "Something turned up where the copy was to go; left as it is");
                tops.arrived.push(item.target().to_path_buf());
            }
            Err(error) => return Err(error),
        }
    }

    finish_directories(plan, &made, carry, &dates, cancellable)
}

/// Makes a directory of the plan — or takes the one already there, a real one only — and
/// says whether it made it. A link where a directory of the plan goes is never walked
/// into: merged into, a link to a folder poured the copy into wherever it led, far outside
/// the folder copied into. A merge leaves such a place out beforehand
/// ([`crate::merge::settle`]); this holds for anything that turned up in between.
fn make_directory(target: &Path, cancellable: Option<&gio::Cancellable>) -> FmResult<bool> {
    let context = || tr!("Creating the directory {}", target.display());
    match gfile::query(target, false, cancellable) {
        Ok(info) if info.kind == gfile::Kind::Dir => Ok(false),
        Ok(_) => Err(FmError::io(
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                tr!("a file or a link is in its place"),
            ),
            context(),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            gfile::make_dir_all(target, cancellable).io_ctx(context).map(|()| true)
        }
        Err(error) => Err(error).io_ctx(context),
    }
}

/// Recreates a symbolic link, replacing whatever occupies the destination.
///
/// Making a link refuses an existing name, so where something is already there the link
/// is made under a temporary name and moved over it — which also means an existing link
/// is swapped as a whole rather than followed. Where the backend has no links at all
/// (WebDAV, mtp) this fails, and says so.
fn create_symlink(
    link_target: &Path,
    target: &Path,
    cancellable: Option<&gio::Cancellable>,
) -> FmResult<()> {
    let context = || tr!("Creating the symbolic link {}", target.display());

    if !gfile::exists(target) {
        return gfile::make_symlink(target, link_target, cancellable).io_ctx(context);
    }

    let temp = temp_path_beside(target);
    gfile::make_symlink(&temp, link_target, cancellable).io_ctx(context)?;
    if let Err(error) = gfile::move_to(&temp, target, cancellable) {
        let _ = gfile::delete(&temp, None);
        return Err(error).io_ctx(context);
    }
    Ok(())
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
/// files in [`copy_file_buffered`]: the directories are there, and a destination that
/// keeps no permissions of its own has not failed at anything.
fn finish_directories(
    plan: &CopyPlan,
    made: &std::collections::HashSet<&Path>,
    carry: Carry,
    dates: &Dates,
    cancellable: Option<&gio::Cancellable>,
) -> FmResult<()> {
    for item in plan.items.iter().rev() {
        let CopyItem::Directory { source, target } = item else {
            continue;
        };
        if !made.contains(target.as_path()) {
            continue;
        }
        let info = gfile::query(source, true, cancellable)
            .io_ctx(|| tr!("Metadata of {}", source.display()))?;
        apply_directory_mode(&info, target, carry, cancellable);
        dates.carry(target, info.modified, cancellable);
    }
    Ok(())
}

/// Gives the directory at `target`, a copy of the one `source` tells of, its permissions: one
/// of the steps of [`finish_directories`], which says what they are.
fn apply_directory_mode(
    source: &gfile::Info,
    target: &Path,
    carry: Carry,
    cancellable: Option<&gio::Cancellable>,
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

/// Of `dirs`, the ones the plan puts a directory in place of. Only a folder that a folder
/// takes the place of is ever moved aside — and deleted once the copy is done. A folder that
/// reached the list some other way stays where it is, and the copy fails on it rather than
/// deleting it: a file copied onto a folder of its name used to take the whole folder away.
fn displaceable(plan: &CopyPlan, dirs: &[PathBuf]) -> Vec<PathBuf> {
    dirs.iter()
        .filter(|dir| {
            plan.items
                .iter()
                .any(|item| matches!(item, CopyItem::Directory { target, .. } if target == *dir))
        })
        .cloned()
        .collect()
}

/// Directories moved out of the way so a copy can take their place.
///
/// "Replace" for a folder cannot simply delete it first. The copy that follows may be
/// cancelled or fail halfway, and the user would be left with neither the old folder
/// nor a complete new one — the very thing [`Destination`] prevents for a single file.
/// So the old folder is renamed aside, and only once the copy has succeeded is it thrown
/// away; anything else puts it back. Both renames stay within the folder
/// ([`gfile::rename_to`]), which is what lets this work on a phone too.
///
/// What it cannot do — put a folder back after a failure, delete the old one after
/// success — goes into `left_aside`, the caller's to say: either way a folder is left
/// beside its place under a hidden name, and only the user can see to it. It used to go to
/// the log alone. `Drop` says it too, so an early return loses nothing.
struct DisplacedDirs<'a> {
    moved: Vec<(PathBuf, PathBuf)>, // (aside, original)
    left_aside: &'a mut Vec<String>,
    in_its_place: InItsPlace,
}

/// What stands in a displaced folder's place when it is put back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InItsPlace {
    /// What the interrupted copy made, incomplete by definition: taken away.
    Unfinished,
    /// Nothing a move made: one that failed made nothing — `NO_FALLBACK_FOR_MOVE`, it moves
    /// whole or not at all — so what stands there is somebody else's, or the source itself,
    /// moved by a backend that said it failed. Left where it is, and the old folder beside
    /// it. It used to be deleted as an unfinished copy, the moved source with it.
    NotOurs,
}

impl<'a> DisplacedDirs<'a> {
    /// Renames each directory aside, for a copy. On the first failure everything already
    /// moved is put back, so the destination is never left half-dismantled.
    fn displace(targets: &[PathBuf], left_aside: &'a mut Vec<String>) -> FmResult<Self> {
        Self::displace_with(targets, left_aside, InItsPlace::Unfinished, |target, aside| {
            gfile::rename_to(target, aside, None)
        })
    }

    /// [`Self::displace`], for a move: putting back deletes nothing ([`InItsPlace::NotOurs`]).
    fn displace_for_a_move(targets: &[PathBuf], left_aside: &'a mut Vec<String>) -> FmResult<Self> {
        Self::displace_with(targets, left_aside, InItsPlace::NotOurs, |target, aside| {
            gfile::rename_to(target, aside, None)
        })
    }

    /// [`Self::displace`], each directory renamed by `rename`.
    ///
    /// A rename that reports a failure is believed only once the disk agrees. One that had
    /// happened all the same — every rename in an administrator's place did, while
    /// [`gfile::rename_in_place`] asked for a path GIO had none of — left the folder hidden
    /// under its aside name, and nothing put it back: it was in no list. So a folder gone
    /// from its place and found under the aside name is put back with the rest. With the
    /// folder still in its place nothing is touched, whatever the aside name holds: the
    /// putting back deletes what stands in the folder's place first, and nothing is deleted
    /// on a guess.
    fn displace_with(
        targets: &[PathBuf],
        left_aside: &'a mut Vec<String>,
        in_its_place: InItsPlace,
        rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
    ) -> FmResult<Self> {
        let mut displaced = Self { moved: Vec::new(), left_aside, in_its_place };

        for target in targets {
            let aside = temp_path_beside(target);
            match rename(target, &aside) {
                Ok(()) => displaced.moved.push((aside, target.clone())),
                Err(error) => {
                    let moved_all_the_same = !gfile::exists(target) && gfile::exists(&aside);
                    // Gone since it was asked about — what to replace is decided before the
                    // questions, off what was looked at then: there is nothing to take aside.
                    if !moved_all_the_same && gfile::absent(target, None) {
                        warn!(path = %target.display(), "The folder to replace is gone already");
                        continue;
                    }
                    if moved_all_the_same {
                        warn!(
                            path = %target.display(),
                            %error,
                            "A folder was moved aside though the rename said it failed"
                        );
                        displaced.moved.push((aside, target.clone()));
                    }
                    displaced.restore();
                    return Err(FmError::io(
                        error,
                        tr!("Replacing the folder {}", target.display()),
                    ));
                }
            }
        }

        Ok(displaced)
    }

    /// The copy succeeded: the old directories are no longer needed. One that cannot be
    /// deleted stays beside the new one, and is said.
    fn commit(mut self) {
        for (aside, original) in std::mem::take(&mut self.moved) {
            if let Err(error) = gfile::delete_tree(&aside, None) {
                warn!(
                    path = %original.display(),
                    %error,
                    "Failed to remove the replaced folder"
                );
                self.left_aside.push(tr!(
                    "The old folder \"{}\" could not be deleted: it is beside the new one, under the name \"{}\" ({})",
                    original.display(),
                    name_of(&aside),
                    error
                ));
            }
        }
    }

    /// The copy or the move did not succeed: put the old directories back where they were.
    ///
    /// What the interrupted copy made stands in the folder's place, incomplete by
    /// definition. It is renamed out of the way first — an instant, as putting the old
    /// folder back is — and deleted last, since that can take a while: it used to be
    /// deleted first, and a window closed meanwhile left the old folder hidden. Where it
    /// cannot be renamed, it is deleted where it is, as before. What stands in the place
    /// after a move is not ours, and stays ([`InItsPlace::NotOurs`]).
    fn restore(&mut self) {
        for (aside, original) in std::mem::take(&mut self.moved) {
            if self.in_its_place == InItsPlace::NotOurs && gfile::exists(&original) {
                warn!(
                    path = %original.display(),
                    "Something stands where the replaced folder was; it is left beside it"
                );
                self.left_aside.push(tr!(
                    "The folder \"{}\" was not put back: something else is in its place now, and the old one is beside it, under the name \"{}\"",
                    original.display(),
                    name_of(&aside)
                ));
                continue;
            }
            let unfinished = if gfile::exists(&original) {
                let out_of_the_way = temp_path_beside(&original);
                match gfile::rename_to(&original, &out_of_the_way, None) {
                    Ok(()) => Some(out_of_the_way),
                    Err(_) => {
                        let _ = gfile::delete_tree(&original, None);
                        None
                    }
                }
            } else {
                None
            };
            if let Err(error) = gfile::rename_to(&aside, &original, None) {
                warn!(
                    path = %original.display(),
                    %error,
                    "Failed to restore the replaced folder after a failed copy"
                );
                self.left_aside.push(tr!(
                    "The folder \"{}\" could not be put back: the old one is beside it, under the name \"{}\" ({})",
                    original.display(),
                    name_of(&aside),
                    error
                ));
            }
            if let Some(unfinished) = unfinished
                && let Err(error) = gfile::delete_tree(&unfinished, None)
            {
                warn!(
                    path = %unfinished.display(),
                    %error,
                    "Failed to remove what a failed copy had written"
                );
                self.left_aside.push(tr!(
                    "The unfinished copy of \"{}\" could not be deleted: it is beside it, under the name \"{}\" ({})",
                    original.display(),
                    name_of(&unfinished),
                    error
                ));
            }
        }
    }
}

impl Drop for DisplacedDirs<'_> {
    fn drop(&mut self) {
        // Anything still moved aside means commit() was not reached — a failure, an early
        // return, a panic: it goes back.
        self.restore();
    }
}

/// The last component of a path, as it is shown: what a folder left beside its place is
/// called there.
fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Renames `source` onto `target`, first moving aside any directory named in `replace_dirs`.
///
/// The same-volume twin of [`copy_async`]'s `replace_dirs`, and it takes the same list for
/// the same reason. `rename` on its own cannot do this: it refuses a destination directory
/// that is not empty, which is why "Replace" on a folder used to end as "Nothing was
/// moved" and no reason at all. So the old directory is moved aside — not deleted — and
/// thrown away only once the source has really arrived; anything that goes wrong puts it
/// back, and the source is still where it was.
///
/// With an empty `replace_dirs` this is exactly [`gfile::move_to`], which is what an
/// ordinary move uses, so both paths go through one function.
///
/// A free function rather than an exported [`DisplacedDirs`]: that type is only correct if
/// `commit` is reached on exactly the successful path, and handing that contract to a
/// module full of continuations and thread guards invites getting it wrong. This hands out
/// the result instead. Runs on a worker thread — the renames are instant, but the
/// deletion that finally clears the displaced copy is not.
///
/// If the process dies between the displacement and the commit, the old folder survives as
/// a `.grustyfm-tmp-*` entry beside the destination. That is already true of every F5
/// replace, and it is the safe direction to fail in. What could not be put back or
/// cleared away while the process lived is said in `left_aside`.
///
/// **A move that says it failed is believed only once the disk agrees**, as a rename aside
/// is ([`DisplacedDirs::displace_with`]): with the source gone and something in a place
/// that was empty before it — free, or its folder taken aside — the move happened, and is
/// done with as one. Putting the old folder back used to delete what stood there as an
/// unfinished copy, and that was the source, moved. A file put over a file is not judged
/// so: the file there before is no sign of anything.
pub(crate) fn rename_over(
    source: &Path,
    target: &Path,
    replace_dirs: &[PathBuf],
    left_aside: &mut Vec<String>,
    overwrite: bool,
) -> FmResult<()> {
    rename_over_with(source, target, replace_dirs, left_aside, overwrite, |source, target| {
        if overwrite {
            gfile::move_to(source, target, None)
        } else {
            gfile::move_new(source, target, None)
        }
    })
}

/// [`rename_over`], the source moved onto the target by `move_`.
fn rename_over_with(
    source: &Path,
    target: &Path,
    replace_dirs: &[PathBuf],
    left_aside: &mut Vec<String>,
    overwrite: bool,
    move_: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> FmResult<()> {
    let displaced = DisplacedDirs::displace_for_a_move(replace_dirs, left_aside)?;

    // On the `?` path `displaced` is dropped without `commit`, and its `Drop` puts the
    // old directory back — or leaves it beside what stands in its place. Without
    // `overwrite` — nobody answered about anything at `target` — what is there fails the
    // move with `AlreadyExists` ([`Tops`]).
    let moved = move_(source, target);
    if let Err(error) = &moved {
        let place_was_empty = !overwrite || replace_dirs.iter().any(|dir| dir == target);
        if place_was_empty && gfile::absent(source, None) && gfile::exists(target) {
            warn!(
                source = %source.display(),
                target = %target.display(),
                %error,
                "A move happened though the backend said it failed"
            );
            displaced.commit();
            return Ok(());
        }
    }
    moved.io_ctx(|| tr!("Moving {} to {}", source.display(), target.display()))?;

    displaced.commit();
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
    /// halfway, only that: what the journal keeps of it ([`Tops::done`]).
    pub done: Vec<PathBuf>,
    /// Of that, what it made where nothing stood before it, and was there at the end, with
    /// what it was like then ([`crate::fingerprint`]; `None` where that could not be
    /// told): what undoing it may take away, while it is still so. Not what it replaced or
    /// poured into — that would go with it.
    pub created: Vec<(PathBuf, Option<u64>)>,
    /// Files a merge found already there and left as they were, by the answer given.
    pub kept: Vec<PathBuf>,
    /// What a merge could not do: a folder where a file is, and the like.
    pub mismatches: Vec<crate::merge::Mismatch>,
    /// What replacing a folder left beside its place under a hidden name: the old folder,
    /// not put back after a failure or not deleted after success. Said to the user.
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
/// through a `ThreadGuard`.
///
/// There used to be a third hop through the main thread in the middle, whose only job was
/// to build a widget row per file and *then* take the reporter, because the reporter
/// snapshotted those rows' counters. The dialog no longer holds a row per file, so the
/// reporter is a handful of `Arc`s that can be taken at any moment and simply handed in
/// here. It carries the file count to the window the same way it carries the byte total.
///
/// `rename` names the copy of a single source, see
/// [`crate::copy_plan::build_copy_plan_named`]. `existing_files` is the answer about the
/// files a folder poured into has already ([`crate::merge::settle`]).
#[allow(clippy::too_many_arguments)]
pub fn copy_async<C>(
    sources: Vec<PathBuf>,
    target_dir: PathBuf,
    rename: Option<std::ffi::OsString>,
    symlink_mode: crate::copy_plan::SymlinkMode,
    replace_dirs: Vec<PathBuf>,
    free_sources: Vec<PathBuf>,
    write_mode: WriteMode,
    existing_files: crate::merge::ExistingFiles,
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
            Some(&reporter.cancellable),
        ) {
            Ok(plan) => plan,
            Err(error) => {
                glib::idle_add_once(move || on_complete(CopyOutcome::failed(error)));
                return;
            }
        };

        // Asked before anything is displaced: a folder being replaced is moved aside first,
        // and would then look like nothing stood there. Only where the backend answers that
        // nothing is there: a look that failed made a folder there look new, so a merge
        // into it kept nothing of what the answer about it said to keep, and undoing the
        // copy took the folder away.
        let created: Vec<PathBuf> = plan
            .items
            .iter()
            .map(CopyItem::target)
            .filter(|target| target.parent() == Some(target_dir.as_path()))
            .filter(|target| crate::gfile::absent(target, Some(&reporter.cancellable)))
            .map(Path::to_path_buf)
            .collect();
        let replace_dirs = displaceable(&plan, &replace_dirs);
        let mut tops = Tops::of(&plan, &target_dir, &free_sources);

        // The folders poured into: a folder of the plan at the top whose place was taken
        // already, by a folder that is not to be replaced — and was taken when the user was
        // asked: one that has turned up since in a free place is no folder anyone agreed
        // to merge into, and is left as it is ([`Tops`]). What is in them already is
        // settled by the answer about it before anything is copied.
        let merged: Vec<PathBuf> = plan
            .items
            .iter()
            .filter_map(|item| match item {
                CopyItem::Directory { target, .. }
                    if target.parent() == Some(target_dir.as_path())
                        && !created.contains(target)
                        && !replace_dirs.contains(target)
                        && !tops.free.contains(target) =>
                {
                    Some(target.clone())
                }
                _ => None,
            })
            .collect();
        let settled = match crate::merge::settle(
            plan,
            &merged,
            existing_files,
            Some(&reporter.cancellable),
        ) {
            Ok(settled) => settled,
            Err(error) => {
                glib::idle_add_once(move || on_complete(CopyOutcome::failed(error)));
                return;
            }
        };

        let mut left_aside = Vec::new();
        let result =
            DisplacedDirs::displace(&replace_dirs, &mut left_aside).and_then(|displaced| {
                let result = execute_copy_plan(&settled.plan, &reporter, write_mode, &mut tops);
                if result.is_ok() {
                    displaced.commit();
                }
                // Otherwise Drop puts the old directories back.
                result
            });

        // What turned up in a free place is not the copy's: undoing the copy must not take
        // it away, nor its checksums be compared with the source's. And what the copy did
        // not come to, or took away itself — a file left half-written by a stop — is not
        // there to be taken away either.
        let created = made_by(created, &tops.done);
        let mut plan = settled.plan;
        plan.items.retain(|item| !tops.left_out(item.target()));
        let mut mismatches = settled.mismatches;
        mismatches.extend(
            tops.arrived.into_iter().map(|target| crate::merge::Mismatch {
                target,
                clash: crate::merge::Clash::Arrived,
            }),
        );

        glib::idle_add_once(move || {
            on_complete(CopyOutcome {
                plan,
                result,
                done: tops.done,
                created,
                kept: settled.kept,
                mismatches,
                left_aside,
            });
        });
    });
}

/// Of the places that were empty at the start, those the copy did, each with what it is
/// like now that the copy is over ([`crate::fingerprint`]); one no longer there is left out.
///
/// Looked at with no `Cancellable`: a copy that was stopped still made what it made, and
/// undoing it needs to know what that was like.
fn made_by(empty: Vec<PathBuf>, done: &[PathBuf]) -> Vec<(PathBuf, Option<u64>)> {
    empty
        .into_iter()
        .filter(|target| done.contains(target))
        .filter_map(|target| match crate::fingerprint::of(&target, None) {
            Ok(print) => Some((target, Some(print.value))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                warn!(path = %target.display(), %error, "What the copy made could not be looked at; undoing it will ask");
                Some((target, None))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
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
            Some(&cancellable),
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
            None,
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
            None,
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
            None,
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
            None,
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
            None,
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
            None,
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
            None,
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

    /// A file that turned up after the look — another program's, or one a look that failed
    /// could not see — is no file the copy made, and an abandoned copy must not delete it.
    #[test]
    fn a_file_the_look_missed_is_not_deleted_with_an_abandoned_copy() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dst = make_temp_file(tmp.path(), "dst.bin", b"somebody else's");

        {
            let mut destination =
                Destination::open_after_looking(&dst, true, WriteMode::Cached, None).unwrap();
            destination.write_block(&[7u8; 100], None).unwrap();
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
            let mut destination = Destination::open(&dst, WriteMode::Cached, false, None).unwrap();
            destination.write_block(&[7u8; 100], None).unwrap();
        }

        assert!(entries(tmp.path()).is_empty(), "the half-written copy stayed");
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
            None,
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
                None,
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
            None,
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
            None,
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
                None,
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
                None,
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
            None,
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
        let plan = crate::copy_plan::build_copy_plan(sources, target_dir, mode, None)?;
        execute_copy_plan(
            &plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Tops::default(),
        )
    }

    /// Builds a plan of `sources` into `target_dir`, every one of them going into a place
    /// that was free when it was asked about, and carries it out: what turned up meanwhile.
    fn copy_into_free_places(sources: &[PathBuf], target_dir: &Path) -> (FmResult<()>, Tops) {
        let plan =
            crate::copy_plan::build_copy_plan(sources, target_dir, SymlinkMode::Preserve, None)
                .unwrap();
        let mut tops = Tops::of(&plan, target_dir, sources);
        let result = execute_copy_plan(
            &plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut tops,
        );
        (result, tops)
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

        let (result, tops) = copy_into_free_places(&[a, b], &dst);

        result.unwrap();
        assert_eq!(tops.arrived, vec![dst.join("a.jpg")]);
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

        let (result, tops) = copy_into_free_places(std::slice::from_ref(&src), &dst);

        result.unwrap();
        assert_eq!(tops.arrived, vec![there.clone()]);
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

        let (result, tops) = copy_into_free_places(std::slice::from_ref(&link), &dst);

        result.unwrap();
        assert_eq!(tops.arrived, vec![dst.join("link")]);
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

        let (result, tops) = copy_into_free_places(&[folder, a, b], &dst);

        result.unwrap();
        assert_eq!(tops.done, vec![dst.join("folder"), dst.join("a.txt")]);
        assert_eq!(tops.arrived, vec![dst.join("b.txt")]);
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
        let plan =
            crate::copy_plan::build_copy_plan(&sources, &dst, SymlinkMode::Preserve, None).unwrap();
        // Gone between the plan and the copy: the copy fails on it.
        std::fs::remove_file(&b).unwrap();

        let mut tops = Tops::of(&plan, &dst, &sources);
        let result = execute_copy_plan(
            &plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut tops,
        );

        assert!(result.is_err());
        assert_eq!(tops.done, vec![dst.join("a.txt")]);
        // What the copy made and is there is noted with what it is like; what it did not
        // make, or made and took away again, is not.
        let made =
            made_by(vec![dst.join("a.txt"), dst.join("b.txt"), dst.join("c.txt")], &tops.done);
        let print = crate::fingerprint::of(&dst.join("a.txt"), None).unwrap();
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
        let plan =
            crate::copy_plan::build_copy_plan(&[tree], &dst, SymlinkMode::Preserve, None).unwrap();

        execute_copy_part(
            &plan,
            &[],
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Vec::new(),
            &mut Tops::default(),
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
    fn copy_or_move(sources: &[PathBuf], target_dir: &Path, carry: Carry) -> (CopyPlan, Tops) {
        let plan =
            crate::copy_plan::build_copy_plan(sources, target_dir, SymlinkMode::Preserve, None)
                .unwrap();
        let reporter = MultiFileProgressReporter::detached();
        let mut tops = Tops::default();
        match carry {
            Carry::Copy => execute_copy_plan(&plan, &reporter, WriteMode::Cached, &mut tops),
            Carry::Move => execute_copy_part(
                &plan,
                &[],
                &reporter,
                WriteMode::Cached,
                &mut Vec::new(),
                &mut tops,
            ),
        }
        .unwrap();
        (plan, tops)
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
            gfile::set_link_modified(&tree.join("link"), on).unwrap();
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
            None,
        )
        .unwrap();
        let settled = crate::merge::settle(
            back,
            std::slice::from_ref(&project),
            crate::merge::ExistingFiles::ReplaceOlder,
            None,
        )
        .unwrap();
        execute_copy_plan(
            &settled.plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Tops::default(),
        )
        .unwrap();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "yesterday");
        assert_eq!(settled.kept, [file]);
    }

    /// A move over a file leaves the copy's date for later: see [`Tops::undated`]. A copy has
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

            let (_, tops) = copy_or_move(&[over, fresh], &dst, carry);

            assert_eq!(tops.undated.contains(&dst.join("over.txt")), waits, "{carry:?}");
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

        let plan =
            crate::copy_plan::build_copy_plan(&[tree], &dst, SymlinkMode::Preserve, None).unwrap();
        std::fs::remove_dir(private.join("new")).unwrap();
        execute_copy_part(
            &plan,
            &[],
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Vec::new(),
            &mut Tops::default(),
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

    // === DisplacedDirs: replacing a folder without a window of loss ===

    #[test]
    fn displaced_directory_is_gone_while_the_copy_runs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"old");

        let mut left_aside = Vec::new();
        let displaced =
            DisplacedDirs::displace(std::slice::from_ref(&victim), &mut left_aside).unwrap();
        assert!(!victim.exists(), "the old folder is still in the way");

        displaced.commit();
        assert!(!victim.exists());
        assert!(entries(tmp.path()).is_empty());
        assert!(left_aside.is_empty());
    }

    /// A folder to replace that has gone since it was asked about is nothing to take
    /// aside — and no reason to stop: the one beside it still goes aside.
    #[test]
    fn a_folder_gone_since_the_question_is_passed_over() {
        let tmp = tempfile::TempDir::new().unwrap();
        let gone = tmp.path().join("gone");
        let victim = make_temp_dir(tmp.path(), "victim");

        let mut left_aside = Vec::new();
        let displaced = DisplacedDirs::displace(&[gone, victim.clone()], &mut left_aside).unwrap();
        assert!(!victim.exists(), "the folder after the gone one stayed in the way");
        displaced.commit();
        assert!(entries(tmp.path()).is_empty());
        assert!(left_aside.is_empty());
    }

    /// The whole point of moving it aside rather than deleting it: a copy that fails or
    /// is cancelled must leave the user's folder exactly as it was.
    #[test]
    fn displaced_directory_comes_back_when_the_copy_does_not_succeed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        let mut left_aside = Vec::new();
        {
            let _displaced =
                DisplacedDirs::displace(std::slice::from_ref(&victim), &mut left_aside).unwrap();
            // Dropped without commit — as on a cancellation or an error.
        }

        assert_eq!(std::fs::read_to_string(victim.join("old.txt")).unwrap(), "precious");
        assert!(left_aside.is_empty());
    }

    /// A half-written replacement is in the way when the old folder is restored; it is
    /// incomplete by definition and must not survive.
    #[test]
    fn restoring_clears_whatever_the_failed_copy_left() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        let mut left_aside = Vec::new();
        {
            let _displaced =
                DisplacedDirs::displace(std::slice::from_ref(&victim), &mut left_aside).unwrap();
            // The interrupted copy got as far as creating the directory and one file.
            std::fs::create_dir_all(&victim).unwrap();
            std::fs::write(victim.join("half.txt"), b"incomplete").unwrap();
        }

        assert_eq!(std::fs::read_to_string(victim.join("old.txt")).unwrap(), "precious");
        assert!(!victim.join("half.txt").exists(), "the half-written copy survived");
        // Moved out of the way before the old folder came back, then deleted: nothing of it
        // is left under a name of ours.
        assert_eq!(entries(tmp.path()), vec!["victim"]);
        assert!(left_aside.is_empty());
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

        let mut left_aside = Vec::new();
        {
            let _displaced =
                DisplacedDirs::displace(std::slice::from_ref(&victim), &mut left_aside).unwrap();
            // The interrupted copy made the folder again; then the folder above it stopped
            // taking changes.
            std::fs::create_dir(&victim).unwrap();
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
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
        assert!(left_aside[0].contains(&aside), "{}", left_aside[0]);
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

        let mut left_aside = Vec::new();
        DisplacedDirs::displace(std::slice::from_ref(&victim), &mut left_aside).unwrap().commit();

        let aside = entries(tmp.path()).into_iter().find(|name| name.starts_with(".grustyfm-tmp-"));
        // Write access back before the assertions, so the temporary folder can go.
        let locked = aside.as_ref().map_or(locked, |aside| tmp.path().join(aside).join("locked"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let aside = aside.expect("the old folder was deleted after all");
        assert_eq!(left_aside.len(), 1, "{left_aside:?}");
        assert!(left_aside[0].contains(&aside), "{}", left_aside[0]);
    }

    /// One failure part-way through must not leave the destination half-dismantled. The
    /// second folder is there and will not go aside — refused, as a folder of somebody
    /// else's would be.
    #[test]
    fn a_failed_displacement_puts_back_what_it_already_moved() {
        let tmp = tempfile::TempDir::new().unwrap();
        let first = make_temp_dir(tmp.path(), "first");
        make_temp_file(&first, "a.txt", b"a");
        let second = make_temp_dir(tmp.path(), "second");

        let mut left_aside = Vec::new();
        let result = DisplacedDirs::displace_with(
            &[first.clone(), second.clone()],
            &mut left_aside,
            InItsPlace::Unfinished,
            |target, aside| {
                if target == second {
                    Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                } else {
                    gfile::rename_to(target, aside, None)
                }
            },
        );

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(first.join("a.txt")).unwrap(), "a");
        assert!(second.is_dir());
    }

    /// A rename that reports a failure after it has happened — every rename in an
    /// administrator's place did — must not leave the folder hidden under its aside name.
    #[test]
    fn a_folder_moved_aside_by_a_rename_that_said_it_failed_is_put_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        let mut left_aside = Vec::new();
        let result = DisplacedDirs::displace_with(
            std::slice::from_ref(&victim),
            &mut left_aside,
            InItsPlace::Unfinished,
            |target, aside| {
                std::fs::rename(target, aside)?;
                Err(std::io::Error::other("the renamed file has no local path"))
            },
        );

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(victim.join("old.txt")).unwrap(), "precious");
        let names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["victim"], "the folder stayed hidden beside itself");
    }

    /// ...while one that failed with the folder still in its place leaves it there,
    /// whatever turned up under the aside name: putting back would delete the folder first.
    #[test]
    fn a_rename_that_failed_with_the_folder_still_in_place_touches_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        let mut left_aside = Vec::new();
        let result = DisplacedDirs::displace_with(
            std::slice::from_ref(&victim),
            &mut left_aside,
            InItsPlace::Unfinished,
            |_, aside| {
                std::fs::create_dir(aside)?;
                Err(std::io::Error::other("refused halfway"))
            },
        );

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
            crate::copy_plan::build_copy_plan(&[src], &dst, SymlinkMode::Preserve, None).unwrap();
        let err = execute_copy_plan(
            &plan,
            &MultiFileProgressReporter::detached_cancelled(),
            WriteMode::Cached,
            &mut Tops::default(),
        )
        .unwrap_err();

        assert!(err.is_cancelled());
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
        let remote = Path::new(&base).join("grustyfm-probe");
        assert!(!gfile::exists(&remote), "{} already exists", remote.display());
        crate::gfile::make_dir_all(&remote, None).unwrap();

        let local = tempfile::TempDir::new().unwrap();
        let source = local.path().join("probe.bin");
        let content: Vec<u8> = (0..8 * 1024 * 1024).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(&source, &content).unwrap();

        let copy = |what: &str| {
            let plan = crate::copy_plan::build_copy_plan(
                std::slice::from_ref(&source.to_path_buf()),
                &remote,
                SymlinkMode::Preserve,
                None,
            )
            .unwrap();
            let started = Instant::now();
            execute_copy_plan(
                &plan,
                &MultiFileProgressReporter::detached(),
                WriteMode::Cached,
                &mut Tops::default(),
            )
            .unwrap();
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
        crate::gfile::rename_in_place(&remote.join("probe.bin"), "renamed.bin", None).unwrap();
        println!("rename: {:?}", started.elapsed());
        assert!(gfile::exists(&remote.join("renamed.bin")));
        assert!(!gfile::exists(&remote.join("probe.bin")));

        // F2 by the name the listing gives, and back as undoing it goes: on Drive that name
        // is an id, which F2 leaves as it is, and the title goes back on the same path
        // (`way_back` in app/undo.rs).
        let listed = child_titled(&remote, "renamed.bin");
        crate::gfile::rename_in_place(&listed, "titled.bin", None).unwrap();
        let titled = child_titled(&remote, "titled.bin");
        println!(
            "F2 by the listed name: the path {}",
            if titled == listed { "stayed" } else { "changed" }
        );
        crate::gfile::rename_in_place(&titled, "renamed.bin", None).unwrap();
        child_titled(&remote, "renamed.bin");

        // F6 within the device: a native move into a subfolder, or the fallback. Under the
        // name the listing gives, as `transfer_look` names a move: on Drive that is the id,
        // and the title has to survive it.
        crate::gfile::make_dir_all(&remote.join("inner"), None).unwrap();
        let inner = child_titled(&remote, "inner");
        let file = child_titled(&remote, "renamed.bin");
        let started = Instant::now();
        match crate::gfile::move_to(&file, &inner.join(file.file_name().unwrap()), None) {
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
            let dated = gfile::query(path, false, None).unwrap().modified;
            if dated.is_some_and(|dated| dated.seconds == seconds) { "kept" } else { "not kept" }
        };
        let copy_tree = || {
            let plan = crate::copy_plan::build_copy_plan(
                std::slice::from_ref(&tree),
                &remote,
                SymlinkMode::Preserve,
                None,
            )
            .unwrap();
            execute_copy_plan(
                &plan,
                &MultiFileProgressReporter::detached(),
                WriteMode::Cached,
                &mut Tops::default(),
            )
            .unwrap();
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

        // "Replace" on that folder, the way `copy_async` does it: the old one aside, the
        // copy, then the old one gone. One "tree" must be left, and nothing beside it.
        let started = Instant::now();
        let mut left_aside = Vec::new();
        let displaced = DisplacedDirs::displace(&[remote.join("tree")], &mut left_aside).unwrap();
        copy_tree();
        displaced.commit();
        println!("replacing the folder: {:?}", started.elapsed());
        child_titled(&remote, "tree");
        let titles: Vec<String> = gfile::list_children(&remote, None)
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
            None,
        )
        .unwrap();
        execute_copy_plan(
            &plan,
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Tops::default(),
        )
        .unwrap();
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
        crate::gfile::delete_tree(&remote, None).unwrap();
        println!("recursive delete: {:?}", started.elapsed());
        assert!(!gfile::exists(&remote));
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
            gfile::list_children(dir, None)
                .unwrap()
                .entries
                .into_iter()
                .find(|child| title_of(child) == title)
                .map(|child| dir.join(&child.name))
        })
    }

    // === rename_over ===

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

        rename_over(&source, &target, std::slice::from_ref(&target), &mut Vec::new(), true)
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
        rename_over(&missing, &target, std::slice::from_ref(&target), &mut Vec::new(), true)
            .unwrap_err();

        assert!(target.is_dir(), "the replaced folder was not put back");
        assert_eq!(std::fs::read_to_string(target.join("precious.txt")).unwrap(), "precious");
    }

    #[test]
    fn renaming_with_nothing_to_replace_is_a_plain_rename() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_file(tmp.path(), "a.txt", b"data");
        let target = tmp.path().join("b.txt");

        rename_over(&source, &target, &[], &mut Vec::new(), false).unwrap();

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

        let error = rename_over(&source, &target, &[], &mut Vec::new(), false).unwrap_err();

        assert!(error.is_already_there(), "{error}");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "second");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "first");
    }

    /// A backend that moves and answers with an error: the move happened, and is a move —
    /// the old folder goes as after any, and nothing is put back over what arrived. It
    /// used to be deleted as an unfinished copy, and the old folder put back in its place.
    #[test]
    fn a_move_that_happened_though_it_said_it_failed_is_a_move() {
        let said_failed = |source: &Path, target: &Path| {
            std::fs::rename(source, target)?;
            Err(std::io::Error::other("the backend answered with an error"))
        };

        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        make_temp_file(&source, "new.txt", b"new");
        let target = make_temp_dir(tmp.path(), "target");
        make_temp_file(&target, "old.txt", b"old");
        let mut left_aside = Vec::new();
        let replace = std::slice::from_ref(&target);
        rename_over_with(&source, &target, replace, &mut left_aside, true, said_failed).unwrap();
        assert_eq!(std::fs::read_to_string(target.join("new.txt")).unwrap(), "new");
        assert_eq!(entries(tmp.path()), vec!["target"], "the old folder is still about");
        assert!(left_aside.is_empty(), "{left_aside:?}");

        // Into a free place, the same.
        let free = tmp.path().join("free");
        rename_over_with(&target, &free, &[], &mut left_aside, false, said_failed).unwrap();
        assert_eq!(std::fs::read_to_string(free.join("new.txt")).unwrap(), "new");
    }

    /// A file put over a file is not judged by the disk: the file there before is no sign
    /// that the move happened. It stays a failure, and nothing is deleted.
    #[test]
    fn a_file_over_a_file_that_said_it_failed_stays_a_failure() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_file(tmp.path(), "a.txt", b"new");
        let target = make_temp_file(tmp.path(), "b.txt", b"old");

        let result = rename_over_with(&source, &target, &[], &mut Vec::new(), true, |a, b| {
            std::fs::rename(a, b)?;
            Err(std::io::Error::other("the backend answered with an error"))
        });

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

        let mut left_aside = Vec::new();
        let replace = std::slice::from_ref(&target);
        let result = rename_over_with(&source, &target, replace, &mut left_aside, true, |_, b| {
            std::fs::create_dir(b)?;
            std::fs::write(b.join("theirs.txt"), b"theirs")?;
            Err(std::io::Error::other("refused"))
        });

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
        assert!(left_aside[0].contains(&aside), "{}", left_aside[0]);
    }

    #[test]
    fn renaming_over_a_folder_leaves_no_temporary_directory_behind() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        let target = make_temp_dir(tmp.path(), "target");
        make_temp_file(&target, "old.txt", b"old");

        rename_over(&source, &target, std::slice::from_ref(&target), &mut Vec::new(), true)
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
            None,
        )
        .unwrap();
        let reporter = MultiFileProgressReporter::detached();

        execute_copy_plan(&plan, &reporter, WriteMode::Cached, &mut Tops::default()).unwrap();

        assert_eq!(reporter.file_count.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(reporter.files_done.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(reporter.get_copied(), plan.total_bytes);
        assert_eq!(plan.total_bytes, 10);
    }

    /// A file copied onto a folder of its name must never get that folder moved aside —
    /// moved aside, it was deleted once the file had arrived. Only a folder that a folder
    /// replaces is.
    #[test]
    fn only_a_folder_a_folder_replaces_is_moved_aside() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        let file = make_temp_file(&source, "a", b"a file");
        let folder = make_temp_dir(&source, "d");
        let dest = make_temp_dir(tmp.path(), "dest");
        let kept = make_temp_dir(&dest, "a");
        make_temp_file(&kept, "precious.txt", b"keep");
        make_temp_dir(&dest, "d");

        let plan =
            crate::copy_plan::build_copy_plan(&[file, folder], &dest, SymlinkMode::Preserve, None)
                .unwrap();
        assert_eq!(displaceable(&plan, &[dest.join("a"), dest.join("d")]), vec![dest.join("d")]);

        // Reaching the engine anyway, the file fails on the folder instead of deleting it.
        let result = execute_copy_part(
            &plan,
            &[dest.join("a")],
            &MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Vec::new(),
            &mut Tops::default(),
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read(kept.join("precious.txt")).unwrap(), b"keep");
    }

    /// A folder of the plan where a link to a folder is: the copy stops there rather than
    /// pour into wherever the link leads — a merge into it overwrote what was there, far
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

        let plan = crate::copy_plan::build_copy_plan(&[source], &dest, SymlinkMode::Preserve, None)
            .unwrap();
        assert!(
            execute_copy_plan(
                &plan,
                &MultiFileProgressReporter::detached(),
                WriteMode::Cached,
                &mut Tops::default(),
            )
            .is_err()
        );
        assert_eq!(std::fs::read(elsewhere.join("a.txt")).unwrap(), b"elsewhere");
    }
}
