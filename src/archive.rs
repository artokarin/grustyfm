//! Opening an archive as though it were a folder, through the gvfs `archive://` backend.
//!
//! gvfs mounts the archive with libarchive and `gvfsd-fuse` exposes the result as an
//! ordinary POSIX directory under `$XDG_RUNTIME_DIR/gvfs`. That is what makes this cheap:
//! once mounted, an archive is just a path, so every `PathBuf` in this application —
//! reading a directory, F3, F5, the MD5 pass — works inside it without a single change.
//! No plugin system is needed, and none would help; extending a file manager through a
//! gvfs backend is how GNOME does this.
//!
//! What the backend gives us is **read-only**, and only for the formats libarchive can
//! read as a stream. Everything below was measured rather than assumed.
//!
//! **The host is escaped twice.** The URI is `archive://` followed by the archive's own
//! `file://` URI escaped, and then escaped again. Escaping it once produces a URI that
//! mounts successfully and afterwards cannot be addressed at all — every call against it
//! fails with "the specified location is not mounted". The FUSE directory carries the
//! host in the same doubly-escaped form, which is why reading it back takes two
//! unescapes.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};
use tr::tr;
use tracing::{debug, warn};

/// The content types `gvfsd-archive` was measured to mount on this project's target.
///
/// A curated list rather than "anything that is a zip container": `.docx`, `.odt`,
/// `.jar`, `.epub` and `.apk` are zip files too, and opening a document as a folder
/// would be a poor answer to a double click. Each of these has its own content type, so
/// naming the archive formats explicitly excludes them for free.
///
/// Deliberately absent: `application/x-7z-compressed` and `application/vnd.rar`, which
/// the backend refuses because libarchive reads the stream without seeking, and
/// `application/gzip`, which is a compressed byte stream and not an archive at all.
const SUPPORTED: &[&str] = &[
    "application/zip",
    "application/x-tar",
    "application/x-compressed-tar",
    "application/x-bzip2-compressed-tar",
    "application/x-xz-compressed-tar",
    "application/x-zstd-compressed-tar",
    "application/x-cpio",
];

/// How `gvfsd-fuse` names the mount directory of an `archive://` mount.
const MOUNT_PREFIX: &str = "archive:host=";

/// The directory `gvfsd-fuse` mounts itself on, inside the runtime directory.
const GVFS_DIR: &str = "gvfs";

/// Whether the file should be opened as a folder rather than handed to an application.
///
/// The type is guessed from the name alone — no bytes are read, and the file need not
/// exist. That is enough here, because the decision only has to be good enough to try:
/// a file that is not really an archive fails to mount and falls back to opening it in
/// the usual way.
pub fn is_archive(path: &Path) -> bool {
    let (content_type, _uncertain) = gio::content_type_guess(Some(path), &[]);
    SUPPORTED.contains(&content_type.as_str())
}

/// The `archive://` URI naming the archive's contents.
///
/// See the module docs for why the host is escaped twice.
fn archive_uri(path: &Path) -> String {
    let inner = gio::File::for_path(path).uri();
    let once = glib::Uri::escape_string(&inner, None, false);
    let twice = glib::Uri::escape_string(&once, None, false);
    format!("archive://{twice}")
}

/// Where a path inside a mounted archive really lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLocation {
    /// The archive file itself.
    pub archive: PathBuf,
    /// The directory the archive's contents appear under.
    pub mount_root: PathBuf,
}

/// The directory `gvfsd-fuse` mounts under, or `None` when there is no runtime directory
/// to look in — in which case nothing can be inside an archive.
fn gvfs_root() -> Option<PathBuf> {
    dirs::runtime_dir().map(|dir| dir.join(GVFS_DIR))
}

/// The archive `path` lies inside, if it lies inside one.
pub fn enclosing_archive(path: &Path) -> Option<ArchiveLocation> {
    enclosing_archive_under(path, &gvfs_root()?)
}

/// Whether the path lies inside a mounted archive.
pub fn is_inside(path: &Path) -> bool {
    enclosing_archive(path).is_some()
}

