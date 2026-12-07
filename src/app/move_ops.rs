// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;
use gtk::ApplicationWindow;
use gtk::glib;
use gtk::glib::subclass::prelude::*;
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{info, debug, warn, error};
use crate::file_panel::FilePanel;
use crate::progress_dialog::OperationOutcome;
use crate::copy_plan::SymlinkMode;
use crate::copy_manager::WriteMode;

use super::AppWindow;
use super::copy_ops::ExistingDir;
use super::transfer_dialog::Transfer;
use crate::destination::Arrival;
use crate::journal::Journalled;
use super::replace_dialog::{ConflictOperation, ReplaceDecision};

/// Whether F6 moves at once, and Shift+F6 asks through the dialog — or the other way.
pub(crate) const MOVE_AT_ONCE_KEY: &str = "move-at-once";

/// How one file fared.
///
/// `SourceLeftBehind` is deliberately not a plain failure: the data reached the target
/// and is still there. Only the source could not be cleared away, and the user has to
/// be told which copy is which.
enum MoveOutcome {
    Moved,
    /// Failed, with the sentence to put in front of the user where there is one.
    ///
    /// The cross-volume path passes `None`: its progress dialog shows the error itself
    /// through `OperationOutcome::Failed`. The rename path has no window of any kind,
    /// which is exactly why "Replace" on a folder used to end as "Nothing was moved" and
    /// nothing else at all.
    Failed(Option<String>),
    /// The user interrupted this file. Unlike a failure, that is an answer about the
    /// whole operation, so the walk over the remaining files stops too.
    Cancelled,
    SourceLeftBehind { source: PathBuf, error: String },
}

/// What the disk says about one move, as far as picking a mechanism goes.
///
/// A struct rather than five positional arguments: four of the five are booleans, and a
/// transposed pair would be invisible both at the call site and in the table test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MoveSituation {
    target_exists: bool,
    /// Meaningful only when `target_exists`.
    target_is_dir: bool,
    source_is_dir: bool,
    /// One `id::filesystem` on both sides, so a native move is possible.
    same_filesystem: bool,
    existing_dir: ExistingDir,
}

impl MoveSituation {
    /// Reads the facts off the disk.
    ///
    /// Every one of them without following links, because a link is its own kind of
    /// object: a link to a folder sitting at the destination is a **file** here. A move
    /// swaps it whole, and merging into whatever it points at — possibly far outside the
    /// target folder — is never what was asked for. The conflict dialog describes it the
    /// same way, and for the same reason.
    fn look_at(
        source: &Path,
        target: &Path,
        target_dir: &Path,
        existing_dir: ExistingDir,
    ) -> Self {
        use crate::gfile::{self, Kind};
        let target_info = gfile::query(target, false, None);
        Self {
            target_exists: target_info.is_ok(),
            target_is_dir: target_info.is_ok_and(|info| info.kind == Kind::Dir),
            source_is_dir: gfile::is_dir(source),
            same_filesystem: gfile::same_filesystem(source, target_dir),
            existing_dir,
        }
    }
}

/// What `source` is called once it has been moved where `arrival` says: the name given
/// there, if one is, and otherwise as follows.
///
/// A move within one filesystem is the backend's own and keeps the object as it is. On
/// Google Drive that means the id the path ends in: gvfs recognises it as the object being
/// moved and leaves its title alone, which is what Nautilus relies on too (measured by
/// `gvfs_probe` on a real Drive). Anything else goes through the copy engine,
/// which names what it creates the way the plan does
/// ([`crate::copy_plan::arrival_name`]) — an id would arrive on the local disk as the
/// file's name. The filesystem test is the one [`MoveSituation::look_at`] decides the
/// mechanism by, so the name and the mechanism cannot disagree; it is asked only where
/// the two names differ, which off Google Drive is nowhere.
fn moved_name(source: &Path, arrival: &Arrival) -> Option<std::ffi::OsString> {
    if let Some(name) = &arrival.rename {
        return Some(name.clone());
    }
    let target_dir = arrival.folder.as_path();
    let name = source.file_name()?;
    let arrival = crate::copy_plan::arrival_name(source, None)?;
    if arrival != name && crate::gfile::same_filesystem(source, target_dir) {
        Some(name.to_os_string())
    } else {
        Some(arrival)
    }
}

/// Why a move was not attempted at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveRefusal {
    /// A folder onto a file that is already there.
    DirectoryOntoFile,
    /// A file, or a link, onto a folder that is already there.
    FileOntoDirectory,
}

