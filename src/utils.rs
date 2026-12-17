// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::prelude::*;
use gtk::{gio, glib};
use tr::tr;

/// Whether the file is hidden (starts with a dot on Unix).
pub fn is_hidden_file(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()).is_some_and(is_hidden_name)
}

/// Whether a file of this name is hidden, by the Unix convention.
pub fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.')
}

/// Picks the icon for a file according to its type.
///
/// `is_broken_symlink` is a link whose target does not resolve: showing it with the
/// ordinary "text file" icon would be misleading.
pub fn get_file_icon(path: &Path, is_dir: bool, is_broken_symlink: bool) -> &'static str {
    if is_broken_symlink {
        return "dialog-warning-symbolic";
    }

    if is_dir {
        return "folder-symbolic";
    }

    if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
        match extension.to_lowercase().as_str() {
            "txt" | "md" | "readme" => "text-x-generic-symbolic",
            "rs" | "py" | "js" | "html" | "css" | "c" | "cpp" | "java" => "text-x-script-symbolic",
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "svg" => "image-x-generic-symbolic",
            "mp3" | "wav" | "ogg" | "flac" => "audio-x-generic-symbolic",
            "mp4" | "avi" | "mkv" | "mov" => "video-x-generic-symbolic",
            "pdf" => "application-pdf-symbolic",
            // Everything gvfs can open as a folder, plus the formats it cannot — those
            // are still archives to the user, they just open elsewhere.
            "zip" | "tar" | "gz" | "tgz" | "bz2" | "tbz2" | "xz" | "zst" | "cpio" | "7z"
            | "rar" => "package-x-generic-symbolic",
            _ => "text-x-generic-symbolic",
        }
    } else {
        "text-x-generic-symbolic"
    }
}

/// Whether the entry exists — without following a symbolic link.
///
/// `Path::exists` resolves the link, so to it a broken link does not exist: such a
/// link could not be picked as the source of an operation, and the name it occupied
/// did not count as a conflict, so `fs::rename` silently overwrote it.
pub fn path_exists(path: &Path) -> bool {
    crate::gfile::exists(path)
}

/// Whether both paths name one and the same filesystem object.
///
/// Objects are compared rather than paths: the very same directory can be open in the
/// two panels under different paths through a symbolic link, and a file can have a hard
/// link — comparing paths misses both cases. See [`crate::gfile::same_file`] for how
/// that is decided on a gvfs location, where there is no inode to compare.
pub fn is_same_file(a: &Path, b: &Path) -> bool {
    crate::gfile::same_file(a, b)
}

/// Whether `inner` lies inside `outer` (or is `outer` itself).
///
/// An administrator's place is compared as the folder it stands for: copying `/a` into
/// `admin:///a/b` is copying it into itself all the same. A path the user may not resolve
/// — in a folder only the administrator can enter — is compared as it is written.
pub fn is_inside(inner: &Path, outer: &Path) -> bool {
    let local = |path: &Path| crate::admin::local_of(path).unwrap_or_else(|| path.to_path_buf());
    let (inner, outer) = (local(inner), local(outer));
    match (inner.canonicalize(), outer.canonicalize()) {
        (Ok(inner), Ok(outer)) => inner.starts_with(outer),
        _ => inner.starts_with(&outer),
    }
}

/// Why a transfer into the target directory is refused.
///
/// A verdict rather than a message: the wording belongs to whoever shows it, and
/// keeping the two apart is what lets the tests below assert on the decision instead
/// of on a sentence that changes with the user's language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferBlock {
    /// The source already lies in the target directory.
    SameDirectory,
    /// The target lies inside the directory being transferred.
    IntoOwnSubtree,
}

impl TransferBlock {
    /// The explanation to show the user.
    pub fn message(self) -> String {
        match self {
            Self::SameDirectory => tr!("The source and the target are the same folder"),
            Self::IntoOwnSubtree => tr!("A folder cannot be placed inside itself"),
        }
    }
}

