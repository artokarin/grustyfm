//! Carrying out a copy plan: the file loop, the directory and link creation, and the
//! wrapper that runs the whole thing off the main thread.
//!
//! What to copy is decided in [`crate::copy_plan`]; this module only does it.

use gtk::glib;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{debug, warn};
use crate::errors::{FmError, FmResult, IoContext};
use crate::copy_plan::{CopyItem, CopyPlan};
use crate::progress_dialog::{MultiFileProgressReporter, Wait};

const BUFFER_SIZE: usize = 1024 * 1024; // 1MB read buffer

/// What `O_DIRECT` asks of every write: the buffer's address, the length and the file
/// offset all multiples of the device's logical block. 4096 covers both block sizes in
/// use (512 and 4096), and the 1 MB buffer is a multiple of it.
const DIRECT_ALIGN: usize = 4096;

/// How the copy's data reaches the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WriteMode {
    /// Through the page cache, as every program writes by default. Fast to start, but the
    /// speed shown is the speed of memory, and the difference is paid in one long `fsync`
    /// at the end of each file.
    #[default]
    Cached,
    /// Past the cache (`O_DIRECT`), so what the window shows is what the disk does, and
    /// the copy leaves the cache as it found it. Where the filesystem refuses `O_DIRECT`
    /// at `open` (tmpfs before Linux 6.6), each write waits for the disk instead
    /// (`O_DSYNC`): still honest, slower (measured on an exFAT stick: 44.8 MB/s direct
    /// against 30.6 MB/s synchronous).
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
struct AlignedBuffer {
    storage: Vec<u8>,
    offset: usize,
    len: usize,
}