/// The archive `path` lies inside, given where gvfs mounts.
///
/// Answered by reading the mount directory's name rather than by asking gio for the
/// enclosing mount. `g_file_find_enclosing_mount()` is the tidier API but it is a
/// synchronous D-Bus round trip, and this question is asked every time the selection
/// changes. Parsing costs nothing, and it is a plain function that a test can drive.
///
/// The cost is a dependency on how `gvfsd-fuse` names its mounts. If that ever changes,
/// the ".." row leads to the mount directory and the read-only refusals stop firing —
/// the operations then fail the way they did before, which is a poor message rather than
/// a risk to anyone's data.
fn enclosing_archive_under(path: &Path, gvfs_root: &Path) -> Option<ArchiveLocation> {
    let relative = path.strip_prefix(gvfs_root).ok()?;

    let mount_dir = match relative.components().next()? {
        Component::Normal(name) => name.to_str()?,
        _ => return None,
    };
    let host = mount_dir.strip_prefix(MOUNT_PREFIX)?;

    // Twice, mirroring the two escapes in `archive_uri`.
    let once = glib::Uri::unescape_string(host, None)?;
    let uri = glib::Uri::unescape_string(&once, None)?;

    Some(ArchiveLocation {
        archive: gio::File::for_uri(&uri).path()?,
        mount_root: gvfs_root.join(mount_dir),
    })
}

/// How a path should be shown to the user.
///
/// Inside an archive the real path is the gvfs mount point, which is a long line of
/// percent escapes and tells the user nothing. What they asked for was a folder, so that
/// is what they are shown: the archive's own path with the path inside it appended.
///
/// Such a path cannot be typed back in, and does not have to be. The path entry already
/// resets itself to the current directory when what was typed does not resolve.
pub fn display_path(path: &Path) -> Cow<'_, Path> {
    match gvfs_root() {
        Some(root) => display_path_under(path, &root),
        None => Cow::Borrowed(path),
    }
}

fn display_path_under<'a>(path: &'a Path, gvfs_root: &Path) -> Cow<'a, Path> {
    let Some(location) = enclosing_archive_under(path, gvfs_root) else {
        return Cow::Borrowed(path);
    };
    let Ok(inner) = path.strip_prefix(&location.mount_root) else {
        return Cow::Borrowed(path);
    };

    Cow::Owned(location.archive.join(inner))
}

/// The directory the ".." row should lead to.
///
/// At the root of an archive the real parent is the gvfs mount directory, which holds
/// every mount in the session and is not where the user came from. They came from
/// wherever the archive file lives.
pub fn parent_of(path: &Path) -> Option<PathBuf> {
    match gvfs_root() {
        Some(root) => parent_of_under(path, &root),
        None => path.parent().map(Path::to_path_buf),
    }
}

fn parent_of_under(path: &Path, gvfs_root: &Path) -> Option<PathBuf> {
    if let Some(location) = enclosing_archive_under(path, gvfs_root) {
        if location.mount_root == path {
            return location.archive.parent().map(Path::to_path_buf);
        }
    }

    path.parent().map(Path::to_path_buf)
}

/// Why an operation that writes was refused.
///
/// A verdict rather than a sentence, like [`crate::utils::TransferBlock`]: the wording
/// belongs to whoever shows it, and keeping the two apart is what lets the tests assert
/// on the decision instead of on a string that changes with the user's language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteBlock {
    Rename,
    CreateFolder,
    Delete,
    CopyInto,
    MoveInto,
    MoveOutOf,
}

impl WriteBlock {
    /// The explanation to show the user.
    ///
    /// Whole sentences, one per case: a message assembled from a frame and a noun cannot
    /// be translated into a language that inflects.
    pub fn message(self) -> String {
        match self {
            Self::Rename => tr!("A file inside an archive cannot be renamed"),
            Self::CreateFolder => tr!("A folder cannot be created inside an archive"),
            Self::Delete => tr!("A file inside an archive cannot be deleted"),
            Self::CopyInto => tr!("Files cannot be copied into an archive"),
            Self::MoveInto => tr!("Files cannot be moved into an archive"),
            Self::MoveOutOf => tr!("A file cannot be moved out of an archive, only copied"),
        }
    }
}