/// The reason these objects may not be transferred into `target_dir`.
///
/// Copying a file onto itself is not merely pointless but destructive: the target is
/// opened with truncation before the source is read, and the file is zeroed. The
/// verdict follows from the paths alone rather than from a panel's current directory,
/// which is what makes it testable without GTK.
pub fn transfer_block_reason(
    sources: &[std::path::PathBuf],
    target_dir: &Path,
) -> Option<TransferBlock> {
    for source in sources {
        if let Some(parent) = source.parent()
            && is_same_file(parent, target_dir)
        {
            return Some(TransferBlock::SameDirectory);
        }

        if crate::gfile::leads_to_dir(source) && is_inside(target_dir, source) {
            return Some(TransferBlock::IntoOwnSubtree);
        }
    }

    None
}

/// Strips null bytes so the string is safe to hand to GTK.
pub fn sanitize_string_for_gtk(input: &str) -> String {
    input.chars().filter(|&c| c != '\0').collect()
}

/// Formats a path for display in the UI.
///
/// Anything mounted through gvfs is shown as what the user asked for rather than as the
/// mount point it really is: an archive as a folder, a share as its address. See
/// [`crate::remote::display`].
pub fn format_path_for_display(path: &Path) -> String {
    sanitize_string_for_gtk(&crate::remote::display(path))
}

/// The time now, in unix seconds: what the history and the journal record.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// The `binary-sizes` setting: sizes by 1024, in KiB and MiB.
pub const BINARY_SIZES_KEY: &str = "binary-sizes";

/// Whether sizes are written by 1024 rather than by 1000: the setting, as of now. One for
/// the application — the list, the properties, the progress and the checksums write sizes
/// one way — and read wherever a size is written rather than handed down to each place.
static BINARY_SIZES: AtomicBool = AtomicBool::new(false);

/// Has sizes written as the settings say, from now on. Called once, at the application's
/// startup: its handler is connected before any panel's, so that a panel the change
/// redraws writes its sizes the new way.
pub fn follow_size_units(settings: &gio::Settings) {
    BINARY_SIZES.store(settings.boolean(BINARY_SIZES_KEY), Ordering::Relaxed);
    settings.connect_changed(Some(BINARY_SIZES_KEY), |settings, key| {
        BINARY_SIZES.store(settings.boolean(key), Ordering::Relaxed);
    });
}

/// A size in bytes as the interface writes it: "5 bytes", "1.5 kB", by 1000 as GNOME
/// counts — or by 1024 with the setting, "1.5 KiB". GLib's own, as Nautilus's: the units
/// come from GLib's catalogue and the decimal point from the locale, "1,5 КБ" in Russian.
/// It used to divide by 1024 and say "kB", with a point in every language.
pub fn format_file_size(size: u64) -> String {
    format_size_in(size, BINARY_SIZES.load(Ordering::Relaxed))
}

/// A size as the properties give it: as the list writes it, and to the byte —
/// "1.5 kB (1,500 bytes)", or for a few bytes just "5 bytes".
pub fn format_file_size_in_full(size: u64) -> String {
    let flags = glib::FormatSizeFlags::LONG_FORMAT;
    glib::format_size_full(size, flags | units(BINARY_SIZES.load(Ordering::Relaxed))).into()
}

pub fn format_size_in(size: u64, binary: bool) -> String {
    glib::format_size_full(size, units(binary)).into()
}