impl AlignedBuffer {
    fn new(len: usize) -> Self {
        let storage = vec![0u8; len + DIRECT_ALIGN];
        let offset = storage.as_ptr().align_offset(DIRECT_ALIGN);
        Self { storage, offset, len }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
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

/// Distinguishes the temporary files of concurrent copies within one process.
static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A file being written under a temporary name, to be renamed into place at the end.
///
/// Writing straight to the destination was wrong twice over. The handle was opened with
/// `truncate(true)` before the first byte was read and before the first cancellation
/// check, so an interrupted or failed copy left the previous version destroyed and the
/// new one incomplete. And opening by name follows a symbolic link, so replacing a link
/// in the destination overwrote whatever it pointed at — possibly far outside the
/// directory the user was copying into — while the link itself stayed.
///
/// The temporary file is created in the destination's own directory, which keeps the
/// final `rename` on one filesystem, and `Drop` removes it on every path that does not
/// reach [`Self::commit`].
struct PendingFile {
    path: PathBuf,
    file: Option<File>,
    committed: bool,
    /// Opened with `O_DIRECT`, and still under it: every write must be aligned.
    direct: bool,
}

impl PendingFile {
    /// Creates the temporary file next to `target`.
    ///
    /// On Unix it is created 0600 regardless of the source's mode: the real mode is
    /// applied by [`Self::commit`] just before the rename, so the content is never
    /// readable by anyone else, not even for the length of the copy.
    fn create(target: &Path, mode: WriteMode) -> FmResult<Self> {
        let path = temp_path_beside(target);

        let open = |flags: i32| {
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(flags);
            }
            options.open(&path)
        };

        let (file, direct) = match mode {
            WriteMode::Cached => (open(0), false),
            WriteMode::Direct => match open(libc::O_DIRECT) {
                // Refused at `open`, before anything exists on disk, so the fallback
                // opens the same name afresh.
                Err(error) if error.raw_os_error() == Some(libc::EINVAL) => {
                    debug!(path = %target.display(), "O_DIRECT refused here; writing with O_DSYNC");
                    (open(libc::O_DSYNC), false)
                }
                opened => (opened, true),
            },
        };
        let file = file.io_ctx(|| tr!("Creating {}", target.display()))?;

        Ok(Self { path, file: Some(file), committed: false, direct })
    }

    /// Writes one block, leaving `O_DIRECT` first if the block is not a whole number of
    /// sectors. That happens once, for the tail of the file — `read_full` sees to it — and
    /// the handle stays buffered afterwards, which costs nothing: there is nothing after.
    fn write_block(&mut self, block: &[u8]) -> std::io::Result<()> {
        #[cfg(unix)]
        if self.direct && !block.len().is_multiple_of(DIRECT_ALIGN) {
            use std::os::unix::io::AsRawFd;
            let fd = self.writer().as_raw_fd();
            // SAFETY: plain fcntl calls on a descriptor this struct owns and keeps open.
            let cleared = unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_DIRECT) == 0
            };
            if !cleared {
                return Err(std::io::Error::last_os_error());
            }
            self.direct = false;
        }
        self.writer().write_all(block)
    }

    fn writer(&mut self) -> &mut File {
        self.file.as_mut().expect("the handle is taken only by commit")
    }

    /// Waits until everything written has reached the disk.
    ///
    /// A step of its own, ahead of [`Self::commit`], because it is the one that takes
    /// time: `write` returns as soon as the kernel has the bytes in its cache, so a file
    /// of a few gigabytes "finishes" long before it is on a USB stick or behind an rclone
    /// mount, and this is where the difference is paid. Kept separate so the window can
    /// say that is what it is waiting for.
    fn sync(&mut self, target: &Path) -> FmResult<()> {
        self.writer()
            .sync_all()
            .io_ctx(|| tr!("Flushing the buffer of {}", target.display()))
    }

    /// Applies the source's mode, then moves the file into place. [`Self::sync`] first.
    ///
    /// `rename` replaces the destination whatever it is — a file, or a symbolic link,
    /// which is swapped as a whole rather than followed.
    fn commit(mut self, target: &Path, source_metadata: &std::fs::Metadata) -> FmResult<()> {
        let file = self.file.take().expect("commit runs once");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = source_metadata.permissions().mode();
            // Not fatal, and deliberately so: the bytes are already written, and a
            // filesystem that has no permissions to set is not a filesystem that failed.
            // WebDAV answers `chmod` with "operation not supported" (measured), which used
            // to abort a copy that had in fact succeeded. Locally, setting the mode of a
            // file we have just created does not fail.
            if let Err(error) = file.set_permissions(std::fs::Permissions::from_mode(mode)) {
                warn!(
                    path = %target.display(),
                    %error,
                    "The permissions could not be applied to the copy"
                );
            }
        }
        #[cfg(not(unix))]
        let _ = source_metadata;

        drop(file);

        std::fs::rename(&self.path, target)
            .io_ctx(|| tr!("Creating {}", target.display()))?;

        // Renamed away: there is nothing left for Drop to clean up.
        self.committed = true;
        Ok(())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        self.file.take();
        if self.committed {
            return;
        }
        if let Err(error) = std::fs::remove_file(&self.path) {
            warn!(
                path = %self.path.display(),
                %error,
                "Failed to remove the temporary file of an abandoned copy"
            );
        }
    }
}

/// A name nothing else holds, in the destination's own directory.
///
/// The directory matters: a `rename` from it into the destination never crosses a
/// filesystem boundary, which is what makes the final step atomic.
fn temp_path_beside(target: &Path) -> PathBuf {
    let parent = target.parent().unwrap_or(Path::new("."));
    let counter = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    parent.join(format!(".grustyfm-tmp-{}-{}", std::process::id(), counter))
}

// === The shared file-copying loop ===

