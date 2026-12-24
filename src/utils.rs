// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::prelude::*;
use gtk::{gio, glib};
use tr::tr;

use crate::file_entry::Named;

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

/// Whether both paths name one and the same filesystem object.
///
/// Objects are compared rather than paths: the very same directory can be open in the
/// two panels under different paths through a symbolic link, and a file can have a hard
/// link — comparing paths misses both cases. See [`crate::gfile::same_file`] for how
/// that is decided on a gvfs location, where there is no inode to compare.
pub fn is_same_file(a: &Path, b: &Path, cancellable: &gio::Cancellable) -> bool {
    crate::gfile::same_file(a, b, cancellable)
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

/// Asks the disk whether a transfer goes where the files are already, or into one of them.
///
/// About the folders and not about each file: the files marked in a panel are in one folder, as a
/// rule, and what is known of it is known of them all. Asked file by file, F5 of two thousand
/// photographs on a phone was four thousand requests as its dialog opened, as many for every edit
/// of the path, and as many again for the button.
pub struct Whereabouts<'a> {
    cancellable: &'a gio::Cancellable,
    /// Whether two folders are one.
    same: HashMap<(PathBuf, PathBuf), bool>,
    /// Folders with every link on the way resolved; `None` for one that cannot be.
    real: HashMap<PathBuf, Option<PathBuf>>,
}

impl<'a> Whereabouts<'a> {
    pub fn new(cancellable: &'a gio::Cancellable) -> Self {
        Self { cancellable, same: HashMap::new(), real: HashMap::new() }
    }

    /// Whether `source` is in the folder `target_dir`.
    ///
    /// Copying a file onto itself is not merely pointless but destructive: the target is
    /// opened with truncation before the source is read, and the file is zeroed.
    pub fn already_in(&mut self, source: &Path, target_dir: &Path) -> bool {
        let Some(folder) = source.parent() else { return false };
        let cancellable = self.cancellable;
        *self
            .same
            .entry((folder.to_path_buf(), target_dir.to_path_buf()))
            .or_insert_with(|| is_same_file(folder, target_dir, cancellable))
    }

    /// Whether `target_dir` lies inside `folder`, or is it. `folder` is one itself, not a link
    /// to one: that goes as a link, and may go anywhere.
    ///
    /// An administrator's place is compared as the folder it stands for: copying `/a` into
    /// `admin:///a/b` is copying it into itself all the same. A path the user may not resolve
    /// — in a folder only the administrator can enter — is compared as it is written.
    pub fn inside(&mut self, target_dir: &Path, folder: &Path) -> bool {
        let local =
            |path: &Path| crate::admin::local_of(path).unwrap_or_else(|| path.to_path_buf());
        let (target_dir, folder) = (local(target_dir), local(folder));
        let real_folder = match (folder.parent(), folder.file_name()) {
            (Some(above), Some(name)) => self.real(above).map(|above| above.join(name)),
            _ => self.real(&folder),
        };
        match (self.real(&target_dir), real_folder) {
            (Some(target_dir), Some(folder)) => target_dir.starts_with(folder),
            _ => target_dir.starts_with(&folder),
        }
    }

    fn real(&mut self, folder: &Path) -> Option<PathBuf> {
        if !self.real.contains_key(folder) {
            let real = crate::gfile::real_path(folder, self.cancellable).ok();
            self.real.insert(folder.to_path_buf(), real);
        }
        self.real[folder].clone()
    }
}

