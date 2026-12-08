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
use super::copy_ops::{CopyOptions, ExistingDir};
use super::transfer_dialog::Transfer;
use crate::destination::Arrival;
use crate::journal::Journalled;
use super::replace_dialog::{ConflictOperation, ReplaceDecision};

/// Whether F6 moves at once, and Shift+F6 asks through the dialog — or the other way.
pub(crate) const MOVE_AT_ONCE_KEY: &str = "move-at-once";
/// Whether a move runs with no progress window — what the dialog's switch starts from.
pub(crate) const MOVE_IN_BACKGROUND_KEY: &str = "move-in-background";

/// How one item fared.
///
/// `SourceLeftBehind` is deliberately not a plain failure: the data reached the target
/// and is still there. Only the source could not be cleared away, and the user has to
/// be told which copy is which.
enum MoveOutcome {
    Moved,
    /// Failed, with the sentence that says why.
    Failed(String),
    /// The user stopped the operation. Unlike a failure, that is an answer about the whole
    /// of it, so the items after this one are not tried.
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

/// The outcomes of the items moved so far: so that the end shows one toast rather than
/// one per item.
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

/// One item to move, as the questions left it: where from, where to, and what to do with
/// a folder already there.
#[derive(Clone, Debug)]
struct Planned {
    source: PathBuf,
    target: PathBuf,
    existing_dir: ExistingDir,
}

/// What the questions before a move came to.
#[derive(Clone, Default)]
struct Decisions {
    planned: Vec<Planned>,
    /// Refused before anything was tried — a folder onto a file and the like — and counted
    /// as failed.
    refused: usize,
    /// What to tell the user about the items left out, once the questions are over.
    messages: Vec<String>,
    /// The user answered "Cancel": nothing is moved.
    cancelled: bool,
}

/// The questions' walk over the items, carried from one answer to the next: the conflict
/// dialog answers through a callback.
#[derive(Clone)]
struct Asking {
    window: ApplicationWindow,
    sources: Vec<PathBuf>,
    arrival: Arrival,
    replace_all: bool,
    decisions: Decisions,
    then: std::rc::Rc<dyn Fn(Decisions)>,
}

/// How one planned item is carried out, decided on the operation's thread before any of
/// them is: so that the plans of those that copy are known, and the bar is the whole
/// move's.
enum Step {
    Rename { replace_existing_dir: bool },
    Copy { plan: crate::copy_plan::CopyPlan, replace_existing_dir: bool },
    Refused(String),
}

/// What the operation's thread hands back.
struct MoveRun {
    tally: MoveTally,
    /// Copied, but the original could not be removed: each says so in a window of its own.
    left_behind: Vec<(PathBuf, String)>,
    cancelled: bool,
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
                    options,
                )
            },
        );
    }

    /// `journalled` says whether this is the user's move or the undoing of one; `options`
    /// how what is moved by copying is written, and whether in the background.
    ///
    /// The questions come first — a name already taken, a folder onto a file — all of
    /// them, on the main thread; then the move is an operation, queued and run in the
    /// background like a copy ([`crate::operations`]). It used to ask item by item as it
    /// went, which in the background would have put a question up in the middle of
    /// whatever the user had gone on to do.
    pub(crate) fn move_files_multiple(
        source_paths: &[std::path::PathBuf],
        arrival: &Arrival,
        _source_panel: &FilePanel,
        target_panel: &FilePanel,
        journalled: Journalled,
        options: CopyOptions,
    ) {
        let began = crate::utils::now();
        let Some(window) = target_panel.root().and_downcast::<ApplicationWindow>() else {
            warn!("No window to move from");
            return;
        };
        let sources = source_paths.to_vec();
        let asked = sources.len();
        let start = {
            let window = window.clone();
            let sources = sources.clone();
            let arrival = arrival.clone();
            move |decisions: Decisions| {
                Self::start_moving(&window, &sources, &arrival, decisions, asked, began, journalled, options)
            }
        };
        Self::ask_about_moves(
            Asking {
                window,
                sources,
                arrival: arrival.clone(),
                replace_all: false,
                decisions: Decisions::default(),
                then: std::rc::Rc::new(start),
            },
            0,
        );
    }

    /// Walks the items from `index` on, deciding each where nothing has to be asked, and
    /// stops at the first question — its answer walks on from the next item.
    fn ask_about_moves(mut asking: Asking, mut index: usize) {
        let target_dir = asking.arrival.folder.clone();
        while index < asking.sources.len() {
            let source = asking.sources[index].clone();
            index += 1;
            if !crate::utils::path_exists(&source) {
                asking
                    .decisions
                    .messages
                    .push(tr!("The file or directory does not exist:\n{}", source.display()));
                continue;
            }
            // file_name() is empty only for the root and for paths ending in "..";
            // there is nowhere to move those, so they are skipped
            let Some(file_name) = moved_name(&source, &asking.arrival) else {
                warn!(path = %source.display(), "Skipping: could not work out the file name");
                continue;
            };
            let target = target_dir.join(file_name);
            if !crate::utils::path_exists(&target) {
                // Nothing in the way, so the answer about an existing directory is never
                // consulted.
                asking.decisions.planned.push(Planned { source, target, existing_dir: ExistingDir::default() });
                continue;
            }

            // The kinds are checked before the question is asked: none of the answers on
            // offer describes anything that could happen when a folder meets a file. The
            // refusal does not depend on that answer, which is why the default one may be
            // handed in here — a unit test pins that.
            let situation = MoveSituation::look_at(&source, &target, &target_dir, ExistingDir::default());
            if let MoveMechanism::Refused(reason) = choose_move_mechanism(situation) {
                asking.decisions.messages.push(reason.message(&target));
                asking.decisions.refused += 1;
                continue;
            }

            if asking.replace_all {
                // "Replace all" carries the replacing answer to every item it sweeps up,
                // the way ConflictResolution::accept does for a copy.
                asking.decisions.planned.push(Planned { source, target, existing_dir: ExistingDir::Replace });
                continue;
            }

            // The "Replace all" button appears only when more items are still to come
            let has_more = index < asking.sources.len();
            let window = asking.window.clone();
            let (asked_source, asked_target) = (source.clone(), target.clone());
            Self::show_replace_dialog(
                &window,
                &asked_source,
                &asked_target,
                ConflictOperation::Move,
                has_more,
                move |decision| {
                    // An Fn callback, so the state is cloned on every call
                    let mut asking = asking.clone();
                    let mut plan = |existing_dir| {
                        asking.decisions.planned.push(Planned {
                            source: source.clone(),
                            target: target.clone(),
                            existing_dir,
                        });
                    };
                    match decision {
                        ReplaceDecision::Replace => plan(ExistingDir::Replace),
                        ReplaceDecision::ReplaceAll => {
                            plan(ExistingDir::Replace);
                            asking.replace_all = true;
                        }
                        // Offered only when there is a real directory on both sides
                        // (`can_merge`). This is the one answer `rename` cannot express,
                        // so it costs a copy and a delete even within one volume.
                        ReplaceDecision::Merge => plan(ExistingDir::Merge),
                        ReplaceDecision::Skip => {}
                        ReplaceDecision::Cancel => {
                            debug!("Move cancelled by user");
                            asking.decisions.cancelled = true;
                            (asking.then)(asking.decisions.clone());
                            return;
                        }
                    }
                    Self::ask_about_moves(asking, index);
                },
            );
            return;
        }

        // Every item is decided. What was left out is said once, together.
        if !asking.decisions.messages.is_empty() {
            Self::show_error_dialog(&asking.window, &tr!("Move error"), &asking.decisions.messages.join("\n\n"));
        }
        (asking.then)(asking.decisions.clone());
    }

    /// Queues the move the questions came to; with nothing to move, says so at once.
    #[allow(clippy::too_many_arguments)]
    fn start_moving(
        window: &ApplicationWindow,
        sources: &[PathBuf],
        arrival: &Arrival,
        decisions: Decisions,
        asked: usize,
        began: i64,
        journalled: Journalled,
        options: CopyOptions,
    ) {
        let write_mode = options.write_mode;
        let tally = MoveTally { failed: decisions.refused, began, ..MoveTally::default() };
        if decisions.cancelled || decisions.planned.is_empty() {
            let window = window.downcast_ref::<AppWindow>();
            Self::report_move_result(window, tally, asked, decisions.cancelled, journalled);
            return;
        }

        let planned = decisions.planned;
        let footprint = crate::operations::Footprint::Move {
            sources: planned.iter().map(|item| item.source.clone()).collect(),
            destination: arrival.folder.clone(),
            merges: planned.iter().any(|item| item.existing_dir == ExistingDir::Merge),
        };
        let title = match sources {
            [one] => tr!(
                "Moving \"{}\"",
                one.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()
            ),
            many => tr!("Moving {n} item" | "Moving {n} items" % many.len()),
        };
        let parent = window.clone();
        let window = window.clone();
        let arrival = arrival.clone();

        let operation = crate::operations::begin(crate::operations::Kind::Move, title, footprint, move |id, progress| {
            let ui = glib::thread_guard::ThreadGuard::new(window);
            // Only a name the user gave. Otherwise a copy's plan names it itself, as F5's
            // does: the target may end in a Drive id, which a native move keeps and a copy
            // would turn into the title.
            let rename = arrival.rename.clone();
            let folder = arrival.folder.clone();
            crate::copy_manager::spawn_operation_thread(move || {
                let run = Self::carry_out_moves(&planned, &folder, rename.as_deref(), tally, &progress, write_mode);
                glib::idle_add_once(move || {
                    let window = ui.into_inner();
                    Self::finish_moving(&window, id, &planned, &folder, run, asked, journalled);
                });
            });
        });
        if !options.background {
            crate::progress_dialog::present_in_front(&parent, &operation);
        }
    }

    /// The move itself, on the operation's thread: how each item goes first — the plans of
    /// those that copy are made then, so the bar is the whole move's — and then each goes.
    fn carry_out_moves(
        planned: &[Planned],
        folder: &Path,
        rename: Option<&std::ffi::OsStr>,
        mut tally: MoveTally,
        progress: &crate::progress_dialog::MultiFileProgressReporter,
        write_mode: WriteMode,
    ) -> MoveRun {
        let cancellable = Some(&progress.cancellable);
        let plan_of = |source: &Path| {
            crate::copy_plan::build_copy_plan_named(
                &[source.to_path_buf()],
                folder,
                rename,
                // A link moved is a link: skipped, it would go with its source.
                SymlinkMode::Preserve,
                cancellable,
            )
        };

        let mut steps = Vec::with_capacity(planned.len());
        for item in planned {
            if progress.checkpoint() {
                return MoveRun { tally, left_behind: Vec::new(), cancelled: true };
            }
            let situation = MoveSituation::look_at(&item.source, &item.target, folder, item.existing_dir);
            steps.push(match choose_move_mechanism(situation) {
                MoveMechanism::Rename { replace_existing_dir } => Step::Rename { replace_existing_dir },
                MoveMechanism::CopyThenDelete { replace_existing_dir } => match plan_of(&item.source) {
                    Ok(plan) => Step::Copy { plan, replace_existing_dir },
                    Err(error) if error.is_cancelled() => {
                        return MoveRun { tally, left_behind: Vec::new(), cancelled: true };
                    }
                    Err(error) => Step::Refused(error.to_string()),
                },
                // Reachable even though the questions checked for this: the disk can
                // change in between.
                MoveMechanism::Refused(reason) => Step::Refused(reason.message(&item.target)),
            });
        }
        let (bytes, files) = steps.iter().fold((0, 0), |(bytes, files), step| match step {
            Step::Copy { plan, .. } => (bytes + plan.total_bytes, files + plan.file_count()),
            _ => (bytes, files),
        });
        progress.set_total(bytes, files);

        let mut left_behind = Vec::new();
        for (item, step) in planned.iter().zip(steps) {
            if progress.checkpoint() {
                return MoveRun { tally, left_behind, cancelled: true };
            }
            let outcome = match step {
                Step::Refused(message) => MoveOutcome::Failed(message),
                Step::Copy { plan, replace_existing_dir } => {
                    Self::move_by_copying(item, plan, replace_existing_dir, progress, write_mode)
                }
                // Within one volume a move is atomic and instant. Replacing a folder needs
                // the old one moved aside first — a move refuses a destination directory
                // that is not empty — which is what `rename_over` does.
                Step::Rename { replace_existing_dir } => {
                    let replace_dirs = if replace_existing_dir { vec![item.target.clone()] } else { Vec::new() };
                    match crate::copy_manager::rename_over(&item.source, &item.target, &replace_dirs) {
                        Ok(()) => {
                            info!(source = %item.source.display(), target = %item.target.display(), "Moved natively");
                            MoveOutcome::Moved
                        }
                        Err(error) => {
                            let code = match &error {
                                crate::errors::FmError::Io { source: io, .. } => crate::gfile::gio_code(io),
                                _ => None,
                            };
                            let native = crate::gfile::file(&item.source).is_native();
                            if falls_back_to_copying(code, native) {
                                info!(source = %item.source.display(), %error, "The backend cannot move this; copying it instead");
                                // rename_over has put back anything it displaced, so the
                                // copy starts from the state the move found. Its size
                                // joins the total now.
                                match plan_of(&item.source) {
                                    Ok(plan) => {
                                        progress.total_bytes.fetch_add(plan.total_bytes, std::sync::atomic::Ordering::Relaxed);
                                        progress.file_count.fetch_add(plan.file_count(), std::sync::atomic::Ordering::Relaxed);
                                        Self::move_by_copying(item, plan, replace_existing_dir, progress, write_mode)
                                    }
                                    Err(error) if error.is_cancelled() => MoveOutcome::Cancelled,
                                    Err(error) => MoveOutcome::Failed(error.to_string()),
                                }
                            } else {
                                error!(source = %item.source.display(), target = %item.target.display(), %error, "A move on one volume failed");
                                MoveOutcome::Failed(error.to_string())
                            }
                        }
                    }
                }
            };
            match outcome {
                MoveOutcome::Moved => {
                    tally.moved += 1;
                    tally.items.push((item.source.clone(), item.target.clone()));
                }
                MoveOutcome::Cancelled => return MoveRun { tally, left_behind, cancelled: true },
                MoveOutcome::Failed(message) => {
                    tally.failed += 1;
                    tally.first_error.get_or_insert(message);
                }
                MoveOutcome::SourceLeftBehind { source, error } => {
                    tally.failed += 1;
                    tally.first_error.get_or_insert(error.clone());
                    left_behind.push((source, error));
                }
            }
        }
        MoveRun { tally, left_behind, cancelled: false }
    }

    /// Moves one item by copying it and then removing the source: what crossing
    /// filesystems takes, and merging within one; and where a backend refuses a native
    /// move ([`falls_back_to_copying`]), what the move turns into.
    fn move_by_copying(
        item: &Planned,
        plan: crate::copy_plan::CopyPlan,
        replace_existing_dir: bool,
        progress: &crate::progress_dialog::MultiFileProgressReporter,
        write_mode: WriteMode,
    ) -> MoveOutcome {
        let replace_dirs = if replace_existing_dir { vec![item.target.clone()] } else { Vec::new() };
        let result = crate::copy_manager::execute_copy_part(&plan, &replace_dirs, progress, write_mode);
        let source = &item.source;
        match result {
            // Nothing at all was copied — the selection was one Google document. That is
            // a move that did not happen, not a copy left beside its source.
            Ok(()) if plan.items.is_empty() && !plan.skipped.is_empty() => {
                warn!(source = %source.display(), "Nothing to move: no contents");
                MoveOutcome::Failed(plan.skipped_message().unwrap_or_default())
            }
            // Removing the source would take with it what the copy left out — a Google
            // document has no copy anywhere else. So the move stops at the copy, and says
            // why.
            Ok(()) if !plan.skipped.is_empty() => {
                warn!(source = %source.display(), skipped = ?plan.skipped, "Copied, but not all of it; keeping the source");
                MoveOutcome::SourceLeftBehind {
                    source: source.clone(),
                    error: plan.skipped_message().unwrap_or_default(),
                }
            }
            Ok(()) => match remove_moved_source(source) {
                SourceRemoval::Removed => {
                    info!(source = %source.display(), target = %item.target.display(), "Moved by copying");
                    MoveOutcome::Moved
                }
                SourceRemoval::Failed(err) => {
                    warn!(source = %source.display(), error = %err, "Copied but failed to remove the source; keeping the copy");
                    MoveOutcome::SourceLeftBehind { source: source.clone(), error: err.to_string() }
                }
            },
            Err(error) if error.is_cancelled() => MoveOutcome::Cancelled,
            Err(error) => {
                error!(%error, "Move failed");
                MoveOutcome::Failed(error.to_string())
            }
        }
    }

    /// The end of a move, on the main thread: the panels read again, the operation ended,
    /// the toast and the journal.
    fn finish_moving(
        window: &ApplicationWindow,
        id: crate::operations::Id,
        planned: &[Planned],
        folder: &Path,
        run: MoveRun,
        asked: usize,
        journalled: Journalled,
    ) {
        let reporting = AppWindow::reporting_window(window);
        let app_window = reporting.as_ref();
        if let Some(app_window) = app_window {
            app_window.refresh_showing(folder);
            let mut left: Vec<&Path> = planned.iter().filter_map(|item| item.source.parent()).collect();
            left.dedup();
            for parent in left {
                app_window.refresh_showing(parent);
            }
        }

        let outcome = match &run.tally.first_error {
            _ if run.cancelled => OperationOutcome::Cancelled,
            Some(error) if run.tally.failed > 0 => OperationOutcome::Failed(error.clone()),
            _ => OperationOutcome::Completed,
        };
        crate::operations::end(id, outcome);

        // A half-done move is the one outcome the toast cannot express: it has to name the
        // path that was left behind, while the user can still connect it to what they
        // picked. The data is in two places, which is worth a window.
        for (source, error) in &run.left_behind {
            let message = tr!(
                "The data was copied, but the original \"{}\" could not be removed:\n\n{}\n\nBoth copies are still on disk.",
                source.display(),
                error
            );
            if let Some(app_window) = app_window {
                Self::show_error_dialog(app_window, &tr!("Move error"), &message);
            }
        }

        Self::report_move_result(app_window, run.tally, asked, run.cancelled, journalled);
    }

    /// The outcome of the whole operation, in one toast, and in the journal — or, for a
    /// move back, as the undoing of the move it takes back.
    ///
    /// Shown at the end of the walk rather than per file. Nothing is said when the walk
    /// came to nothing: the user cancelled or skipped everything, and there is nothing
    /// to report.
    fn report_move_result(
        window: Option<&AppWindow>,
        tally: MoveTally,
        asked: usize,
        cancelled: bool,
        journalled: Journalled,
    ) {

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