/// Copies one file block by block, checking for cancellation and reporting progress.
/// `is_cancelled` reads the cancellation flag.
/// `on_bytes_copied` is called after every block is written.
/// `total_copied` is the running total of bytes copied so far (used for throttling).
#[allow(clippy::too_many_arguments)]
fn copy_file_buffered(
    source_path: &Path,
    target_path: &Path,
    buffer: &mut [u8],
    is_cancelled: impl Fn() -> bool,
    on_bytes_copied: impl Fn(u64),
    total_copied: impl Fn() -> u64,
    on_wait: impl Fn(Option<Wait>),
    mode: WriteMode,
) -> FmResult<()> {
    // Copying a file onto itself is refused outright. Objects are compared rather than
    // paths: both a symbolic link and a hard link produce the same collision.
    if crate::utils::is_same_file(source_path, target_path) {
        return Err(FmError::SameFile(source_path.to_path_buf()));
    }

    let mut reader = File::open(source_path)
        .io_ctx(|| tr!("Opening {}", source_path.display()))?;
    let source_metadata = reader.metadata()
        .io_ctx(|| tr!("Metadata of {}", source_path.display()))?;

    // Written aside and renamed into place at the very end, so that a cancellation or
    // an error leaves the previous destination exactly as it was.
    let mut pending = PendingFile::create(target_path, mode)?;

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
        let bytes_read = bytes_read
            .io_ctx(|| tr!("Reading {}", source_path.display()))?;
        if bytes_read == 0 {
            break;
        }

        // Blocks, rather than returns at once, when the kernel's cache of unwritten pages
        // is full: from then on the copy runs at the pace of the disk, not of memory.
        on_wait(Some(Wait::Writing));
        let written = pending.write_block(&buffer[..bytes_read]);
        on_wait(None);
        written.io_ctx(|| tr!("Writing {}", target_path.display()))?;
        on_bytes_copied(bytes_read as u64);

        // A short pause so the system is not hammered
        if total_copied().is_multiple_of(BUFFER_SIZE as u64 * 5) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    on_wait(Some(Wait::Flushing));
    let synced = pending.sync(target_path);
    on_wait(None);
    synced?;

    pending.commit(target_path, &source_metadata)
}

// === Executing a copy plan ===

/// Carries out everything the plan names, reporting progress as it goes.
///
/// The plan lists directories before their contents, so the items are simply followed
/// front to back. Directory permissions are the one thing that cannot be done in that
/// pass: a directory copied as `0555` would refuse to accept its own contents, so the
/// modes are applied afterwards, deepest first.
pub fn execute_copy_plan(
    plan: &CopyPlan,
    reporter: &MultiFileProgressReporter,
    mode: WriteMode,
) -> FmResult<()> {
    reporter.set_total(plan.total_bytes, plan.file_count());

    // Aligned whatever the mode: it costs one extra page, and it keeps a single buffer
    // for both.
    let mut buffer = AlignedBuffer::new(BUFFER_SIZE);
    let buffer = buffer.as_mut_slice();

    for item in &plan.items {
        if reporter.checkpoint() {
            return Err(FmError::Cancelled);
        }

        match item {
            CopyItem::Directory { target, .. } => {
                std::fs::create_dir_all(target)
                    .io_ctx(|| tr!("Creating the directory {}", target.display()))?;
            }
            CopyItem::Symlink { target, link_target, .. } => {
                create_symlink(link_target, target)?;
            }
            CopyItem::File { source, target, display_name, size } => {
                // The size comes straight off the plan, which measured it during the one
                // walk. It used to be announced by a pass over every item before the
                // loop, into a counter per file held in a map.
                reporter.begin_file(display_name, *size);
                let result = copy_file_buffered(
                    source,
                    target,
                    buffer,
                    || reporter.checkpoint(),
                    |bytes| reporter.add_copied(bytes),
                    || reporter.get_copied(),
                    |wait| reporter.set_waiting(wait),
                    mode,
                );
                // The file counts as dealt with whatever the outcome, so the dialog
                // does not leave it spinning.
                reporter.complete_current_file();
                result?;
            }
        }
    }

    apply_directory_modes(plan)?;
    Ok(())
}