/// The reason these files may not be transferred into `target_dir`.
///
/// The verdict follows from the files alone rather than from a panel's current directory, which
/// is what makes it testable without GTK. Whether one is a folder is its row's word; the disk is
/// asked only of a file no row told of.
pub fn transfer_block_reason(
    sources: &[Named],
    target_dir: &Path,
    cancellable: &gio::Cancellable,
) -> Option<TransferBlock> {
    let mut whereabouts = Whereabouts::new(cancellable);
    if sources.iter().any(|source| whereabouts.already_in(&source.path, target_dir)) {
        return Some(TransferBlock::SameDirectory);
    }
    sources
        .iter()
        .any(|source| source.is_folder(cancellable) && whereabouts.inside(target_dir, &source.path))
        .then_some(TransferBlock::IntoOwnSubtree)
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

/// Whether sizes are written by 1024 now: what else counts in them counts as they do.
pub fn binary_sizes() -> bool {
    BINARY_SIZES.load(Ordering::Relaxed)
}

/// A size in bytes as the interface writes it: "5 bytes", "1.5 kB", by 1000 as GNOME
/// counts — or by 1024 with the setting, "1.5 KiB". GLib's own, as Nautilus's: the units
/// come from GLib's catalogue and the decimal point from the locale, "1,5 КБ" in Russian.
/// It used to divide by 1024 and say "kB", with a point in every language.
pub fn format_file_size(size: u64) -> String {
    format_size_in(size, binary_sizes())
}

/// A size as the properties give it: as the list writes it, and to the byte —
/// "1.5 kB (1,500 bytes)", or for a few bytes just "5 bytes".
pub fn format_file_size_in_full(size: u64) -> String {
    let flags = glib::FormatSizeFlags::LONG_FORMAT;
    glib::format_size_full(size, flags | units(binary_sizes())).into()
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

    // === is_same_file / is_inside / transfer_block_reason ===

    #[cfg(unix)]
    #[test]
    fn same_file_sees_through_symlinked_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("docs");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(
            is_same_file(&real, &link, &crate::gfile::never()),
            "one directory under two paths"
        );
        assert!(!is_same_file(&real, tmp.path(), &crate::gfile::never()));
    }

    fn inside(inner: &Path, outer: &Path) -> bool {
        Whereabouts::new(&crate::gfile::never()).inside(inner, outer)
    }

    #[test]
    fn a_folder_is_inside_the_ones_above_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outer = tmp.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        let sibling = tmp.path().join("sibling");
        std::fs::create_dir(&sibling).unwrap();

        assert!(inside(&inner, &outer));
        assert!(inside(&outer, &outer), "an exact match counts too");
        assert!(!inside(&sibling, &outer));

        // Through a link on the way, to either.
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(tmp.path(), &link).unwrap();
        assert!(inside(&link.join("outer/inner"), &outer));
        assert!(inside(&inner, &link.join("outer")));
        assert!(!inside(&link.join("sibling"), &outer));

        if let (Some(admin_inner), Some(admin_outer)) =
            (crate::admin::path_of(&inner), crate::admin::path_of(&outer))
        {
            assert!(inside(&admin_inner, &outer), "the administrator's place is the folder");
            assert!(inside(&inner, &admin_outer));
            assert!(!inside(&sibling, &admin_outer));
        }
    }

    #[test]
    fn a_path_that_cannot_be_resolved_is_read_as_written() {
        assert!(inside(Path::new("/nonexistent/a/b"), Path::new("/nonexistent/a")));
        assert!(!inside(Path::new("/nonexistent/ab"), Path::new("/nonexistent/a")));
    }

    /// However many files are marked, the disk is asked of the folder they are in: for each of
    /// them it was two requests, and F5 on a server waited for them all.
    #[test]
    fn what_is_asked_does_not_grow_with_the_number_of_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let asked = |count: usize| {
            let sources: Vec<Named> = (0..count)
                .map(|n| Named {
                    path: tmp.path().join(format!("{n}")),
                    name: format!("{n}"),
                    folder: Some(n % 2 == 0),
                })
                .collect();
            let before = crate::gfile::asked::count();
            assert_eq!(transfer_block_reason(&sources, &target, &crate::gfile::never()), None);
            crate::gfile::asked::count() - before
        };
        assert_eq!(asked(500), asked(2));
    }

    #[test]
    fn block_reason_for_file_from_target_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();

        assert_eq!(
            transfer_block_reason(&[Named::by_path(file)], tmp.path(), &crate::gfile::never()),
            Some(TransferBlock::SameDirectory)
        );
    }

    #[test]
    fn block_reason_absent_for_other_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();

        assert_eq!(
            transfer_block_reason(&[Named::by_path(file)], &target, &crate::gfile::never()),
            None
        );
    }

    #[test]
    fn block_reason_for_directory_into_own_subtree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outer = tmp.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();

        assert_eq!(
            transfer_block_reason(&[Named::by_path(outer)], &inner, &crate::gfile::never()),
            Some(TransferBlock::IntoOwnSubtree)
        );
    }

    #[test]
    fn block_reason_absent_for_sibling_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source_dir = tmp.path().join("src/data");
        std::fs::create_dir_all(&source_dir).unwrap();
        let target = tmp.path().join("dst");
        std::fs::create_dir(&target).unwrap();

        assert_eq!(
            transfer_block_reason(&[Named::by_path(source_dir)], &target, &crate::gfile::never()),
            None
        );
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