/// Why this transfer must be refused because an archive is read-only.
///
/// `is_move` is what separates F6 from F5. A move also has to remove the source once the
/// copy is done, and an archive will not allow that — the copy would succeed and the
/// removal would fail, leaving the user with a half-done operation and a confusing
/// message. Refusing it up front and naming the alternative is the better answer.
pub fn transfer_block_reason(
    sources: &[PathBuf],
    target_dir: &Path,
    is_move: bool,
) -> Option<WriteBlock> {
    match gvfs_root() {
        Some(root) => transfer_block_reason_under(sources, target_dir, is_move, &root),
        None => None,
    }
}

fn transfer_block_reason_under(
    sources: &[PathBuf],
    target_dir: &Path,
    is_move: bool,
    gvfs_root: &Path,
) -> Option<WriteBlock> {
    let inside = |path: &Path| enclosing_archive_under(path, gvfs_root).is_some();

    if inside(target_dir) {
        return Some(if is_move {
            WriteBlock::MoveInto
        } else {
            WriteBlock::CopyInto
        });
    }

    if is_move && sources.iter().any(|source| inside(source)) {
        return Some(WriteBlock::MoveOutOf);
    }

    None
}

/// Why an archive could not be opened.
///
/// The verdict only, not gvfs's own error: the caller's answer to either case is the
/// same fallback, and what actually went wrong is already in the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    /// gvfs refused to mount it: not really an archive, damaged, or a format the backend
    /// cannot read as a stream.
    Mount,
    /// It mounted, but there is no path to reach it by, because `gvfsd-fuse` is not
    /// running. Without it an archive cannot be shown as a folder at all.
    NoFusePath,
}

impl OpenError {
    /// The explanation to show the user.
    pub fn message(self) -> String {
        match self {
            Self::Mount => tr!("The archive could not be opened"),
            Self::NoFusePath => tr!("Archive support needs the gvfs-fuse package"),
        }
    }
}