/// Recreates a symbolic link, replacing whatever occupies the destination.
///
/// `symlink` itself refuses an existing name, so the link is made under a temporary
/// name and renamed over the destination — which also means an existing link is
/// swapped as a whole rather than followed.
fn create_symlink(link_target: &Path, target: &Path) -> FmResult<()> {
    #[cfg(unix)]
    {
        let temp = temp_path_beside(target);

        std::os::unix::fs::symlink(link_target, &temp)
            .io_ctx(|| tr!("Creating the symbolic link {}", target.display()))?;

        if let Err(error) = std::fs::rename(&temp, target) {
            let _ = std::fs::remove_file(&temp);
            return Err(FmError::io(
                error,
                tr!("Creating the symbolic link {}", target.display()),
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = link_target;
        warn!(path = %target.display(), "Skipping a link on a non-Unix platform");
        Ok(())
    }
}

/// Copies the directory modes over, deepest first.
///
/// Deepest first because a read-only directory cannot be written into: applying the
/// modes on the way down would lock the copy out of the very directories it is filling.
///
/// A mode that cannot be applied is logged and not an error, for the same reason as in
/// [`PendingFile::commit`]: the directories are there, and a destination that keeps no
/// permissions of its own has not failed at anything.
fn apply_directory_modes(plan: &CopyPlan) -> FmResult<()> {
    #[cfg(unix)]
    for item in plan.items.iter().rev() {
        let CopyItem::Directory { source, target } = item else {
            continue;
        };
        let metadata = source
            .metadata()
            .io_ctx(|| tr!("Metadata of {}", source.display()))?;
        if let Err(error) = std::fs::set_permissions(target, metadata.permissions()) {
            warn!(
                path = %target.display(),
                %error,
                "The permissions could not be applied to the copied directory"
            );
        }
    }
    #[cfg(not(unix))]
    let _ = plan;
    Ok(())
}

// === Replacing a directory that is already at the destination ===

/// Directories moved out of the way so a copy can take their place.
///
/// "Replace" for a folder cannot simply delete it first. The copy that follows may be
/// cancelled or fail halfway, and the user would be left with neither the old folder
/// nor a complete new one — the very thing the temporary-file dance in [`PendingFile`]
/// exists to prevent. So the old folder is renamed aside, and only once the copy has
/// succeeded is it thrown away; anything else puts it back.
struct DisplacedDirs {
    moved: Vec<(PathBuf, PathBuf)>, // (aside, original)
}

impl DisplacedDirs {
    /// Renames each directory aside. On the first failure everything already moved is
    /// put back, so the destination is never left half-dismantled.
    fn displace(targets: &[PathBuf]) -> FmResult<Self> {
        let mut displaced = Self { moved: Vec::new() };

        for target in targets {
            let aside = temp_path_beside(target);
            match std::fs::rename(target, &aside) {
                Ok(()) => displaced.moved.push((aside, target.clone())),
                Err(error) => {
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

    /// The copy succeeded: the old directories are no longer needed.
    fn commit(mut self) {
        for (aside, original) in self.moved.drain(..) {
            if let Err(error) = std::fs::remove_dir_all(&aside) {
                warn!(
                    path = %original.display(),
                    %error,
                    "Failed to remove the replaced folder"
                );
            }
        }
    }

    /// The copy did not succeed: put the old directories back where they were.
    fn restore(&mut self) {
        for (aside, original) in self.moved.drain(..) {
            // Whatever the interrupted copy managed to create is in the way now, and
            // it is incomplete by definition.
            let _ = std::fs::remove_dir_all(&original);
            if let Err(error) = std::fs::rename(&aside, &original) {
                warn!(
                    path = %original.display(),
                    %error,
                    "Failed to restore the replaced folder after a failed copy"
                );
            }
        }
    }
}

impl Drop for DisplacedDirs {
    fn drop(&mut self) {
        // Only reached when commit() was not called — an early return or a panic.
        self.restore();
    }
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
/// With an empty `replace_dirs` this is exactly `fs::rename`, which is what an ordinary
/// move uses, so both paths go through one function.
///
/// A free function rather than an exported [`DisplacedDirs`]: that type is only correct if
/// `commit` is reached on exactly the successful path, and handing that contract to a
/// module full of continuations and thread guards invites getting it wrong. This hands out
/// the result instead. Runs on a worker thread — the renames are instant, but the
/// `remove_dir_all` that finally clears the displaced copy is not.
///
/// If the process dies between the displacement and the commit, the old folder survives as
/// a `.grustyfm-tmp-*` entry beside the destination. That is already true of every F5
/// replace, and it is the safe direction to fail in.
pub(crate) fn rename_over(
    source: &Path,
    target: &Path,
    replace_dirs: &[PathBuf],
) -> FmResult<()> {
    let displaced = DisplacedDirs::displace(replace_dirs)?;

    // On the `?` path `displaced` is dropped without `commit`, and its `Drop` puts the
    // old directory back.
    std::fs::rename(source, target).io_ctx(|| {
        tr!("Moving {} to {}", source.display(), target.display())
    })?;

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
pub fn copy_async<C>(
    sources: Vec<PathBuf>,
    target_dir: PathBuf,
    symlink_mode: crate::copy_plan::SymlinkMode,
    replace_dirs: Vec<PathBuf>,
    write_mode: WriteMode,
    reporter: MultiFileProgressReporter,
    on_complete: C,
) where
    C: FnOnce(CopyOutcome) + Send + 'static,
{
    debug!(count = sources.len(), target = %target_dir.display(), ?symlink_mode, "Starting a copy");

    crate::thread_pool::spawn(move || {
        let plan = match crate::copy_plan::build_copy_plan(&sources, &target_dir, symlink_mode) {
            Ok(plan) => plan,
            Err(error) => {
                glib::idle_add_once(move || {
                    on_complete(CopyOutcome {
                        plan: CopyPlan::default(),
                        result: Err(error),
                    });
                });
                return;
            }
        };

        let result = DisplacedDirs::displace(&replace_dirs).and_then(|displaced| {
            let result = execute_copy_plan(&plan, &reporter, write_mode);
            if result.is_ok() {
                displaced.commit();
            }
            // Otherwise Drop puts the old directories back.
            result
        });

        glib::idle_add_once(move || {
            on_complete(CopyOutcome { plan, result });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_file(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, content).unwrap();
        p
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

        copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "hello world");
    }

    /// Copying a file onto itself is refused rather than attempted.
    #[test]
    fn copy_file_buffered_refuses_self_copy_and_keeps_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"important");
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(&src, &src, &mut buf, || false, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap_err();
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

        let err = copy_file_buffered(&src, &link, &mut buf, || false, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap_err();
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

        let err = copy_file_buffered(&src, &twin, &mut buf, || false, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap_err();
        assert!(matches!(err, FmError::SameFile(_)), "got: {err:?}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "important");
    }

    #[test]
    fn copy_file_buffered_cancellation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"data");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(&src, &dst, &mut buf, || true, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap_err();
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

        let err = copy_file_buffered(&src, &dst, &mut buf, || true, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap_err();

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

        copy_file_buffered(&src, &dst, &mut buf, || true, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap_err();

        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with(".grustyfm-tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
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

        copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap();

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

            copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap();

            let copied = std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777;
            assert_eq!(copied, mode, "mode {mode:o} was not carried over");
        }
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
            &src, &dst, &mut buf,
            || false,
            move |bytes| { total_c.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed); },
            || 0,
            |_| {},
            WriteMode::Cached,
        ).unwrap();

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

        copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0, |wait| {
            waits.borrow_mut().push(wait);
        }, WriteMode::Cached).unwrap();

        let waits = waits.into_inner();
        assert!(waits.chunks(2).all(|pair| pair[0].is_some() && pair[1].is_none()));
        assert_eq!(waits[waits.len() - 2], Some(Wait::Flushing));
        assert!(waits.contains(&Some(Wait::Writing)));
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
                &src, &dst, buffer.as_mut_slice(), || false, |_| {}, || 0, |_| {},
                WriteMode::Direct,
            ).unwrap();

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

        copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0, |_| {}, WriteMode::Cached).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap().len(), 0);
    }

    // === execute_copy_plan: the engine end to end, without GTK ===

    /// Builds a plan and carries it out, the way a real F5 does.
    fn copy_through_plan(
        sources: &[PathBuf],
        target_dir: &Path,
        mode: SymlinkMode,
    ) -> FmResult<()> {
        let plan = crate::copy_plan::build_copy_plan(sources, target_dir, mode)?;
        execute_copy_plan(&plan, &MultiFileProgressReporter::detached(), WriteMode::Cached)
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

    // === DisplacedDirs: replacing a folder without a window of loss ===

    #[test]
    fn displaced_directory_is_gone_while_the_copy_runs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"old");

        let displaced = DisplacedDirs::displace(std::slice::from_ref(&victim)).unwrap();
        assert!(!victim.exists(), "the old folder is still in the way");

        displaced.commit();
        assert!(!victim.exists());
    }

    /// The whole point of moving it aside rather than deleting it: a copy that fails or
    /// is cancelled must leave the user's folder exactly as it was.
    #[test]
    fn displaced_directory_comes_back_when_the_copy_does_not_succeed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        {
            let _displaced = DisplacedDirs::displace(std::slice::from_ref(&victim)).unwrap();
            // Dropped without commit — as on a cancellation or an error.
        }

        assert_eq!(std::fs::read_to_string(victim.join("old.txt")).unwrap(), "precious");
    }

    /// A half-written replacement is in the way when the old folder is restored; it is
    /// incomplete by definition and must not survive.
    #[test]
    fn restoring_clears_whatever_the_failed_copy_left() {
        let tmp = tempfile::TempDir::new().unwrap();
        let victim = make_temp_dir(tmp.path(), "victim");
        make_temp_file(&victim, "old.txt", b"precious");

        {
            let _displaced = DisplacedDirs::displace(std::slice::from_ref(&victim)).unwrap();
            // The interrupted copy got as far as creating the directory and one file.
            std::fs::create_dir_all(&victim).unwrap();
            std::fs::write(victim.join("half.txt"), b"incomplete").unwrap();
        }

        assert_eq!(std::fs::read_to_string(victim.join("old.txt")).unwrap(), "precious");
        assert!(!victim.join("half.txt").exists(), "the half-written copy survived");
    }

    /// One failure part-way through must not leave the destination half-dismantled.
    #[test]
    fn a_failed_displacement_puts_back_what_it_already_moved() {
        let tmp = tempfile::TempDir::new().unwrap();
        let first = make_temp_dir(tmp.path(), "first");
        make_temp_file(&first, "a.txt", b"a");
        let absent = tmp.path().join("absent");

        let result = DisplacedDirs::displace(&[first.clone(), absent]);

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(first.join("a.txt")).unwrap(), "a");
    }

    #[test]
    fn plan_execution_stops_on_cancellation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "tree");
        make_temp_file(&src, "a.txt", b"aaa");
        let dst = make_temp_dir(tmp.path(), "dst");

        let plan = crate::copy_plan::build_copy_plan(&[src], &dst, SymlinkMode::Preserve).unwrap();
        let err = execute_copy_plan(&plan, &MultiFileProgressReporter::detached_cancelled(), WriteMode::Cached)
            .unwrap_err();

        assert!(err.is_cancelled());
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

        rename_over(&source, &target, std::slice::from_ref(&target)).unwrap();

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
        rename_over(&missing, &target, std::slice::from_ref(&target)).unwrap_err();

        assert!(target.is_dir(), "the replaced folder was not put back");
        assert_eq!(
            std::fs::read_to_string(target.join("precious.txt")).unwrap(),
            "precious"
        );
    }

    #[test]
    fn renaming_with_nothing_to_replace_is_a_plain_rename() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_file(tmp.path(), "a.txt", b"data");
        let target = tmp.path().join("b.txt");

        rename_over(&source, &target, &[]).unwrap();

        assert!(!source.exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "data");
    }

    #[test]
    fn renaming_over_a_folder_leaves_no_temporary_directory_behind() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = make_temp_dir(tmp.path(), "source");
        let target = make_temp_dir(tmp.path(), "target");
        make_temp_file(&target, "old.txt", b"old");

        rename_over(&source, &target, std::slice::from_ref(&target)).unwrap();

        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with(".grustyfm-tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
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
        )
        .unwrap();
        let reporter = MultiFileProgressReporter::detached();

        execute_copy_plan(&plan, &reporter, WriteMode::Cached).unwrap();

        assert_eq!(reporter.file_count.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(reporter.files_done.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(reporter.get_copied(), plan.total_bytes);
        assert_eq!(plan.total_bytes, 10);
    }
}