impl MoveRefusal {
    /// Whole sentences, one per case, each naming a way out: a message assembled from a
    /// frame and a noun cannot be translated into a language that inflects.
    fn message(self, target: &Path) -> String {
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        match self {
            Self::DirectoryOntoFile => tr!(
                "\"{}\" in the target folder is a file, and a folder cannot take its place. Remove the file first, or move the folder under another name.",
                name
            ),
            Self::FileOntoDirectory => tr!(
                "\"{}\" in the target folder is a folder, and a file cannot take its place. Remove the folder first, or move the file under another name.",
                name
            ),
        }
    }
}

/// How one move is actually carried out.
///
/// `replace_existing_dir` is the same idea as `copy_async`'s `replace_dirs`, and it is the
/// same list on both paths: there is a real directory at the destination and it is to be
/// taken aside first. It is never set for a file — `DisplacedDirs` would move the file
/// aside and delete it for nothing: replacing a file is what the copy and the move do
/// anyway.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveMechanism {
    /// `fs::rename`: instant and atomic, and it replaces a file or a link on its own.
    Rename { replace_existing_dir: bool },
    /// The copy plan and the copy engine, then `remove_moved_source`.
    CopyThenDelete { replace_existing_dir: bool },
    /// The two sides are of different kinds, which no answer in the dialog is about.
    Refused(MoveRefusal),
}

/// Chooses how one move is carried out, from what is on disk and what the user answered.
///
/// Pure, over a snapshot, so the whole table is an ordinary unit test: no GTK, no
/// filesystem, no thread pool. Every arm is one row of it.
fn choose_move_mechanism(situation: MoveSituation) -> MoveMechanism {
    match situation {
        // Nothing in the way, so the answer about an existing directory is not consulted.
        MoveSituation { target_exists: false, same_filesystem: true, .. } => {
            MoveMechanism::Rename { replace_existing_dir: false }
        }
        MoveSituation { target_exists: false, same_filesystem: false, .. } => {
            MoveMechanism::CopyThenDelete { replace_existing_dir: false }
        }

        // Mismatched kinds. `rename` answers ENOTDIR and EISDIR, and the copy engine
        // fails just as surely a few hundred files later — neither "Replace" nor "Merge"
        // describes anything that could happen here.
        MoveSituation { target_is_dir: false, source_is_dir: true, .. } => {
            MoveMechanism::Refused(MoveRefusal::DirectoryOntoFile)
        }
        MoveSituation { target_is_dir: true, source_is_dir: false, .. } => {
            MoveMechanism::Refused(MoveRefusal::FileOntoDirectory)
        }

        // A file or a link over a file or a link. `rename` replaces it atomically and the
        // copy engine renames its temporary file over it, so neither needs displacing —
        // `existing_dir` is an answer about directories and is ignored here on purpose.
        MoveSituation { target_is_dir: false, same_filesystem: true, .. } => {
            MoveMechanism::Rename { replace_existing_dir: false }
        }
        MoveSituation { target_is_dir: false, same_filesystem: false, .. } => {
            MoveMechanism::CopyThenDelete { replace_existing_dir: false }
        }

        // A folder over a folder: the one case the dialog's two answers are about.
        MoveSituation { existing_dir: ExistingDir::Replace, same_filesystem: true, .. } => {
            MoveMechanism::Rename { replace_existing_dir: true }
        }
        MoveSituation { existing_dir: ExistingDir::Replace, same_filesystem: false, .. } => {
            MoveMechanism::CopyThenDelete { replace_existing_dir: true }
        }
        // `rename` cannot merge: it replaces the destination or refuses it. So merging
        // within one volume costs exactly what merging across two costs.
        MoveSituation { existing_dir: ExistingDir::Merge, .. } => {
            MoveMechanism::CopyThenDelete { replace_existing_dir: false }
        }
    }
}