fn units(binary: bool) -> glib::FormatSizeFlags {
    if binary { glib::FormatSizeFlags::IEC_UNITS } else { glib::FormatSizeFlags::DEFAULT }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    // === is_hidden_file ===

    #[test]
    fn hidden_file_detected() {
        assert!(is_hidden_file(Path::new("/home/.bashrc")));
        assert!(is_hidden_file(Path::new(".hidden")));
    }

    #[test]
    fn visible_file_not_hidden() {
        assert!(!is_hidden_file(Path::new("/home/file.txt")));
        assert!(!is_hidden_file(Path::new("readme")));
    }

    #[test]
    fn root_path_not_hidden() {
        assert!(!is_hidden_file(Path::new("/")));
    }

    // === get_file_icon ===

    #[test]
    fn directory_icon() {
        assert_eq!(get_file_icon(Path::new("dir"), true, false), "folder-symbolic");
    }

    #[test]
    fn code_file_icon() {
        assert_eq!(get_file_icon(Path::new("main.rs"), false, false), "text-x-script-symbolic");
        assert_eq!(get_file_icon(Path::new("app.py"), false, false), "text-x-script-symbolic");
    }

    #[test]
    fn image_file_icon() {
        assert_eq!(get_file_icon(Path::new("photo.png"), false, false), "image-x-generic-symbolic");
        assert_eq!(get_file_icon(Path::new("pic.JPG"), false, false), "image-x-generic-symbolic");
    }

    #[test]
    fn audio_file_icon() {
        assert_eq!(get_file_icon(Path::new("song.mp3"), false, false), "audio-x-generic-symbolic");
    }

    #[test]
    fn video_file_icon() {
        assert_eq!(get_file_icon(Path::new("clip.mp4"), false, false), "video-x-generic-symbolic");
    }

    #[test]
    fn archive_file_icon() {
        assert_eq!(
            get_file_icon(Path::new("data.zip"), false, false),
            "package-x-generic-symbolic"
        );
        assert_eq!(
            get_file_icon(Path::new("data.tar"), false, false),
            "package-x-generic-symbolic"
        );
    }

    #[test]
    fn pdf_file_icon() {
        assert_eq!(get_file_icon(Path::new("doc.pdf"), false, false), "application-pdf-symbolic");
    }

    #[test]
    fn unknown_extension_icon() {
        assert_eq!(get_file_icon(Path::new("data.xyz"), false, false), "text-x-generic-symbolic");
    }

    #[test]
    fn no_extension_icon() {
        assert_eq!(get_file_icon(Path::new("Makefile"), false, false), "text-x-generic-symbolic");
    }

    #[test]
    fn broken_symlink_icon_wins_over_extension() {
        assert_eq!(get_file_icon(Path::new("a.txt"), false, true), "dialog-warning-symbolic");
        assert_eq!(get_file_icon(Path::new("dir"), true, true), "dialog-warning-symbolic");
    }

    // === path_exists ===

    #[test]
    fn path_exists_sees_broken_symlink() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::TempDir::new().unwrap();
        let link = dir.path().join("broken.link");
        symlink("/nonexistent_target_12345", &link).unwrap();

        assert!(path_exists(&link));
        assert!(!link.exists(), "premise: exists() follows the link");
    }

    #[test]
    fn path_exists_matches_exists_for_real_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"hi").unwrap();

        assert!(path_exists(&file));
        assert!(path_exists(dir.path()));
        assert!(!path_exists(&dir.path().join("nope")));
    }

    // === is_same_file / is_inside / transfer_block_reason ===

    #[cfg(unix)]
    #[test]
    fn same_file_sees_through_symlinked_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("docs");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(is_same_file(&real, &link), "one directory under two paths");
        assert!(!is_same_file(&real, tmp.path()));
    }

    #[test]
    fn is_inside_detects_subtree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outer = tmp.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        let sibling = tmp.path().join("sibling");
        std::fs::create_dir(&sibling).unwrap();

        assert!(is_inside(&inner, &outer));
        assert!(is_inside(&outer, &outer), "an exact match counts too");
        assert!(!is_inside(&sibling, &outer));

        if let (Some(admin_inner), Some(admin_outer)) =
            (crate::admin::path_of(&inner), crate::admin::path_of(&outer))
        {
            assert!(is_inside(&admin_inner, &outer), "the administrator's place is the folder");
            assert!(is_inside(&inner, &admin_outer));
            assert!(!is_inside(&sibling, &admin_outer));
        }
    }

    #[test]
    fn is_inside_reads_a_path_it_cannot_resolve_as_written() {
        assert!(is_inside(Path::new("/nonexistent/a/b"), Path::new("/nonexistent/a")));
        assert!(!is_inside(Path::new("/nonexistent/ab"), Path::new("/nonexistent/a")));
    }

    #[test]
    fn block_reason_for_file_from_target_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();

        assert_eq!(transfer_block_reason(&[file], tmp.path()), Some(TransferBlock::SameDirectory));
    }

    #[test]
    fn block_reason_absent_for_other_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();

        assert_eq!(transfer_block_reason(&[file], &target), None);
    }

    #[test]
    fn block_reason_for_directory_into_own_subtree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outer = tmp.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();

        assert_eq!(transfer_block_reason(&[outer], &inner), Some(TransferBlock::IntoOwnSubtree));
    }

    #[test]
    fn block_reason_absent_for_sibling_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source_dir = tmp.path().join("src/data");
        std::fs::create_dir_all(&source_dir).unwrap();
        let target = tmp.path().join("dst");
        std::fs::create_dir(&target).unwrap();

        assert_eq!(transfer_block_reason(&[source_dir], &target), None);
    }

    // === sanitize_string_for_gtk ===

    #[test]
    fn sanitize_removes_null_bytes() {
        assert_eq!(sanitize_string_for_gtk("he\0llo"), "hello");
        assert_eq!(sanitize_string_for_gtk("\0\0"), "");
    }

    #[test]
    fn sanitize_preserves_normal_string() {
        assert_eq!(sanitize_string_for_gtk("hello world"), "hello world");
        // Deliberately non-ASCII: the function walks chars, and multi-byte ones are
        // exactly where a byte-wise filter would corrupt the string.
        assert_eq!(sanitize_string_for_gtk("Привет"), "Привет");
    }

    // === format_path_for_display ===

    #[test]
    fn format_path_normal() {
        assert_eq!(format_path_for_display(Path::new("/home/user")), "/home/user");
    }

    // === format_size_in ===
    //
    // In English, GLib's own msgids: a process starts in the "C" locale and only GTK's
    // initialisation moves it out of there, which never runs under `cargo test`. So these
    // hold on a machine with GLib's Russian catalogue too. GLib puts a no-break space
    // between the number and the unit.

    #[test]
    fn a_few_bytes_are_counted_in_bytes() {
        assert_eq!(format_size_in(0, false), "0 bytes");
        assert_eq!(format_size_in(1, false), "1 byte");
        assert_eq!(format_size_in(999, false), "999 bytes");
        assert_eq!(format_size_in(1023, true), "1023 bytes");
    }

    #[test]
    fn sizes_are_counted_by_1000_as_gnome_counts_them() {
        assert_eq!(format_size_in(1000, false), "1.0\u{a0}kB");
        assert_eq!(format_size_in(1024, false), "1.0\u{a0}kB");
        assert_eq!(format_size_in(1_500_000, false), "1.5\u{a0}MB");
        assert_eq!(format_size_in(1_073_741_824, false), "1.1\u{a0}GB");
        assert_eq!(format_size_in(3_000_000_000_000, false), "3.0\u{a0}TB");
    }

    #[test]
    fn or_by_1024_in_binary_units() {
        assert_eq!(format_size_in(1536, true), "1.5\u{a0}KiB");
        assert_eq!(format_size_in(1_073_741_824, true), "1.0\u{a0}GiB");
    }
}

