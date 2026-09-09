use gtk::prelude::*;
use gtk::ApplicationWindow;
use gtk::glib;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tr::tr;
use tracing::{info, debug, warn, error};
use crate::file_panel::FilePanel;
use crate::progress_dialog::OperationOutcome;
use crate::copy_plan::SymlinkMode;

use super::AppWindow;
use super::replace_dialog::{ConflictOperation, ReplaceDecision};

/// How one file fared.
///
/// `SourceLeftBehind` is deliberately not a plain failure: the data reached the target
/// and is still there. Only the source could not be cleared away, and the user has to
/// be told which copy is which.
enum MoveOutcome {
    Moved,
    Failed,
    /// The user interrupted this file. Unlike a failure, that is an answer about the
    /// whole operation, so the walk over the remaining files stops too.
    Cancelled,
    SourceLeftBehind { source: PathBuf, error: String },
}

/// What became of the source directory or file after a successful cross-volume copy.
enum SourceRemoval {
    /// The source is gone: the move is complete.
    Removed,
    /// The copy is in place, but the source could not be removed.
    Failed(std::io::Error),
}

/// Removes the source once its contents have been copied elsewhere.
///
/// Split out of the GTK callback so the awkward case is an ordinary unit test: a source
/// directory that can be emptied but not unlinked, because its *parent* is read-only.
///
/// The target is never touched here, and that is the whole point. `remove_dir_all` is
/// not atomic — it can delete every entry and still fail to unlink the directory
/// itself — so a failure says nothing about the source tree still being whole. Deleting
/// the freshly made copy on this path used to destroy the last remaining copy of the
/// data.
fn remove_moved_source(source: &Path) -> SourceRemoval {
    let removed = if source.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir_all(source)
    } else {
        std::fs::remove_file(source)
    };

    match removed {
        Ok(()) => SourceRemoval::Removed,
        Err(error) => SourceRemoval::Failed(error),
    }
}

/// The outcomes of the files walked so far.
///
/// The continuation chain is linear — each step takes the state and hands on the next
/// one — so the counters simply travel along with it, with no shared cell. They exist
/// so that the end of the walk shows one toast rather than one per file.
#[derive(Clone, Copy, Default)]
struct MoveTally {
    moved: usize,
    failed: usize,
}

impl MoveTally {
    fn total(&self) -> usize {
        self.moved + self.failed
    }
}

/// The state of the walk over the file list, resumed once a move has finished.
///
/// Moving is asynchronous, so the next file must not be started right after launching
/// the previous one: across volumes that would open one progress dialog per file and
/// run every copy at once.
struct MoveContinuation {
    source_paths: Vec<PathBuf>,
    target_dir: PathBuf,
    source_panel: FilePanel,
    target_panel: FilePanel,
    next_index: usize,
    replace_all_mode: bool,
    tally: MoveTally,
}

impl MoveContinuation {
    /// Continues the walk without touching the counters: the file was skipped, not moved.
    fn resume(self) {
        AppWindow::process_move_files_sequentially(
            self.source_paths,
            self.target_dir,
            self.source_panel,
            self.target_panel,
            self.next_index,
            self.replace_all_mode,
            self.tally,
        );
    }

    /// Continues the walk, recording how the current file fared.
    fn resume_after(mut self, moved: bool) {
        if moved {
            self.tally.moved += 1;
        } else {
            self.tally.failed += 1;
        }
        self.resume();
    }
}

impl AppWindow {
    pub(crate) fn move_files_multiple(source_paths: &[std::path::PathBuf], target_dir: &Path, source_panel: &FilePanel, target_panel: &FilePanel) {
        Self::process_move_files_sequentially(
            source_paths.to_vec(),
            target_dir.to_path_buf(),
            source_panel.clone(),
            target_panel.clone(),
            0,
            false,
            MoveTally::default(),
        );
    }

    fn process_move_files_sequentially(
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        source_panel: FilePanel,
        target_panel: FilePanel,
        index: usize,
        replace_all_mode: bool,
        tally: MoveTally,
    ) {
        if index >= source_paths.len() {
            // Every file is done — the one place where the whole outcome is visible
            Self::report_move_result(&target_panel, tally);
            return;
        }

        let source_path = source_paths[index].clone();

        // The parent window
        let parent_window = target_panel
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok())
            .or_else(|| {
                target_panel
                    .ancestor(gtk::Window::static_type())
                    .and_then(|w| w.downcast::<gtk::Window>().ok())
            });