/// Mounts the archive and hands back the directory its contents appear under.
///
/// `on_done` runs on the main thread. The mount is left in place afterwards, for the
/// life of the session: gvfs mounts outlive the process that made them, unmounting is
/// asynchronous and would have to race the shutdown, and leaving them up is what
/// Nautilus does. Re-opening the same archive then costs nothing, because gvfs answers
/// `AlreadyMounted` — which is why that is treated here as success rather than failure.
pub fn open<F>(path: &Path, on_done: F)
where
    F: FnOnce(Result<PathBuf, OpenError>) + 'static,
{
    let uri = archive_uri(path);
    debug!(%uri, "Mounting an archive");

    let file = gio::File::for_uri(&uri);
    glib::spawn_future_local(async move {
        let mounted = file
            .mount_enclosing_volume_future(gio::MountMountFlags::NONE, None::<&gio::MountOperation>)
            .await;

        if let Err(error) = mounted {
            if !error.matches(gio::IOErrorEnum::AlreadyMounted) {
                warn!(%error, "The archive could not be mounted");
                on_done(Err(OpenError::Mount));
                return;
            }
        }

        // Valid straight away: gvfsd-fuse has the mount registered by the time this
        // callback runs, so there is nothing to wait for here.
        match file.path() {
            Some(path) => on_done(Ok(path)),
            None => {
                warn!("The archive is mounted but gvfsd-fuse gives it no path");
                on_done(Err(OpenError::NoFusePath));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for `$XDG_RUNTIME_DIR/gvfs`. The functions under test take the root as
    /// an argument precisely so that no test has to touch the environment — `cargo test`
    /// runs them in one process, in parallel.
    const GVFS: &str = "/run/user/1000/gvfs";

    /// The mount directory for `/home/u/backup.zip`, host escaped twice.
    const BACKUP_ZIP_MOUNT: &str =
        "archive:host=file%253A%252F%252F%252Fhome%252Fu%252Fbackup.zip";

    // === is_archive ===

    #[test]
    fn archives_are_recognised_by_their_type() {
        for name in [
            "/tmp/a.zip",
            "/tmp/a.tar",
            "/tmp/a.tar.gz",
            "/tmp/a.tgz",
            "/tmp/a.tar.bz2",
            "/tmp/a.tar.xz",
            "/tmp/a.tar.zst",
            "/tmp/a.cpio",
        ] {
            assert!(is_archive(Path::new(name)), "{name} should be an archive");
        }
    }

    /// Zip containers that are documents, and the two formats the backend cannot read.
    /// Opening a `.docx` as a folder would be a bad answer to a double click, and trying
    /// to mount a `.7z` only wastes the user's time before it fails.
    #[test]
    fn documents_and_unsupported_formats_are_not_archives() {
        for name in [
            "/tmp/a.docx",
            "/tmp/a.odt",
            "/tmp/a.jar",
            "/tmp/a.epub",
            "/tmp/a.apk",
            "/tmp/a.7z",
            "/tmp/a.rar",
            "/tmp/a.gz",
            "/tmp/a.txt",
            "/tmp/Makefile",
        ] {
            assert!(!is_archive(Path::new(name)), "{name} should not be an archive");
        }
    }

    // === archive_uri ===

    /// The bug this guards against is a real one that has already been hit: with the host
    /// escaped only once the archive mounts and is then unreachable.
    #[test]
    fn the_uri_escapes_the_host_twice() {
        let uri = archive_uri(Path::new("/home/u/backup.zip"));

        assert_eq!(
            uri,
            "archive://file%253A%252F%252F%252Fhome%252Fu%252Fbackup.zip"
        );
        assert!(uri.contains("%253A"), "%25 is an escaped '%': {uri}");
    }

    /// The mount directory `gvfsd-fuse` creates carries exactly the host from the URI,
    /// so building one and reading it back is the round trip that has to hold. A percent
    /// in the file's own name is where a single escape would come apart.
    #[test]
    fn a_name_with_a_percent_survives_the_round_trip() {
        let archive = Path::new("/home/u/100%.zip");
        let host = archive_uri(archive)
            .strip_prefix("archive://")
            .expect("archive_uri builds the scheme")
            .to_owned();

        let mounted = Path::new(GVFS).join(format!("{MOUNT_PREFIX}{host}"));

        assert_eq!(
            enclosing_archive_under(&mounted, Path::new(GVFS)).map(|l| l.archive),
            Some(archive.to_path_buf())
        );
    }

    // === enclosing_archive_under ===

    #[test]
    fn a_path_inside_an_archive_names_the_archive() {
        let inside = Path::new(GVFS).join(BACKUP_ZIP_MOUNT).join("sub/inner.txt");

        assert_eq!(
            enclosing_archive_under(&inside, Path::new(GVFS)),
            Some(ArchiveLocation {
                archive: PathBuf::from("/home/u/backup.zip"),
                mount_root: Path::new(GVFS).join(BACKUP_ZIP_MOUNT),
            })
        );
    }

    #[test]
    fn the_archive_root_itself_counts_as_inside() {
        let root = Path::new(GVFS).join(BACKUP_ZIP_MOUNT);
        assert!(enclosing_archive_under(&root, Path::new(GVFS)).is_some());
    }

    #[test]
    fn an_ordinary_path_is_not_inside_an_archive() {
        for name in ["/home/u/backup.zip", "/home/u", "/", "/run/user/1000"] {
            assert_eq!(enclosing_archive_under(Path::new(name), Path::new(GVFS)), None);
        }
    }

    /// gvfs mounts a great many things; only the archive backend is ours.
    #[test]
    fn another_gvfs_backend_is_not_an_archive() {
        let sftp = Path::new(GVFS).join("sftp:host=example.com,user=u").join("docs");
        assert_eq!(enclosing_archive_under(&sftp, Path::new(GVFS)), None);
    }

    // === display_path_under ===

    #[test]
    fn a_path_inside_an_archive_is_shown_as_a_folder() {
        let inside = Path::new(GVFS).join(BACKUP_ZIP_MOUNT).join("sub");

        assert_eq!(
            display_path_under(&inside, Path::new(GVFS)).as_ref(),
            Path::new("/home/u/backup.zip/sub")
        );
    }

    #[test]
    fn the_archive_root_is_shown_as_the_archive_itself() {
        let root = Path::new(GVFS).join(BACKUP_ZIP_MOUNT);

        assert_eq!(
            display_path_under(&root, Path::new(GVFS)).as_ref(),
            Path::new("/home/u/backup.zip")
        );
    }

    #[test]
    fn an_ordinary_path_is_shown_unchanged() {
        let path = Path::new("/home/u/docs");
        assert_eq!(display_path_under(path, Path::new(GVFS)).as_ref(), path);
    }

    // === parent_of_under ===

    /// The point of the whole function: without it ".." at the top of an archive leads to
    /// the gvfs mount directory, which lists every mount in the session.
    #[test]
    fn leaving_an_archive_returns_to_where_the_archive_lives() {
        let root = Path::new(GVFS).join(BACKUP_ZIP_MOUNT);

        assert_eq!(parent_of_under(&root, Path::new(GVFS)), Some(PathBuf::from("/home/u")));
    }

    #[test]
    fn inside_an_archive_the_parent_is_the_ordinary_one() {
        let inner = Path::new(GVFS).join(BACKUP_ZIP_MOUNT).join("sub/deeper");

        assert_eq!(
            parent_of_under(&inner, Path::new(GVFS)),
            Some(Path::new(GVFS).join(BACKUP_ZIP_MOUNT).join("sub"))
        );
    }

    #[test]
    fn an_ordinary_directory_keeps_its_own_parent() {
        assert_eq!(
            parent_of_under(Path::new("/home/u/docs"), Path::new(GVFS)),
            Some(PathBuf::from("/home/u"))
        );
        assert_eq!(parent_of_under(Path::new("/"), Path::new(GVFS)), None);
    }

    // === transfer_block_reason_under ===

    fn sources(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn writing_into_an_archive_is_refused() {
        let target = Path::new(GVFS).join(BACKUP_ZIP_MOUNT);
        let from_outside = sources(&["/home/u/a.txt"]);

        assert_eq!(
            transfer_block_reason_under(&from_outside, &target, false, Path::new(GVFS)),
            Some(WriteBlock::CopyInto)
        );
        assert_eq!(
            transfer_block_reason_under(&from_outside, &target, true, Path::new(GVFS)),
            Some(WriteBlock::MoveInto)
        );
    }

    /// Copying out is fine; moving out is not, because the source cannot be removed.
    #[test]
    fn only_moving_out_of_an_archive_is_refused() {
        let inside = sources(&[Path::new(GVFS)
            .join(BACKUP_ZIP_MOUNT)
            .join("top.txt")
            .to_string_lossy()
            .as_ref()]);
        let target = Path::new("/home/u/docs");

        assert_eq!(
            transfer_block_reason_under(&inside, target, false, Path::new(GVFS)),
            None
        );
        assert_eq!(
            transfer_block_reason_under(&inside, target, true, Path::new(GVFS)),
            Some(WriteBlock::MoveOutOf)
        );
    }

    /// One archived file among ordinary ones is enough to refuse the move: it is the
    /// removal that cannot be done, and it would be attempted for that one.
    #[test]
    fn one_archived_source_refuses_the_whole_move() {
        let mixed = sources(&[
            "/home/u/a.txt",
            Path::new(GVFS)
                .join(BACKUP_ZIP_MOUNT)
                .join("top.txt")
                .to_string_lossy()
                .as_ref(),
        ]);

        assert_eq!(
            transfer_block_reason_under(&mixed, Path::new("/home/u/docs"), true, Path::new(GVFS)),
            Some(WriteBlock::MoveOutOf)
        );
    }

    #[test]
    fn an_ordinary_transfer_is_not_blocked() {
        let from = sources(&["/home/u/a.txt"]);

        assert_eq!(
            transfer_block_reason_under(&from, Path::new("/home/u/docs"), false, Path::new(GVFS)),
            None
        );
        assert_eq!(
            transfer_block_reason_under(&from, Path::new("/home/u/docs"), true, Path::new(GVFS)),
            None
        );
    }
}
