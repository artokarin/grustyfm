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
use crate::progress_dialog::MultiFileProgressReporter;

const BUFFER_SIZE: usize = 1024 * 1024; // 1MB read buffer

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
}

impl PendingFile {
    /// Creates the temporary file next to `target`.
    ///
    /// On Unix it is created 0600 regardless of the source's mode: the real mode is
    /// applied by [`Self::commit`] just before the rename, so the content is never
    /// readable by anyone else, not even for the length of the copy.
    fn create(target: &Path) -> FmResult<Self> {
        let path = temp_path_beside(target);

        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }

        let file = options
            .open(&path)
            .io_ctx(|| tr!("Creating {}", target.display()))?;

        Ok(Self { path, file: Some(file), committed: false })
    }

    fn writer(&mut self) -> &mut File {
        self.file.as_mut().expect("the handle is taken only by commit")
    }

    /// Applies the source's mode, then moves the file into place.
    ///
    /// `rename` replaces the destination whatever it is — a file, or a symbolic link,
    /// which is swapped as a whole rather than followed.
    fn commit(mut self, target: &Path, source_metadata: &std::fs::Metadata) -> FmResult<()> {
        let file = self.file.take().expect("commit runs once");

        file.sync_all()
            .io_ctx(|| tr!("Flushing the buffer of {}", target.display()))?;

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
fn copy_file_buffered(
    source_path: &Path,
    target_path: &Path,
    buffer: &mut [u8],
    is_cancelled: impl Fn() -> bool,
    on_bytes_copied: impl Fn(u64),
    total_copied: impl Fn() -> u64,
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
    let mut pending = PendingFile::create(target_path)?;

    loop {
        if is_cancelled() {
            return Err(FmError::Cancelled);
        }

        let bytes_read = reader.read(buffer)
            .io_ctx(|| tr!("Reading {}", source_path.display()))?;
        if bytes_read == 0 {
            break;
        }

        pending.writer().write_all(&buffer[..bytes_read])
            .io_ctx(|| tr!("Writing {}", target_path.display()))?;
        on_bytes_copied(bytes_read as u64);

        // A short pause so the system is not hammered
        if total_copied().is_multiple_of(BUFFER_SIZE as u64 * 5) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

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
) -> FmResult<()> {
    reporter.set_total(plan.total_bytes);
    for item in &plan.items {
        if let CopyItem::File { display_name, size, .. } = item {
            reporter.set_file_total(display_name, *size);
        }
    }

    let mut buffer = vec![0u8; BUFFER_SIZE];

    for item in &plan.items {
        if reporter.is_cancelled() {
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
            CopyItem::File { source, target, display_name, .. } => {
                reporter.set_current_file(display_name);
                let result = copy_file_buffered(
                    source,
                    target,
                    &mut buffer,
                    || reporter.is_cancelled(),
                    |bytes| reporter.add_file_copied(display_name, bytes),
                    || reporter.get_copied(),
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
/// Three hops, because the middle one has to happen on the main thread:
///
/// 1. a worker walks the tree and builds the plan — this used to run on the main
///    thread, which froze the window on a slow disk or a large tree, with no way to
///    cancel;
/// 2. the main thread is handed the plan through `on_plan_ready`, which tells the
///    progress dialog what it is about to show and hands back the reporter. The
///    reporter has to be made *here*, after the dialog has its per-file rows: it takes
///    a snapshot of their counters, and one taken earlier would be empty;
/// 3. a worker carries the plan out and the result comes back through `on_complete`.
///
/// Both callbacks run on the main thread, so non-`Send` state they capture (the dialog,
/// the panels) goes through a `ThreadGuard`.
pub fn copy_async<P, C>(
    sources: Vec<PathBuf>,
    target_dir: PathBuf,
    symlink_mode: crate::copy_plan::SymlinkMode,
    replace_dirs: Vec<PathBuf>,
    on_plan_ready: P,
    on_complete: C,
) where
    P: FnOnce(&CopyPlan) -> MultiFileProgressReporter + Send + 'static,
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

        glib::idle_add_once(move || {
            let reporter = on_plan_ready(&plan);

            crate::thread_pool::spawn(move || {
                let result = DisplacedDirs::displace(&replace_dirs).and_then(|displaced| {
                    let result = execute_copy_plan(&plan, &reporter);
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

        copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0).unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "hello world");
    }

    /// Copying a file onto itself is refused rather than attempted.
    #[test]
    fn copy_file_buffered_refuses_self_copy_and_keeps_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"important");
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(&src, &src, &mut buf, || false, |_| {}, || 0).unwrap_err();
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

        let err = copy_file_buffered(&src, &link, &mut buf, || false, |_| {}, || 0).unwrap_err();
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

        let err = copy_file_buffered(&src, &twin, &mut buf, || false, |_| {}, || 0).unwrap_err();
        assert!(matches!(err, FmError::SameFile(_)), "got: {err:?}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "important");
    }

    #[test]
    fn copy_file_buffered_cancellation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"data");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(&src, &dst, &mut buf, || true, |_| {}, || 0).unwrap_err();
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

        let err = copy_file_buffered(&src, &dst, &mut buf, || true, |_| {}, || 0).unwrap_err();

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

        copy_file_buffered(&src, &dst, &mut buf, || true, |_| {}, || 0).unwrap_err();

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

        copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0).unwrap();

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

            copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0).unwrap();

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
        ).unwrap();

        assert_eq!(total.load(std::sync::atomic::Ordering::Relaxed), 5000);
    }

    #[test]
    fn copy_file_buffered_empty_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "empty.txt", b"");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0).unwrap();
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
        execute_copy_plan(&plan, &MultiFileProgressReporter::detached())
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
        let err = execute_copy_plan(&plan, &MultiFileProgressReporter::detached_cancelled())
            .unwrap_err();

        assert!(err.is_cancelled());
    }
}