/// Whether a move the backend refused should be done by copying instead.
///
/// `NotSupported` is the backend saying so outright. mtp says it differently: libmtp
/// answers a move it cannot make with a generic failure ("could not move object"),
/// measured on a phone, so on a location that is not a local disk a plain failure counts
/// too. Locally a failed `rename` means something is really wrong, and copying would only
/// hide it.
fn falls_back_to_copying(code: Option<gio::IOErrorEnum>, native: bool) -> bool {
    match code {
        Some(gio::IOErrorEnum::NotSupported) => true,
        Some(gio::IOErrorEnum::Failed) => !native,
        _ => false,
    }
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
/// The target is never touched here, and that is the whole point. Deleting a tree is
/// not atomic — it can delete every entry and still fail to unlink the directory
/// itself — so a failure says nothing about the source tree still being whole. Deleting
/// the freshly made copy on this path used to destroy the last remaining copy of the
/// data.
fn remove_moved_source(source: &Path) -> SourceRemoval {
    match crate::gfile::delete_tree(source, None) {
        Ok(()) => SourceRemoval::Removed,
        Err(error) => SourceRemoval::Failed(error),
    }
}

/// The outcomes of the files walked so far.
///
/// The continuation chain is linear — each step takes the state and hands on the next
/// one — so the counters simply travel along with it, with no shared cell. They exist
/// so that the end of the walk shows one toast rather than one per file.
#[derive(Clone, Default)]
struct MoveTally {
    moved: usize,
    failed: usize,
    /// Where each moved thing was and where it went: what the journal keeps, and what
    /// undoing moves back.
    items: Vec<(PathBuf, PathBuf)>,
    /// What went wrong first, for the journal; the user has been told each time.
    first_error: Option<String>,
    /// When the walk began.
    began: i64,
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
    arrival: Arrival,
    source_panel: FilePanel,
    target_panel: FilePanel,
    next_index: usize,
    replace_all_mode: bool,
    tally: MoveTally,
    /// The move in flight: where from, where to.
    current: Option<(PathBuf, PathBuf)>,
    /// A move of the user's, or a move back that undoes one.
    journalled: Journalled,
    /// How a move that copies writes: through the cache, or past it as the F6 dialog
    /// can ask.
    write_mode: WriteMode,
}

impl MoveContinuation {
    /// Continues the walk without touching the counters: the file was skipped, not moved.
    fn resume(self) {
        AppWindow::process_move_files_sequentially(
            self.source_paths,
            self.arrival,
            self.source_panel,
            self.target_panel,
            self.next_index,
            self.replace_all_mode,
            self.tally,
            self.journalled,
            self.write_mode,
        );
    }

    /// Continues the walk, recording how the current file fared.
    fn resume_after(mut self, moved: bool) {
        if moved {
            self.tally.moved += 1;
            self.tally.items.extend(self.current.take());
        } else {
            self.tally.failed += 1;
        }
        self.resume();
    }
}

impl AppWindow {
    /// Whether F6 moves at once, without the dialog (`move-at-once`).
    pub(super) fn moves_at_once(&self) -> bool {
        self.imp()
            .settings
            .get()
            .is_some_and(|settings| settings.boolean(MOVE_AT_ONCE_KEY))
    }

    /// The F6 button's tooltip, as `sync_copy_tooltip` keeps F5's.
    pub(super) fn sync_move_tooltip(&self) {
        let shifted = self.imp().shift_held.get();
        let tooltip = match (self.moves_at_once(), shifted) {
            (false, false) => tr!("Move the file (F6)"),
            (false, true) => tr!("Move at once, without the dialog (Shift+F6)"),
            (true, false) => tr!("Move at once, without the dialog (F6)"),
            (true, true) => tr!("Open the move dialog (Shift+F6)"),
        };
        let button = &self.imp().move_button;
        if button.tooltip_text().as_deref() != Some(tooltip.as_str()) {
            button.set_tooltip_text(Some(&tooltip));
        }
    }

    /// F6's dialog, and the move it starts: `source_panel` is read again when it is done,
    /// as the panel the files left.
    pub(crate) fn show_move_dialog(
        parent_window: &ApplicationWindow,
        source_paths: &[PathBuf],
        source_names: &[String],
        target_dir: &Path,
        source_panel: &FilePanel,
        target_panel: &FilePanel,
    ) {
        let sources = source_paths.to_vec();
        let source_panel = source_panel.clone();
        let fallback = target_panel.clone();
        let window = parent_window.clone();
        Self::show_transfer_dialog(
            parent_window,
            Transfer::Move,
            source_paths,
            source_names,
            target_dir,
            target_panel,
            move |options, arrival| {
                let panel = Self::panel_at(&window, &arrival.folder).unwrap_or(fallback);
                Self::move_files_multiple(
                    &sources,
                    &arrival,
                    &source_panel,
                    &panel,
                    Journalled::New,
                    options.write_mode,
                )
            },
        );
    }

    /// `journalled` says whether this is the user's move or the undoing of one;
    /// `write_mode` how what is moved by copying is written.
    pub(crate) fn move_files_multiple(
        source_paths: &[std::path::PathBuf],
        arrival: &Arrival,
        source_panel: &FilePanel,
        target_panel: &FilePanel,
        journalled: Journalled,
        write_mode: WriteMode,
    ) {
        Self::process_move_files_sequentially(
            source_paths.to_vec(),
            arrival.clone(),
            source_panel.clone(),
            target_panel.clone(),
            0,
            false,
            MoveTally {
                began: crate::utils::now(),
                ..MoveTally::default()
            },
            journalled,
            write_mode,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn process_move_files_sequentially(
        source_paths: Vec<PathBuf>,
        arrival: Arrival,
        source_panel: FilePanel,
        target_panel: FilePanel,
        index: usize,
        replace_all_mode: bool,
        tally: MoveTally,
        journalled: Journalled,
        write_mode: WriteMode,
    ) {
        if index >= source_paths.len() {
            // Every file is done — the one place where the whole outcome is visible
            Self::report_move_result(&target_panel, tally, source_paths.len(), false, journalled);
            return;
        }

        let source_path = source_paths[index].clone();
        let target_dir = arrival.folder.clone();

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
            arrival: arrival.clone(),
            source_panel: source_panel.clone(),
            target_panel: target_panel.clone(),
            next_index: index + 1,
            replace_all_mode,
            tally: tally.clone(),
            current: None,
            journalled,
            write_mode,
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
        let Some(file_name) = moved_name(&source_path, &arrival) else {
            warn!(path = %source_path.display(), "Skipping: could not work out the file name");
            continuation(replace_all_mode).resume();
            return;
        };
        let target_path = target_dir.join(file_name);

        if crate::utils::path_exists(&target_path) {
            // The kinds are checked before the question is asked: none of the answers on
            // offer describes anything that could happen when a folder meets a file. The
            // refusal does not depend on that answer, which is why the default one may be
            // handed in here — a unit test pins that.
            let situation = MoveSituation::look_at(
                &source_path,
                &target_path,
                &target_dir,
                ExistingDir::default(),
            );
            if let MoveMechanism::Refused(reason) = choose_move_mechanism(situation) {
                if let Some(window) = parent_window
                    .clone()
                    .and_then(|w| w.downcast::<ApplicationWindow>().ok())
                {
                    Self::show_error_dialog(&window, &tr!("Move error"), &reason.message(&target_path));
                }
                // A refusal is a file that did not move, so the closing toast says
                // "Moved 1 of 2" rather than claiming the whole selection went.
                continuation(replace_all_mode).resume_after(false);
                return;
            }

            if replace_all_mode {
                // "Replace all" carries the replacing answer to every file it sweeps up,
                // the way ConflictResolution::accept does for a copy.
                Self::perform_move_operation(&source_path, &target_dir, ExistingDir::Replace, &source_panel, &target_panel, continuation(true));
                return;
            }

            // Show the replacement dialog
            if let Some(window) = parent_window.and_then(|w| w.downcast::<ApplicationWindow>().ok()) {
                let source_path_clone = source_path.clone();
                let target_dir_clone = target_dir.clone();
                let arrival_clone = arrival.clone();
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
                            arrival: arrival_clone.clone(),
                            source_panel: source_panel_clone.clone(),
                            target_panel: target_panel_clone.clone(),
                            next_index: index + 1,
                            replace_all_mode,
                            tally: tally.clone(),
                            current: None,
                            journalled,
                            write_mode,
                        };

                        match replace_decision {
                            ReplaceDecision::Replace => {
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, ExistingDir::Replace, &source_panel_clone, &target_panel_clone, next(false));
                            },
                            ReplaceDecision::ReplaceAll => {
                                // Turn "Replace all" on and move the current file
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, ExistingDir::Replace, &source_panel_clone, &target_panel_clone, next(true));
                            },
                            ReplaceDecision::Skip => {
                                // Skip this file and move on to the next
                                next(false).resume();
                            },
                            ReplaceDecision::Merge => {
                                // Offered only when there is a real directory on both
                                // sides (`can_merge`). This is the one answer `rename`
                                // cannot express, so it costs a copy and a delete even
                                // within one volume.
                                Self::perform_move_operation(&source_path_clone, &target_dir_clone, ExistingDir::Merge, &source_panel_clone, &target_panel_clone, next(false));
                            },
                            ReplaceDecision::Cancel => {
                                // Abandon the rest. What moved before stays moved, and is
                                // reported and journalled as a cancelled move.
                                debug!("Move cancelled by user");
                                Self::report_move_result(
                                    &target_panel_clone,
                                    tally.clone(),
                                    source_paths_clone.len(),
                                    true,
                                    journalled,
                                );
                            }
                        }
                    }
                );
            } else {
                // No window to ask in, but the rest of the list must not be lost in
                // silence — every other branch here resumes the walk.
                warn!("No parent window for the replacement dialog; skipping this file");
                continuation(replace_all_mode).resume_after(false);
            }
            return;
        }

        // No conflict, so just move it. Nothing is at the destination, so the answer
        // about an existing directory is never consulted.
        Self::perform_move_operation(&source_path, &target_dir, ExistingDir::default(), &source_panel, &target_panel, continuation(replace_all_mode));
    }

    // Carries out one move.
    //
    // `continuation` resumes the walk over the list and is called exactly once — after
    // the move has actually finished, not right after it was launched.
    fn perform_move_operation(
        source_path: &Path,
        target_dir: &Path,
        existing_dir: ExistingDir,
        source_panel: &FilePanel,
        target_panel: &FilePanel,
        mut continuation: MoveContinuation,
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
        let Some(file_name) = moved_name(source_path, &continuation.arrival) else {
            warn!(path = %source_path.display(), "Skipping: could not work out the file name");
            continuation.resume();
            return;
        };
        let target_path = target_dir.join(file_name);
        continuation.current = Some((source_path.to_path_buf(), target_path.clone()));

        // Completion callbacks have to be Send (they go to the thread pool), while the
        // panels and the walk state are Rc. ThreadGuard makes them Send by allowing
        // access only from the creating thread; idle_add_once is what delivers the
        // callback onto exactly that thread.
        let finish = glib::thread_guard::ThreadGuard::new((
            continuation,
            source_panel.clone(),
            target_panel.clone(),
        ));

        let situation =
            MoveSituation::look_at(source_path, &target_path, target_dir, existing_dir);
        let replace_dirs = |replace: bool| {
            if replace { vec![target_path.clone()] } else { Vec::new() }
        };

        match choose_move_mechanism(situation) {
            // Within one volume `rename` is atomic and instant. Replacing a folder needs
            // the old one moved aside first — `rename` refuses a destination directory
            // that is not empty — which is what `rename_over` does.
            MoveMechanism::Rename { replace_existing_dir } => {
                let source = source_path.to_path_buf();
                let target = target_path.clone();
                let target_dir = target_dir.to_path_buf();
                let replace_dirs = replace_dirs(replace_existing_dir);
                let window = glib::thread_guard::ThreadGuard::new(parent_window.clone());

                crate::thread_pool::spawn(move || {
                    let result = crate::copy_manager::rename_over(&source, &target, &replace_dirs);
                    glib::idle_add_once(move || {
                        if let Err(error) = &result {
                            let code = match error {
                                crate::errors::FmError::Io { source: io, .. } => {
                                    crate::gfile::gio_code(io)
                                }
                                _ => None,
                            };
                            let native = crate::gfile::file(&source).is_native();
                            if falls_back_to_copying(code, native) {
                                info!(
                                    source = %source.display(),
                                    %error,
                                    "The backend cannot move this; copying it instead"
                                );
                                // rename_over has put back anything it displaced, so the
                                // copy starts from the state the move found.
                                Self::move_by_copying(
                                    window.get_ref(),
                                    &source,
                                    &target_dir,
                                    &target,
                                    replace_existing_dir,
                                    finish,
                                );
                                return;
                            }
                        }
                        let outcome = match result {
                            Ok(()) => {
                                info!(
                                    source = %source.display(),
                                    target = %target.display(),
                                    "File/directory moved via rename"
                                );
                                MoveOutcome::Moved
                            }
                            Err(error) => {
                                error!(
                                    source = %source.display(),
                                    target = %target.display(),
                                    %error,
                                    "rename failed on one volume"
                                );
                                // There is no progress dialog on this path, so the reason
                                // travels with the outcome or it reaches nobody.
                                MoveOutcome::Failed(Some(error.to_string()))
                            }
                        };
                        Self::finish_move(finish, outcome);
                    });
                });
            }

            // Across volumes it is copy + delete, with progress. Merging within one volume
            // comes here too: `rename` can replace a folder but it cannot pour into one.
            // The copy goes through the very same plan and executor as F5, so a link is
            // moved as a link, an empty directory survives, and permissions come across.
            MoveMechanism::CopyThenDelete { replace_existing_dir } => {
                Self::move_by_copying(
                    &parent_window,
                    source_path,
                    target_dir,
                    &target_path,
                    replace_existing_dir,
                    finish,
                );
            }

            // Reachable even though the walk checks for this before asking the question:
            // the disk can change in between.
            MoveMechanism::Refused(reason) => {
                Self::finish_move(finish, MoveOutcome::Failed(Some(reason.message(&target_path))));
            }
        }
    }

    /// Moves one entry by copying it and then removing the source, with a progress window.
    ///
    /// What crossing filesystems takes, and merging within one; and where a backend
    /// refuses a native move ([`falls_back_to_copying`]), what the move turns into.
    fn move_by_copying(
        parent_window: &ApplicationWindow,
        source_path: &Path,
        target_dir: &Path,
        target_path: &Path,
        replace_existing_dir: bool,
        finish: glib::thread_guard::ThreadGuard<(MoveContinuation, FilePanel, FilePanel)>,
    ) {
        let dialog = crate::progress_dialog::MultiFileProgressDialog::new(
            parent_window,
            &tr!("Moving a file"),
        );
        dialog.show();

        let reporter = dialog.get_reporter();
        let dialog_for_done = glib::thread_guard::ThreadGuard::new(dialog);
        let source_path_clone = source_path.to_path_buf();
        let target_path_clone = target_path.to_path_buf();
        let write_mode = finish.get_ref().0.write_mode;
        // Only a name the user gave. Otherwise the plan names the copy itself, as F5's
        // does: `target_path` may end in a Drive id, which a native move keeps and a copy
        // would turn into the title.
        let rename = finish.get_ref().0.arrival.rename.clone();

        crate::copy_manager::copy_async(
            vec![source_path.to_path_buf()],
            target_dir.to_path_buf(),
            rename,
            // A link moved is a link: skipped, it would go with its source.
            SymlinkMode::Preserve,
            if replace_existing_dir { vec![target_path.to_path_buf()] } else { Vec::new() },
            write_mode,
            reporter,
            move |copy_outcome| {
                let outcome = match copy_outcome.result {
                    // Nothing at all was copied — the selection was one Google document.
                    // That is a move that did not happen, not a copy left beside its source.
                    Ok(()) if copy_outcome.plan.items.is_empty()
                        && !copy_outcome.plan.skipped.is_empty() =>
                    {
                        warn!(source = %source_path_clone.display(), "Nothing to move: no contents");
                        MoveOutcome::Failed(None)
                    }
                    // Removing the source would take with it what the copy left out — a
                    // Google document has no copy anywhere else. So the move stops at the
                    // copy, and says why.
                    Ok(()) if !copy_outcome.plan.skipped.is_empty() => {
                        let reason = copy_outcome.plan.skipped_message().unwrap_or_default();
                        warn!(
                            source = %source_path_clone.display(),
                            skipped = ?copy_outcome.plan.skipped,
                            "Copied, but not all of it; keeping the source"
                        );
                        MoveOutcome::SourceLeftBehind { source: source_path_clone.clone(), error: reason }
                    }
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
                        // The progress dialog below shows the reason itself.
                        MoveOutcome::Failed(None)
                    }
                };

                // On success the window goes at once: the walk carries straight on
                // to the next file, and a dialog waiting to be dismissed would have
                // the next one stack on top of it. Anything the user needs to read
                // keeps its window, and those outcomes end the walk.
                let dialog = dialog_for_done.get_ref();
                match &outcome {
                    MoveOutcome::Moved => dialog.closer().close(),
                    MoveOutcome::Cancelled => dialog.finish(OperationOutcome::Cancelled),
                    MoveOutcome::SourceLeftBehind { error, .. } => {
                        dialog.finish(OperationOutcome::Failed(error.clone()))
                    }
                    MoveOutcome::Failed(_) => {
                        let message = match copy_outcome.result {
                            Err(ref error) => error.to_string(),
                            Ok(()) => copy_outcome.plan.skipped_message().unwrap_or_default(),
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
        let (mut continuation, source_panel, target_panel) = state.into_inner();

        source_panel.refresh();
        target_panel.refresh();

        if continuation.tally.first_error.is_none() {
            continuation.tally.first_error = match &outcome {
                MoveOutcome::Failed(Some(message)) => Some(message.clone()),
                MoveOutcome::SourceLeftBehind { error, .. } => Some(error.clone()),
                _ => None,
            };
        }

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

        // The paths that carry a reason are the ones with no window of their own: a
        // rename within one volume shows nothing at all, so without this the user got
        // "Nothing was moved" and no hint as to why.
        if let MoveOutcome::Failed(Some(message)) = &outcome {
            if let Some(window) = target_panel.root().and_downcast::<AppWindow>() {
                Self::show_error_dialog(&window, &tr!("Move error"), message);
            }
        }

        // Cancelling is an answer about the whole operation, not just this file: the
        // walk stops and reports what it managed before that.
        if matches!(outcome, MoveOutcome::Cancelled) {
            let asked = continuation.source_paths.len();
            let journalled = continuation.journalled;
            Self::report_move_result(&target_panel, continuation.tally, asked, true, journalled);
            return;
        }

        continuation.resume_after(matches!(outcome, MoveOutcome::Moved));
    }

    /// The outcome of the whole operation, in one toast, and in the journal — or, for a
    /// move back, as the undoing of the move it takes back.
    ///
    /// Shown at the end of the walk rather than per file. Nothing is said when the walk
    /// came to nothing: the user cancelled or skipped everything, and there is nothing
    /// to report.
    fn report_move_result(
        target_panel: &FilePanel,
        tally: MoveTally,
        asked: usize,
        cancelled: bool,
        journalled: Journalled,
    ) {
        let window = target_panel.root().and_downcast::<AppWindow>();

        if let Journalled::UndoOf(id) = journalled {
            let partly = tally.moved < asked;
            crate::journal::end_undo(id, (tally.moved > 0).then_some(partly));
            if tally.moved > 0 {
                let message = if partly {
                    tr!("Move undone in part: {} of {} put back", tally.moved, asked)
                } else {
                    tr!("Move undone: {n} item put back" | "Move undone: {n} items put back" % tally.moved)
                };
                if let Some(window) = &window {
                    window.show_toast(&message);
                }
            }
            return;
        }

        if tally.total() == 0 {
            return;
        }

        let id = {
            use crate::journal::{Item, Kind, Operation, Outcome};
            let items = tally
                .items
                .iter()
                .map(|(from, to)| Item::new(Some(from), Some(to), false))
                .collect();
            let outcome = match &tally.first_error {
                _ if cancelled => Outcome::Cancelled,
                None if tally.failed == 0 => Outcome::Completed,
                error => Outcome::Failed(error.clone().unwrap_or_default()),
            };
            crate::journal::record(Operation::new(Kind::Move, tally.began, items, asked, outcome))
        };

        let message = if tally.failed == 0 {
            tr!("{n} item moved" | "{n} items moved" % tally.moved)
        } else if tally.moved == 0 {
            tr!("Nothing was moved")
        } else {
            // Every failure has its own reason, and each is already in the log
            tr!("Moved {} of {}", tally.moved, tally.total())
        };

        if let Some(window) = window {
            if tally.moved > 0 {
                window.show_toast_with_undo(&message, id);
            } else {
                window.show_toast(&message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn same_filesystem_in_tmpdir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("test.txt");
        std::fs::write(&file, "hello").unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir(&sub).unwrap();

        assert!(crate::gfile::same_filesystem(&file, &sub));
    }

    #[cfg(unix)]
    #[test]
    fn same_filesystem_nonexistent_returns_false() {
        let tmp = tempfile::TempDir::new().unwrap();
        let nonexistent = tmp.path().join("no_such_file");
        assert!(!crate::gfile::same_filesystem(&nonexistent, tmp.path()));
    }

    /// A broken link has no target to resolve, so following it used to fail here and
    /// report "different filesystems" for a move that is really a plain rename.
    #[cfg(unix)]
    #[test]
    fn same_filesystem_sees_a_broken_symlink_as_local() {
        let tmp = tempfile::TempDir::new().unwrap();
        let link = tmp.path().join("broken.link");
        std::os::unix::fs::symlink("/nonexistent_target_12345", &link).unwrap();

        assert!(crate::gfile::same_filesystem(&link, tmp.path()));
    }

    // === falls_back_to_copying ===

    #[test]
    fn a_refused_move_is_copied_only_where_copying_can_help() {
        use gio::IOErrorEnum as E;
        // Said outright, anywhere.
        assert!(falls_back_to_copying(Some(E::NotSupported), true));
        assert!(falls_back_to_copying(Some(E::NotSupported), false));
        // mtp's way of saying it.
        assert!(falls_back_to_copying(Some(E::Failed), false));
        // A local rename that failed, or a failure with a real reason, stays a failure.
        assert!(!falls_back_to_copying(Some(E::Failed), true));
        assert!(!falls_back_to_copying(Some(E::PermissionDenied), false));
        assert!(!falls_back_to_copying(Some(E::Cancelled), false));
        assert!(!falls_back_to_copying(None, false));
    }

    // === choose_move_mechanism ===
    //
    // Pure: no GTK, no filesystem, no thread pool. One test per row of the table.

    /// A situation with nothing at the destination, which each test then adjusts.
    fn situation(existing_dir: ExistingDir) -> MoveSituation {
        MoveSituation {
            target_exists: false,
            target_is_dir: false,
            source_is_dir: false,
            same_filesystem: true,
            existing_dir,
        }
    }

    /// A folder meeting a folder, which is the only case the dialog's answers are about.
    fn folder_over_folder(existing_dir: ExistingDir, same_filesystem: bool) -> MoveSituation {
        MoveSituation {
            target_exists: true,
            target_is_dir: true,
            source_is_dir: true,
            same_filesystem,
            existing_dir,
        }
    }

    #[test]
    fn an_absent_destination_on_one_volume_is_a_plain_rename() {
        assert_eq!(
            choose_move_mechanism(situation(ExistingDir::Merge)),
            MoveMechanism::Rename { replace_existing_dir: false }
        );
    }

    #[test]
    fn an_absent_destination_across_volumes_is_copied_and_deleted() {
        let situation = MoveSituation { same_filesystem: false, ..situation(ExistingDir::Merge) };
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::CopyThenDelete { replace_existing_dir: false }
        );
    }

    /// `rename` replaces a file atomically, so there is nothing to displace.
    #[test]
    fn a_file_over_a_file_on_one_volume_is_a_plain_rename() {
        let situation = MoveSituation { target_exists: true, ..situation(ExistingDir::Replace) };
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::Rename { replace_existing_dir: false }
        );
    }

    /// The correction that matters: `DisplacedDirs::commit` clears what it displaced with
    /// `remove_dir_all`, which on a file fails and leaves a stray temporary entry behind.
    /// So a file is never displaced, whatever was answered about directories.
    #[test]
    fn a_file_across_volumes_is_never_displaced_even_under_replace() {
        let situation = MoveSituation {
            target_exists: true,
            same_filesystem: false,
            ..situation(ExistingDir::Replace)
        };
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::CopyThenDelete { replace_existing_dir: false }
        );
    }

    #[test]
    fn replacing_a_folder_on_one_volume_displaces_it_and_renames() {
        assert_eq!(
            choose_move_mechanism(folder_over_folder(ExistingDir::Replace, true)),
            MoveMechanism::Rename { replace_existing_dir: true }
        );
    }

    /// `rename` can replace a folder but it cannot pour into one, so merging costs a copy
    /// and a delete even when both sides are on the same partition.
    #[test]
    fn merging_a_folder_on_one_volume_falls_back_to_copying() {
        assert_eq!(
            choose_move_mechanism(folder_over_folder(ExistingDir::Merge, true)),
            MoveMechanism::CopyThenDelete { replace_existing_dir: false }
        );
    }

    #[test]
    fn replacing_a_folder_across_volumes_takes_the_old_one_aside() {
        assert_eq!(
            choose_move_mechanism(folder_over_folder(ExistingDir::Replace, false)),
            MoveMechanism::CopyThenDelete { replace_existing_dir: true }
        );
    }

    #[test]
    fn merging_a_folder_across_volumes_pours_into_it() {
        assert_eq!(
            choose_move_mechanism(folder_over_folder(ExistingDir::Merge, false)),
            MoveMechanism::CopyThenDelete { replace_existing_dir: false }
        );
    }

    #[test]
    fn a_folder_onto_an_existing_file_is_refused() {
        let situation = MoveSituation {
            target_exists: true,
            target_is_dir: false,
            source_is_dir: true,
            ..situation(ExistingDir::Replace)
        };
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::Refused(MoveRefusal::DirectoryOntoFile)
        );
    }

    #[test]
    fn a_file_onto_an_existing_folder_is_refused() {
        let situation = MoveSituation {
            target_exists: true,
            target_is_dir: true,
            source_is_dir: false,
            ..situation(ExistingDir::Replace)
        };
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::Refused(MoveRefusal::FileOntoDirectory)
        );
    }

    /// What licenses refusing before the question is asked: the answer makes no
    /// difference, so the walk may check with the default one in hand.
    #[test]
    fn a_mismatch_is_refused_whatever_the_answer_about_a_directory() {
        for existing_dir in [ExistingDir::Merge, ExistingDir::Replace] {
            let onto_file = MoveSituation {
                target_exists: true,
                target_is_dir: false,
                source_is_dir: true,
                ..situation(existing_dir)
            };
            let onto_dir = MoveSituation {
                target_exists: true,
                target_is_dir: true,
                source_is_dir: false,
                ..situation(existing_dir)
            };
            assert!(matches!(
                choose_move_mechanism(onto_file),
                MoveMechanism::Refused(_)
            ));
            assert!(matches!(
                choose_move_mechanism(onto_dir),
                MoveMechanism::Refused(_)
            ));
        }
    }

    #[test]
    fn the_answer_about_a_directory_is_ignored_when_nothing_is_in_the_way() {
        for same_filesystem in [true, false] {
            let merge = MoveSituation { same_filesystem, ..situation(ExistingDir::Merge) };
            let replace = MoveSituation { same_filesystem, ..situation(ExistingDir::Replace) };
            assert_eq!(choose_move_mechanism(merge), choose_move_mechanism(replace));
        }
    }

    // === MoveSituation::look_at ===

    /// A link is its own kind of object. A link to a folder at the destination is a file
    /// here: `rename` swaps it whole, and merging into whatever it points at — which can
    /// be anywhere on the disk — is never what was asked for.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_at_the_destination_counts_as_a_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let source = tmp.path().join("source");
        std::fs::create_dir(&source).unwrap();

        let target_dir = tmp.path().join("dest");
        std::fs::create_dir(&target_dir).unwrap();
        let target = target_dir.join("source");
        std::os::unix::fs::symlink(&real, &target).unwrap();

        let situation =
            MoveSituation::look_at(&source, &target, &target_dir, ExistingDir::Replace);

        assert!(situation.target_exists);
        assert!(!situation.target_is_dir, "a link to a folder was taken for a folder");
        assert!(situation.source_is_dir);
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::Refused(MoveRefusal::DirectoryOntoFile)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_as_the_source_counts_as_a_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let source = tmp.path().join("source");
        std::os::unix::fs::symlink(&real, &source).unwrap();

        let target_dir = tmp.path().join("dest");
        std::fs::create_dir(&target_dir).unwrap();

        let situation = MoveSituation::look_at(
            &source,
            &target_dir.join("source"),
            &target_dir,
            ExistingDir::Replace,
        );

        assert!(!situation.source_is_dir, "a link to a folder was taken for a folder");
        assert!(!situation.target_exists);
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::Rename { replace_existing_dir: false }
        );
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
