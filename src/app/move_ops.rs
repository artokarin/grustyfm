use gtk::prelude::*;
use gtk::ApplicationWindow;
use gtk::glib;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use tracing::{info, debug, warn, error};
use crate::file_panel::FilePanel;
use crate::progress_dialog::ProgressDialog;
use crate::copy_manager::{CopyManager, SymlinkMode};

use super::AppWindow;
use super::replace_dialog::ReplaceDecision;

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

        if !source_path.exists() {
            let message = format!("Файл или директория не существует:\n{}", source_path.display());
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                Self::show_error_dialog(&window, "Ошибка перемещения", &message);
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

        if target_path.exists() {
            if replace_all_mode {
                // Under "Заменить все" we replace without asking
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

                // The "Заменить все" button appears only when more files are still to come
                let has_more_files = index + 1 < source_paths.len();

                Self::show_replace_dialog(
                    &window,
                    &source_path,
                    &target_path,
                    "перемещения",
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
                                // Turn "Заменить все" on and move the current file
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, &source_panel_clone, &target_panel_clone, next(true));
                            },
                            ReplaceDecision::Skip => {
                                // Skip this file and move on to the next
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
        // callback onto exactly that thread. RefCell<Option<_>> is what gives a single
        // call out of an Fn closure.
        let finish = glib::thread_guard::ThreadGuard::new(RefCell::new(Some((
            continuation,
            source_panel.clone(),
            target_panel.clone(),
        ))));

        // An optimization: within one volume fs::rename() is atomic and instant
        if is_same_device(source_path, target_dir) {
            let source_path_clone = source_path.to_path_buf();
            let target_path_clone = target_path.clone();

            crate::thread_pool::spawn(move || {
                let result = std::fs::rename(&source_path_clone, &target_path_clone);
                glib::idle_add_once(move || {
                    let moved = match result {
                        Ok(()) => {
                            info!(
                                source = %source_path_clone.display(),
                                target = %target_path_clone.display(),
                                "File/directory moved via rename"
                            );
                            true
                        }
                        Err(err) => {
                            error!(
                                source = %source_path_clone.display(),
                                target = %target_path_clone.display(),
                                error = %err,
                                "rename() failed on same device"
                            );
                            false
                        }
                    };
                    Self::finish_move(&finish, moved);
                });
            });
            return;
        }

        // Across volumes it is copy + delete, with progress
        let file_name = source_path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let progress_dialog = ProgressDialog::new(
            &parent_window,
            "Перемещение файла",
            &file_name,
        );

        let progress_reporter = progress_dialog.get_reporter();
        progress_dialog.show();

        let copy_manager = CopyManager::new(progress_reporter);

        let source_path_clone = source_path.to_path_buf();

        if source_path.is_dir() {
            copy_manager.copy_directory_async(
                source_path_clone.clone(),
                target_path.clone(),
                SymlinkMode::Preserve,
                move |result| {
                    let moved = match result {
                        Ok(()) => {
                            match std::fs::remove_dir_all(&source_path_clone) {
                                Ok(()) => {
                                    info!(
                                        source = %source_path_clone.display(),
                                        target = %target_path.display(),
                                        "Directory moved (copy+delete)"
                                    );
                                    true
                                }
                                Err(err) => {
                                    warn!(
                                        source = %source_path_clone.display(),
                                        error = %err,
                                        "Directory copied but failed to remove source"
                                    );
                                    if let Err(e) = std::fs::remove_dir_all(&target_path) {
                                        warn!(
                                            path = %target_path.display(),
                                            error = %e,
                                            "Failed to remove target directory during rollback"
                                        );
                                    }
                                    false
                                }
                            }
                        }
                        Err(ref error) if error.is_cancelled() => {
                            debug!("Directory move cancelled");
                            false
                        }
                        Err(error) => {
                            error!(error = %error, "Directory move failed");
                            false
                        }
                    };
                    Self::finish_move(&finish, moved);
                }
            );
        } else {
            copy_manager.copy_file_async(
                source_path_clone.clone(),
                target_path.clone(),
                move |result| {
                    let moved = match result {
                        Ok(()) => {
                            match std::fs::remove_file(&source_path_clone) {
                                Ok(()) => {
                                    info!(
                                        source = %source_path_clone.display(),
                                        target = %target_path.display(),
                                        "File moved (copy+delete)"
                                    );
                                    true
                                }
                                Err(err) => {
                                    warn!(
                                        source = %source_path_clone.display(),
                                        error = %err,
                                        "File copied but failed to remove source"
                                    );
                                    if let Err(e) = std::fs::remove_file(&target_path) {
                                        warn!(
                                            path = %target_path.display(),
                                            error = %e,
                                            "Failed to remove target file during rollback"
                                        );
                                    }
                                    false
                                }
                            }
                        }
                        Err(ref error) if error.is_cancelled() => {
                            debug!("File move cancelled");
                            false
                        }
                        Err(error) => {
                            error!(error = %error, "File move failed");
                            false
                        }
                    };
                    Self::finish_move(&finish, moved);
                }
            );
        }
    }

    /// Finishes moving one file: refreshes the panels and continues the walk.
    ///
    /// Called from an Fn callback, so the state is pulled out with `take()` — any
    /// further call does nothing.
    #[allow(clippy::type_complexity)]
    fn finish_move(
        state: &glib::thread_guard::ThreadGuard<
            RefCell<Option<(MoveContinuation, FilePanel, FilePanel)>>,
        >,
        moved: bool,
    ) {
        let Some((continuation, source_panel, target_panel)) = state.get_ref().borrow_mut().take()
        else {
            return;
        };

        source_panel.refresh();
        target_panel.refresh();
        continuation.resume_after(moved);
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
            if tally.moved == 1 {
                "Перемещено".to_string()
            } else {
                format!("Перемещено: {}", tally.moved)
            }
        } else if tally.moved == 0 {
            "Ничего не перемещено".to_string()
        } else {
            // Every failure has its own reason, and each is already in the log
            format!("Перемещено {} из {}", tally.moved, tally.total())
        };

        if let Some(window) = target_panel.root().and_downcast::<AppWindow>() {
            window.show_toast(&message);
        }
    }
}

/// Whether source and target sit on the same device (partition).
#[cfg(unix)]
fn is_same_device(src: &Path, dst_parent: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (src.metadata(), dst_parent.metadata()) {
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
}