        // The state that carries us to the next file
        let continuation = |replace_all_mode: bool| MoveContinuation {
            source_paths: source_paths.clone(),
            target_dir: target_dir.clone(),
            source_panel: source_panel.clone(),
            target_panel: target_panel.clone(),
            next_index: index + 1,
            replace_all_mode,
            tally,
        };

        if !crate::utils::path_exists(&source_path) {
            let message = tr!("The file or directory does not exist:\n{}", source_path.display());
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                Self::show_error_dialog(&window, &tr!("Move error"), &message);
            }
            continuation(replace_all_mode).resume();
            return;
        }

        // file_name() is empty only for the root and for paths ending in "..";
        // there is nowhere to move those, so they are skipped
        let Some(file_name) = source_path.file_name() else {
            warn!(path = %source_path.display(), "Skipping: could not work out the file name");
            continuation(replace_all_mode).resume();
            return;
        };
        let target_path = target_dir.join(file_name);

        if crate::utils::path_exists(&target_path) {
            if replace_all_mode {
                // Under "Replace all" we replace without asking
                Self::perform_move_operation(&source_path, &target_dir, &source_panel, &target_panel, continuation(true));
                return;
            }

            // Show the replacement dialog
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                let source_path_clone = source_path.clone();
                let target_dir_clone = target_dir.clone();
                let source_panel_clone = source_panel.clone();
                let target_panel_clone = target_panel.clone();
                let source_paths_clone = source_paths.clone();

                // The "Replace all" button appears only when more files are still to come
                let has_more_files = index + 1 < source_paths.len();

                Self::show_replace_dialog(
                    &window,
                    &source_path,
                    &target_path,
                    ConflictOperation::Move,
                    has_more_files,
                    move |replace_decision| {
                        // An Fn callback, so the state is rebuilt on every call
                        let next = |replace_all_mode: bool| MoveContinuation {
                            source_paths: source_paths_clone.clone(),
                            target_dir: target_dir_clone.clone(),
                            source_panel: source_panel_clone.clone(),
                            target_panel: target_panel_clone.clone(),
                            next_index: index + 1,
                            replace_all_mode,
                            tally,
                        };

                        match replace_decision {
                            ReplaceDecision::Replace => {
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone, next(false));
                            },
                            ReplaceDecision::ReplaceAll => {
                                // Turn "Replace all" on and move the current file
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone, next(true));
                            },
                            ReplaceDecision::Skip => {
                                // Skip this file and move on to the next
                                next(false).resume();
                            },
                            ReplaceDecision::Merge => {
                                // Never offered for a move: see `can_merge` in
                                // replace_dialog.rs. Skipping is the safe reading.
                                warn!("Merge is not offered for a move; skipping");
                                next(false).resume();
                            },
                            ReplaceDecision::Cancel => {
                                // Abandon the whole operation
                                debug!("Move cancelled by user");
                            }
                        }
                    }
                );
            }
            return;
        }

        // No conflict, so just move it
        Self::perform_move_operation(&source_path, &target_dir, &source_panel, &target_panel, continuation(replace_all_mode));
    }

    // Carries out one move.
    //
    // `continuation` resumes the walk over the list and is called exactly once — after
    // the move has actually finished, not right after it was launched.
    fn perform_move_operation(
        source_path: &Path,
        target_dir: &Path,
        source_panel: &FilePanel,
        target_panel: &FilePanel,
        continuation: MoveContinuation,
    ) {
        let parent_window = target_panel
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok())
            .or_else(|| {
                target_panel
                    .ancestor(gtk::Window::static_type())
                    .and_then(|w| w.downcast::<gtk::Window>().ok())
            });

        let parent_window = match parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
            Some(window) => window,
            None => {
                // Carry on with the walk: the rest of the list would be lost in silence
                warn!("Failed to get parent window for move operation");
                continuation.resume();
                return;
            }
        };

        // file_name() was already checked by the caller
        let Some(file_name) = source_path.file_name() else {
            warn!(path = %source_path.display(), "Skipping: could not work out the file name");
            continuation.resume();
            return;
        };
        let target_path = target_dir.join(file_name);

        // Completion callbacks have to be Send (they go to the thread pool), while the
        // panels and the walk state are Rc. ThreadGuard makes them Send by allowing
        // access only from the creating thread; idle_add_once is what delivers the
        // callback onto exactly that thread.
        let finish = glib::thread_guard::ThreadGuard::new((
            continuation,
            source_panel.clone(),
            target_panel.clone(),
        ));

        // An optimization: within one volume fs::rename() is atomic and instant
        if is_same_device(source_path, target_dir) {
            let source_path_clone = source_path.to_path_buf();
            let target_path_clone = target_path.clone();

            crate::thread_pool::spawn(move || {
                let result = std::fs::rename(&source_path_clone, &target_path_clone);
                glib::idle_add_once(move || {
                    let outcome = match result {
                        Ok(()) => {
                            info!(
                                source = %source_path_clone.display(),
                                target = %target_path_clone.display(),
                                "File/directory moved via rename"
                            );
                            MoveOutcome::Moved
                        }
                        Err(err) => {
                            error!(
                                source = %source_path_clone.display(),
                                target = %target_path_clone.display(),
                                error = %err,
                                "rename() failed on same device"
                            );
                            MoveOutcome::Failed
                        }
                    };
                    Self::finish_move(finish, outcome);
                });
            });
            return;
        }

        // Across volumes it is copy + delete, with progress. The copy goes through the
        // very same plan and executor as F5, so a link is moved as a link, an empty
        // directory survives, and permissions come across.
        let dialog = Rc::new(crate::progress_dialog::MultiFileProgressDialog::new(
            &parent_window,
            &tr!("Moving a file"),
        ));
        dialog.show();

        let dialog_for_plan = glib::thread_guard::ThreadGuard::new(Rc::clone(&dialog));
        let dialog_for_done = glib::thread_guard::ThreadGuard::new(Rc::clone(&dialog));
        let source_path_clone = source_path.to_path_buf();
        let target_path_clone = target_path.clone();

        crate::copy_manager::copy_async(
            vec![source_path.to_path_buf()],
            target_dir.to_path_buf(),
            SymlinkMode::Preserve,
            Vec::new(),
            move |plan| {
                let dialog = dialog_for_plan.get_ref();
                dialog.set_files(&plan.file_display_names());
                dialog.get_reporter()
            },
            move |copy_outcome| {
                let outcome = match copy_outcome.result {
                    Ok(()) => match remove_moved_source(&source_path_clone) {
                        SourceRemoval::Removed => {
                            info!(
                                source = %source_path_clone.display(),
                                target = %target_path_clone.display(),
                                "Moved across volumes (copy+delete)"
                            );
                            MoveOutcome::Moved
                        }
                        SourceRemoval::Failed(err) => {
                            warn!(
                                source = %source_path_clone.display(),
                                error = %err,
                                "Copied but failed to remove the source; keeping the copy"
                            );
                            MoveOutcome::SourceLeftBehind {
                                source: source_path_clone.clone(),
                                error: err.to_string(),
                            }
                        }
                    },
                    Err(ref error) if error.is_cancelled() => {
                        debug!("Move cancelled");
                        MoveOutcome::Cancelled
                    }
                    Err(ref error) => {
                        error!(error = %error, "Move failed");
                        MoveOutcome::Failed
                    }
                };

                // On success the window goes at once: the walk carries straight on to
                // the next file, and a dialog waiting to be dismissed would have the
                // next one stack on top of it. Anything the user needs to read keeps
                // its window, and those outcomes end the walk.
                let dialog = dialog_for_done.get_ref();
                match &outcome {
                    MoveOutcome::Moved => dialog.window().close(),
                    MoveOutcome::Cancelled => dialog.finish(OperationOutcome::Cancelled),
                    MoveOutcome::SourceLeftBehind { error, .. } => {
                        dialog.finish(OperationOutcome::Failed(error.clone()))
                    }
                    MoveOutcome::Failed => {
                        let message = match copy_outcome.result {
                            Err(ref error) => error.to_string(),
                            Ok(()) => String::new(),
                        };
                        dialog.finish(OperationOutcome::Failed(message))
                    }
                }

                Self::finish_move(finish, outcome);
            },
        );
    }

    /// Finishes moving one file: refreshes the panels and continues the walk.
    fn finish_move(
        state: glib::thread_guard::ThreadGuard<(MoveContinuation, FilePanel, FilePanel)>,
        outcome: MoveOutcome,
    ) {
        let (continuation, source_panel, target_panel) = state.into_inner();

        source_panel.refresh();
        target_panel.refresh();

        // A half-done move is the one outcome the end-of-walk toast cannot express: it
        // has to name the path that was left behind, and it has to say so while the
        // user can still connect it to the file they picked.
        if let MoveOutcome::SourceLeftBehind { source, error } = &outcome {
            let message = tr!(
                "The data was copied, but the original \"{}\" could not be removed:\n\n{}\n\nBoth copies are still on disk.",
                source.display(),
                error
            );
            if let Some(window) = target_panel.root().and_downcast::<AppWindow>() {
                Self::show_error_dialog(&window, &tr!("Move error"), &message);
            }
        }

        // Cancelling is an answer about the whole operation, not just this file: the
        // walk stops and reports what it managed before that.
        if matches!(outcome, MoveOutcome::Cancelled) {
            let tally = continuation.tally;
            Self::report_move_result(&target_panel, tally);
            return;
        }

        continuation.resume_after(matches!(outcome, MoveOutcome::Moved));
    }

    /// The outcome of the whole operation, in one toast.
    ///
    /// Shown at the end of the walk rather than per file. Nothing is said when the walk
    /// came to nothing: the user cancelled or skipped everything, and there is nothing
    /// to report.
    fn report_move_result(target_panel: &FilePanel, tally: MoveTally) {
        if tally.total() == 0 {
            return;
        }

        let message = if tally.failed == 0 {
            tr!("{n} item moved" | "{n} items moved" % tally.moved)
        } else if tally.moved == 0 {
            tr!("Nothing was moved")
        } else {
            // Every failure has its own reason, and each is already in the log
            tr!("Moved {} of {}", tally.moved, tally.total())
        };

        if let Some(window) = target_panel.root().and_downcast::<AppWindow>() {
            window.show_toast(&message);
        }
    }
}