/// A variable the GUI tests set to hold the application to a pace, or to the home's
/// wastebasket (`GRUSTYFM_TEST_*`). Read in a debug build — what the tests run — and in no
/// other: one left in someone's environment slowed every copy of a release build down, or
/// hid every disk's wastebasket from it.
pub fn test_hook(name: &str) -> Option<String> {
    if cfg!(debug_assertions) { std::env::var(name).ok() } else { None }
}

/// What the tests of the walks over a tree share: a tree deeper than a walk by recursion
/// can go, and a thread to walk it on.
#[cfg(test)]
pub mod deep {
    use std::path::{Path, PathBuf};

    /// How deep: a walk by recursion overflowed [`on_a_small_stack`]'s stack well before,
    /// and `a/` this many times keeps the path under `PATH_MAX`.
    pub const DEPTH: usize = 1500;

    /// A chain of [`DEPTH`] folders `a/a/…/a` under `root`, a file at the bottom; the top
    /// one is handed back.
    pub fn tree(root: &Path) -> PathBuf {
        let mut bottom = root.join("a");
        for _ in 1..DEPTH {
            bottom.push("a");
        }
        std::fs::create_dir_all(&bottom).unwrap();
        std::fs::write(bottom.join("leaf.txt"), b"leaf").unwrap();
        root.join("a")
    }

    /// Runs `work` on a thread with a stack of 256 KB, and hands back what it gives.
    pub fn on_a_small_stack<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(work)
            .unwrap()
            .join()
            .expect("the walk failed on its thread")
    }
}