/// Whether source and target sit on the same device (partition).
///
/// The source is measured with `symlink_metadata`: `metadata` would resolve a symbolic
/// link and report the device of whatever it points at. A link into another filesystem
/// then looked like a cross-device move even inside one directory, and the copy+delete
/// branch replaced the link with a copy of its target before deleting the original.
#[cfg(unix)]
fn is_same_device(src: &Path, dst_parent: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (src.symlink_metadata(), dst_parent.metadata()) {
        (Ok(s), Ok(d)) => s.dev() == d.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_same_device(_src: &Path, _dst_parent: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn same_device_in_tmpdir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("test.txt");
        std::fs::write(&file, "hello").unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir(&sub).unwrap();

        assert!(is_same_device(&file, &sub));
    }

    #[cfg(unix)]
    #[test]
    fn same_device_nonexistent_returns_false() {
        let tmp = tempfile::TempDir::new().unwrap();
        let nonexistent = tmp.path().join("no_such_file");
        assert!(!is_same_device(&nonexistent, tmp.path()));
    }

    /// A broken link has no target to resolve, so `metadata()` used to fail here and
    /// report "different devices" for a move that is really a plain rename.
    #[cfg(unix)]
    #[test]
    fn same_device_sees_a_broken_symlink_as_local() {
        let tmp = tempfile::TempDir::new().unwrap();
        let link = tmp.path().join("broken.link");
        std::os::unix::fs::symlink("/nonexistent_target_12345", &link).unwrap();

        assert!(is_same_device(&link, tmp.path()));
    }

    // === remove_moved_source ===

    #[test]
    fn remove_moved_source_deletes_a_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"data").unwrap();

        assert!(matches!(remove_moved_source(&file), SourceRemoval::Removed));
        assert!(!file.exists());
    }

    #[test]
    fn remove_moved_source_deletes_a_directory_tree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"data").unwrap();

        assert!(matches!(remove_moved_source(&dir), SourceRemoval::Removed));
        assert!(!dir.exists());
    }

    /// A symbolic link to a directory must be unlinked, not walked into: `remove_dir_all`
    /// refuses it, and the tree it points at is not ours to delete.
    #[cfg(unix)]
    #[test]
    fn remove_moved_source_unlinks_a_symlink_without_touching_its_target() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("keep.txt"), b"keep").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(matches!(remove_moved_source(&link), SourceRemoval::Removed));
        assert!(link.symlink_metadata().is_err());
        assert!(real.join("keep.txt").exists(), "the link's target was deleted");
    }

    /// The scenario behind the rollback that used to destroy the last copy: the source
    /// directory can be emptied, but its read-only parent will not let it be unlinked.
    /// Whatever happens, this function must not report success — and must not be given
    /// the target to delete.
    #[cfg(unix)]
    #[test]
    fn remove_moved_source_reports_failure_when_the_parent_is_read_only() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let parent = tmp.path().join("locked");
        std::fs::create_dir(&parent).unwrap();
        let source = parent.join("src");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("a.txt"), b"data").unwrap();

        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        let outcome = remove_moved_source(&source);
        // Restore write access before the assertions, so a failure still leaves a
        // removable temporary directory behind.
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            matches!(outcome, SourceRemoval::Failed(_)),
            "emptying the directory is not removing it"
        );
    }
}
