// SPDX-License-Identifier: GPL-3.0-or-later

use crate::copy_manager::WriteMode;
use crate::copy_plan::{CopyItem, CopyPlan, SymlinkMode};
use crate::file_panel::FilePanel;
use crate::progress_dialog::OperationOutcome;
use gtk::ApplicationWindow;
use gtk::glib;
use gtk::glib::subclass::prelude::*;
use gtk::prelude::*;
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{debug, error, info, warn};

use super::AppWindow;
use super::copy_ops::{CopyOptions, ExistingDir, KindClash, ReplaceAll};
use super::replace_dialog::{ConflictOperation, ReplaceDecision};
use super::transfer_dialog::Transfer;
use crate::destination::Arrival;
use crate::journal::Journalled;
use crate::transfer_look::Looked;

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
    /// Moved, all but what was not copied — files a merge kept, what changed or turned up
    /// meanwhile, special files: this many stay where they were.
    MovedLeaving {
        source: PathBuf,
        left: usize,
    },
    /// Failed, with the sentence that says why.
    Failed(String),
    /// Something turned up, after the question, in its free place at the destination —
    /// this one: left as it is, and nothing moved ([`crate::copy_manager::Tops`]).
    Arrived(PathBuf),
    /// The user stopped the operation. Unlike a failure, that is an answer about the whole
    /// of it, so the items after this one are not tried.
    Cancelled,
    SourceLeftBehind {
        source: PathBuf,
        error: String,
    },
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
    /// The facts as they were looked at before the questions ([`crate::transfer_look`]):
    /// the same as [`Self::look_at`] reads, links not followed.
    fn of(item: &Looked, existing_dir: ExistingDir) -> Self {
        Self {
            target_exists: item.there.is_some(),
            target_is_dir: item.target_is_dir(),
            source_is_dir: item.source_is_dir(),
            same_filesystem: item.same_filesystem,
            existing_dir,
        }
    }

    /// Reads the facts off the disk.
    ///
    /// Every one of them without following links, because a link is its own kind of
    /// object: a link to a folder sitting at the destination is a **file** here. A move
    /// swaps it whole, and merging into whatever it points at — possibly far outside the
    /// target folder — is never what was asked for. The conflict dialog describes it the
    /// same way, and for the same reason.
    fn look_at(source: &Path, target: &Path, target_dir: &Path, existing_dir: ExistingDir) -> Self {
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
    /// The copy plan and the copy engine, then `remove_moved_items`.
    CopyThenDelete { replace_existing_dir: bool },
    /// The two sides are of different kinds, which no answer in the dialog is about.
    Refused(KindClash),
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
            MoveMechanism::Refused(KindClash::FolderOntoFile)
        }
        MoveSituation { target_is_dir: true, source_is_dir: false, .. } => {
            MoveMechanism::Refused(KindClash::FileOntoFolder)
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
#[derive(Debug)]
enum SourceRemoval {
    /// The source is gone: the move is complete.
    Removed,
    /// What the copy took is gone, and this many files are left: what it did not take.
    Left(usize),
    /// The copy is in place, but the source could not be removed.
    Failed(std::io::Error),
}

/// Takes away from the source what the copy took over: each file and link of `plan` while
/// it is still what the plan found — the same size and time, a link still a link — then each
/// folder of the plan, deepest first, once it is empty. Nothing else: a file a merge kept,
/// one that changed or turned up while the copy ran, a special file the plan left out —
/// those stay where they are, and the folders holding them. It used to delete the whole
/// source tree, all of that with it, and none of it existed anywhere else.
///
/// Split out of the GTK callback so the awkward cases are ordinary unit tests: among them a
/// source directory that can be emptied but not unlinked, because its *parent* is
/// read-only.
///
/// The target is never deleted here, and that is the whole point. Deleting a tree is
/// not atomic — it can delete every entry and still fail to unlink the directory
/// itself — so a failure says nothing about the source tree still being whole. Deleting
/// the freshly made copy on this path used to destroy the last remaining copy of the
/// data.
///
/// The copies in `undated` are given their source's date here, between the look at the source
/// and its deletion: [`crate::copy_manager::Tops::undated`] says why not before.
fn remove_moved_items(
    plan: &CopyPlan,
    source: &Path,
    undated: &std::collections::HashSet<PathBuf>,
) -> SourceRemoval {
    use crate::gfile::{self, Kind};
    let dates = crate::copy_manager::Dates::default();
    let mut first_error = None;

    for item in &plan.items {
        let unchanged = match item {
            CopyItem::File { source, size, modified, .. } => gfile::query(source, false, None)
                .is_ok_and(|now| {
                    now.kind == Kind::File && now.size == *size && now.modified == *modified
                }),
            CopyItem::Symlink { source, .. } => {
                gfile::query(source, false, None).is_ok_and(|now| now.kind == Kind::Symlink)
            }
            CopyItem::Directory { .. } => continue,
        };
        if unchanged
            && let CopyItem::File { target, modified, .. } = item
            && undated.contains(target)
        {
            dates.carry(target, *modified, None);
        }
        if unchanged && let Err(error) = gfile::delete(item.source(), None) {
            first_error.get_or_insert(error);
        }
    }

    for item in plan.items.iter().rev() {
        let CopyItem::Directory { source: folder, .. } = item else { continue };
        if let Err(error) = gfile::delete(folder, None) {
            // Not empty is what a folder with something left in it says — each backend in
            // words of its own, so it is asked rather than read off the error. Something
            // passed over for its name counts.
            let holds_something =
                gfile::list_children(folder, None).is_ok_and(|children| !children.is_empty());
            if !holds_something && error.kind() != std::io::ErrorKind::NotFound {
                first_error.get_or_insert(error);
            }
        }
    }

    if !gfile::exists(source) {
        return SourceRemoval::Removed;
    }
    match first_error {
        Some(error) => SourceRemoval::Failed(error),
        None => SourceRemoval::Left(files_under(source)),
    }
}

/// How many files and links are at `path` and under it. Blocking.
fn files_under(path: &Path) -> usize {
    use crate::gfile::{self, Kind};
    // A loop over a stack of its own: a call for each folder overflowed the thread's stack
    // in a tree some thousands of folders deep.
    let mut count = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(entry) = stack.pop() {
        match gfile::query(&entry, false, None) {
            Ok(info) if info.kind == Kind::Dir => {
                if let Ok(children) = gfile::list_children(&entry, None) {
                    // What no name could reach stays as well, and is counted with the rest.
                    count += children.passed_over.len();
                    stack.extend(children.entries.into_iter().map(|child| entry.join(child.name)));
                }
            }
            Ok(_) => count += 1,
            Err(_) => {}
        }
    }
    count
}

/// The outcomes of the items moved so far: so that the end shows one toast rather than
/// one per item.
#[derive(Clone, Default)]
struct MoveTally {
    moved: usize,
    failed: usize,
    /// Where each moved thing was and where it went, and whether it poured into a folder
    /// that was there: what the journal keeps, and what undoing moves back — but what was
    /// merged.
    items: Vec<(PathBuf, PathBuf, bool)>,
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
    /// The folder `target` is in, and the name given there, if one was: what a copy of it
    /// is planned into and named by.
    arrival: Arrival,
    existing_dir: ExistingDir,
    /// Nothing was at `target` when it was asked about, so nobody answered what to do with
    /// anything there: it goes only where nothing is still ([`crate::copy_manager::Tops`]).
    free: bool,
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
    /// The items answered "Merge": what is in their folders already is asked about next.
    merges: Vec<super::merge_question::Pour>,
    /// The places the items planned so far go to: a later item of the same name is left
    /// out, as [`super::copy_ops::ConflictResolution::taken`] has it for a copy.
    claimed: std::collections::HashSet<PathBuf>,
    /// The places whose items of one name have been said to be left out: once a name.
    said: std::collections::HashSet<PathBuf>,
}

impl Decisions {
    /// Takes `planned` into the move, and its place with it.
    fn plan(&mut self, planned: Planned) {
        self.claimed.insert(planned.target.clone());
        self.planned.push(planned);
    }

    /// Leaves out an item whose place an earlier one has taken — two files of one name out
    /// of a search's results, moved into one folder, went one over the other, and the first
    /// was gone for good. Counted as refused; said once for each name.
    fn refuse_duplicate(&mut self, target: &Path) {
        self.refused += 1;
        if self.said.insert(target.to_path_buf()) {
            let name = target.file_name().unwrap_or_default().to_string_lossy();
            self.messages.push(super::copy_ops::duplicate_message(&name, ConflictOperation::Move));
        }
    }
}

/// The questions' walk over the items, carried from one answer to the next: the conflict
/// dialog answers through a callback.
#[derive(Clone)]
struct Asking {
    window: ApplicationWindow,
    /// What is moved, and where each goes — one folder for all, but for the undoing of a
    /// move, which takes each back where it came from — as looked at before the questions
    /// ([`crate::transfer_look`]).
    items: std::rc::Rc<[Looked]>,
    /// The kinds of conflict "Replace all" was pressed for.
    replace_all: ReplaceAll,
    decisions: Decisions,
    then: std::rc::Rc<dyn Fn(Decisions)>,
}

/// How one planned item is carried out, decided on the operation's thread before any of
/// them is: so that the plans of those that copy are known, and the bar is the whole
/// move's.
enum Step {
    Rename {
        replace_existing_dir: bool,
    },
    /// The plan settled for what a folder merged into holds already; `merging` when it
    /// pours into one.
    Copy {
        settled: crate::merge::Settled,
        replace_existing_dir: bool,
        merging: bool,
    },
    Refused(String),
    /// Free when it was asked about, its place is taken now ([`MoveOutcome::Arrived`]).
    Arrived,
}

/// What the operation's thread hands back.
struct MoveRun {
    tally: MoveTally,
    /// Copied, but the original could not be removed: each says so in a window of its own.
    left_behind: Vec<(PathBuf, String)>,
    /// Moved all but this many files, which stay where they were: a toast each.
    left: Vec<(PathBuf, usize)>,
    /// What a merge could not do, under the folder moved into.
    mismatches: Vec<crate::merge::Mismatch>,
    /// What the copies left out — online documents, special files — said in a toast each.
    skipped: Vec<String>,
    /// What replacing a folder left beside its place under a hidden name: not put back
    /// after a failure, not deleted after success.
    left_aside: Vec<String>,
    cancelled: bool,
}

impl MoveRun {
    fn stopped(tally: MoveTally, left_behind: Vec<(PathBuf, String)>, cancelled: bool) -> Self {
        MoveRun {
            tally,
            left_behind,
            left: Vec::new(),
            mismatches: Vec::new(),
            skipped: Vec::new(),
            left_aside: Vec::new(),
            cancelled,
        }
    }
}

impl AppWindow {
    /// Whether F6 moves at once, without the dialog (`move-at-once`).
    pub(super) fn moves_at_once(&self) -> bool {
        self.imp().settings.get().is_some_and(|settings| settings.boolean(MOVE_AT_ONCE_KEY))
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
                // The dialog has judged where the files go: no second look at that.
                Self::move_files_multiple(
                    &sources,
                    &arrival,
                    &source_panel,
                    &panel,
                    Journalled::New,
                    options,
                    false,
                )
            },
        );
    }

    /// `journalled` says whether this is the user's move or the undoing of one; `options`
    /// how what is moved by copying is written, and whether in the background.
    ///
    /// The questions come first — a name already taken, a folder onto a file — all of
    /// them, on the main thread, by what was looked at before off it; then the move is an
    /// operation, queued and run in the background like a copy ([`crate::operations`]). It
    /// used to ask item by item as it went, which in the background would have put a
    /// question up in the middle of whatever the user had gone on to do. `check_blocks`:
    /// no dialog has judged where the files go, so the look sees whether it is where they
    /// are already, or into one of them.
    pub(crate) fn move_files_multiple(
        source_paths: &[std::path::PathBuf],
        arrival: &Arrival,
        _source_panel: &FilePanel,
        target_panel: &FilePanel,
        journalled: Journalled,
        options: CopyOptions,
        check_blocks: bool,
    ) {
        let Some(window) = target_panel.root().and_downcast::<ApplicationWindow>() else {
            warn!("No window to move from");
            return;
        };
        let items = source_paths.iter().map(|source| (source.clone(), arrival.clone())).collect();
        Self::move_each(&window, items, journalled, options, check_blocks);
    }

    /// [`Self::move_files_multiple`] with a place of its own for each item: what undoing
    /// a move takes, whose items came from many folders — a search's results, the recent
    /// files — and go back each to its own, under the name it had there. Still one move:
    /// every question first, one bar, one toast.
    pub(crate) fn move_each(
        window: &ApplicationWindow,
        items: Vec<(PathBuf, Arrival)>,
        journalled: Journalled,
        options: CopyOptions,
        check_blocks: bool,
    ) {
        let began = crate::utils::now();
        let asked = items.len();
        let start = {
            let window = window.clone();
            let items = items.clone();
            move |decisions: Decisions| {
                // Then what the folders merged into hold already, asked about once.
                let pours = if decisions.cancelled { Vec::new() } else { decisions.merges.clone() };
                let (window, items) = (window.clone(), items.clone());
                let asking_window = window.clone();
                Self::ask_about_existing_files(
                    &asking_window,
                    pours,
                    SymlinkMode::Preserve,
                    move |answer| {
                        let mut decisions = decisions;
                        let existing_files = answer.unwrap_or_else(|| {
                            // Called off: nothing moves — said as a cancelled move is, which also
                            // lets an undo that asked go.
                            decisions.cancelled = true;
                            Default::default()
                        });
                        Self::start_moving(
                            &window,
                            &items,
                            decisions,
                            asked,
                            began,
                            journalled,
                            CopyOptions { existing_files, ..options },
                        )
                    },
                );
            }
        };
        let asking_window = window.clone();
        Self::look_before_asking(window, items, true, check_blocks, move |looked| {
            let Some(looked) = looked else {
                // Nothing moves. An undo that asked is let go: nothing of it was undone.
                if let Journalled::UndoOf(id) = journalled {
                    crate::journal::end_undo(id, None);
                }
                return;
            };
            Self::ask_about_moves(
                Asking {
                    window: asking_window,
                    items: looked.into(),
                    replace_all: ReplaceAll::default(),
                    decisions: Decisions::default(),
                    then: std::rc::Rc::new(start),
                },
                0,
            );
        });
    }

    /// Walks the items from `index` on, deciding each where nothing has to be asked, and
    /// stops at the first question — its answer walks on from the next item. By what was
    /// looked at before: nothing here asks the disk.
    fn ask_about_moves(mut asking: Asking, mut index: usize) {
        while index < asking.items.len() {
            let item = asking.items[index].clone();
            let (source, arrival) = (item.source.clone(), item.arrival.clone());
            index += 1;
            if item.source_info.is_none() {
                asking
                    .decisions
                    .messages
                    .push(tr!("The file or directory does not exist:\n{}", source.display()));
                continue;
            }
            // No name only for the root and for paths ending in ".."; there is nowhere to
            // move those, so they are skipped. The name is the one the move gives it: see
            // `transfer_look`.
            let Some(target) = item.target.clone() else {
                warn!(path = %source.display(), "Skipping: could not work out the file name");
                continue;
            };
            if asking.decisions.claimed.contains(&target) {
                asking.decisions.refuse_duplicate(&target);
                continue;
            }
            if item.there.is_none() {
                // Nothing in the way, so the answer about an existing directory is never
                // consulted.
                asking.decisions.plan(Planned {
                    source,
                    target,
                    arrival,
                    existing_dir: ExistingDir::default(),
                    free: true,
                });
                continue;
            }

            // The kinds are checked before the question is asked: none of the answers on
            // offer describes anything that could happen when a folder meets a file. The
            // refusal does not depend on that answer, which is why the default one may be
            // handed in here — a unit test pins that.
            let situation = MoveSituation::of(&item, ExistingDir::default());
            if let MoveMechanism::Refused(clash) = choose_move_mechanism(situation) {
                asking.decisions.messages.push(clash.message_for(&item, ConflictOperation::Move));
                asking.decisions.refused += 1;
                continue;
            }
            // The kinds match, so this is a conflict over a folder or over a file.
            let folder = situation.target_is_dir;

            if asking.replace_all.covers(folder) {
                // "Replace all" carries the replacing answer to every item of its kind it
                // sweeps up, the way ConflictResolution::accept_replacing does for a copy.
                asking.decisions.plan(Planned {
                    source,
                    target,
                    arrival,
                    existing_dir: ExistingDir::Replace,
                    free: false,
                });
                continue;
            }

            // The "Replace all" button appears only when more items are still to come
            let has_more = index < asking.items.len();
            let window = asking.window.clone();
            let asked_target = target.clone();
            Self::show_replace_dialog(
                &window,
                &item,
                &asked_target,
                ConflictOperation::Move,
                has_more,
                move |decision| {
                    // An Fn callback, so the state is cloned on every call
                    let mut asking = asking.clone();
                    let mut plan = |existing_dir| {
                        asking.decisions.plan(Planned {
                            source: source.clone(),
                            target: target.clone(),
                            arrival: arrival.clone(),
                            existing_dir,
                            free: false,
                        });
                    };
                    match decision {
                        ReplaceDecision::Replace => plan(ExistingDir::Replace),
                        ReplaceDecision::ReplaceAll => {
                            plan(ExistingDir::Replace);
                            asking.replace_all.set(folder);
                        }
                        // Offered only when there is a real directory on both sides
                        // (`can_merge`). This is the one answer `rename` cannot express,
                        // so it costs a copy and a delete even within one volume.
                        ReplaceDecision::Merge => {
                            plan(ExistingDir::Merge);
                            asking.decisions.merges.push(super::merge_question::Pour {
                                source: source.clone(),
                                target: target.clone(),
                            });
                        }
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
            Self::show_error_dialog(
                &asking.window,
                &tr!("Move error"),
                &asking.decisions.messages.join("\n\n"),
            );
        }
        (asking.then)(asking.decisions.clone());
    }

    /// Queues the move the questions came to; with nothing to move, says so at once.
    fn start_moving(
        window: &ApplicationWindow,
        items: &[(PathBuf, Arrival)],
        decisions: Decisions,
        asked: usize,
        began: i64,
        journalled: Journalled,
        options: CopyOptions,
    ) {
        let write_mode = options.write_mode;
        let existing_files = options.existing_files;
        let tally = MoveTally { failed: decisions.refused, began, ..MoveTally::default() };
        if decisions.cancelled || decisions.planned.is_empty() {
            let window = window.downcast_ref::<AppWindow>();
            Self::report_move_result(window, tally, asked, decisions.cancelled, journalled);
            return;
        }

        // Answered "Merge", not merely left at the default an item with nothing in its way
        // has: counted so, every move looked like a merge and took a turn at its disk.
        let merges = !decisions.merges.is_empty();
        let planned = decisions.planned;
        let footprint = crate::operations::Footprint::Move {
            moves: planned
                .iter()
                .map(|item| (item.source.clone(), item.arrival.folder.clone()))
                .collect(),
            merges,
        };
        let title = match items {
            [(one, _)] => tr!(
                "Moving \"{}\"",
                one.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()
            ),
            many => tr!("Moving {n} item" | "Moving {n} items" % many.len()),
        };
        let parent = window.clone();
        let window = window.clone();

        let operation = crate::operations::begin(
            crate::operations::Kind::Move,
            title,
            footprint,
            move |id, progress| {
                let ui = glib::thread_guard::ThreadGuard::new(window);
                crate::thread_pool::spawn_own("operation", move || {
                    let run = Self::carry_out_moves(
                        &planned,
                        tally,
                        &progress,
                        write_mode,
                        existing_files,
                    );
                    glib::idle_add_once(move || {
                        let window = ui.into_inner();
                        Self::finish_moving(&window, id, &planned, run, asked, journalled);
                    });
                });
            },
        );
        if !options.background {
            crate::progress_dialog::present_in_front(&parent, &operation);
        }
    }

    /// The move itself, on the operation's thread: how each item goes first — the plans of
    /// those that copy are made then, so the bar is the whole move's — and then each goes.
    fn carry_out_moves(
        planned: &[Planned],
        tally: MoveTally,
        progress: &crate::progress_dialog::MultiFileProgressReporter,
        write_mode: WriteMode,
        existing_files: crate::merge::ExistingFiles,
    ) -> MoveRun {
        let cancellable = Some(&progress.cancellable);
        // The plan of what copying `item` takes, settled for what a folder merged into
        // holds already — `merging` says it pours into one. The folder merged into is the
        // one the plan makes at the top: on Google Drive the target a native move would
        // take ends in an id, and the copy goes by the title. Named only by a name the
        // user gave: otherwise a copy's plan names it itself, as F5's does — the target may
        // end in a Drive id, which a native move keeps and a copy would turn into the title.
        let plan_of = |item: &Planned, merging: bool| {
            let folder = item.arrival.folder.as_path();
            let plan = crate::copy_plan::build_copy_plan_named(
                std::slice::from_ref(&item.source),
                folder,
                item.arrival.rename.as_deref(),
                // A link moved is a link: skipped, it would go with its source.
                SymlinkMode::Preserve,
                cancellable,
            )?;
            let roots: Vec<PathBuf> = plan
                .items
                .iter()
                .filter_map(|planned| match planned {
                    CopyItem::Directory { target, .. }
                        if merging && target.parent() == Some(folder) =>
                    {
                        Some(target.clone())
                    }
                    _ => None,
                })
                .collect();
            crate::merge::settle(plan, &roots, existing_files, cancellable)
        };

        let mut steps = Vec::with_capacity(planned.len());
        for item in planned {
            if progress.checkpoint() {
                return MoveRun::stopped(tally, Vec::new(), true);
            }
            let situation = MoveSituation::look_at(
                &item.source,
                &item.target,
                &item.arrival.folder,
                item.existing_dir,
            );
            // Free when it was asked about, and taken since — by a move that went first,
            // waiting for the same disk, or by another program: nobody answered about what
            // is there, so it is left as it is.
            if item.free && situation.target_exists {
                steps.push(Step::Arrived);
                continue;
            }
            steps.push(match choose_move_mechanism(situation) {
                MoveMechanism::Rename { replace_existing_dir } => {
                    Step::Rename { replace_existing_dir }
                }
                MoveMechanism::CopyThenDelete { replace_existing_dir } => {
                    let merging = !replace_existing_dir && situation.target_is_dir;
                    match plan_of(item, merging) {
                        Ok(settled) => Step::Copy { settled, replace_existing_dir, merging },
                        Err(error) if error.is_cancelled() => {
                            return MoveRun::stopped(tally, Vec::new(), true);
                        }
                        Err(error) => Step::Refused(error.to_string()),
                    }
                }
                // Reachable even though the questions checked for this: the disk can
                // change in between.
                MoveMechanism::Refused(clash) => {
                    Step::Refused(clash.message_at(&item.target, ConflictOperation::Move))
                }
            });
        }
        let (bytes, files) = steps.iter().fold((0, 0), |(bytes, files), step| match step {
            Step::Copy { settled, .. } => {
                (bytes + settled.plan.total_bytes, files + settled.plan.file_count())
            }
            _ => (bytes, files),
        });
        progress.set_total(bytes, files);

        let mut run = MoveRun::stopped(tally, Vec::new(), false);
        for (item, step) in planned.iter().zip(steps) {
            if progress.checkpoint() {
                run.cancelled = true;
                return run;
            }
            let merged = matches!(step, Step::Copy { merging: true, .. });
            let outcome = match step {
                Step::Refused(message) => MoveOutcome::Failed(message),
                Step::Arrived => MoveOutcome::Arrived(item.target.clone()),
                Step::Copy { settled, replace_existing_dir, .. } => Self::move_by_copying(
                    item,
                    settled,
                    replace_existing_dir,
                    progress,
                    write_mode,
                    &mut run,
                ),
                // Within one volume a move is atomic and instant. Replacing a folder needs
                // the old one moved aside first — a move refuses a destination directory
                // that is not empty — which is what `rename_over` does.
                Step::Rename { replace_existing_dir } => {
                    let replace_dirs =
                        if replace_existing_dir { vec![item.target.clone()] } else { Vec::new() };
                    let aside_before = run.left_aside.len();
                    match crate::copy_manager::rename_over(
                        &item.source,
                        &item.target,
                        &replace_dirs,
                        &mut run.left_aside,
                        !item.free,
                    ) {
                        Ok(()) => {
                            info!(source = %item.source.display(), target = %item.target.display(), "Moved natively");
                            MoveOutcome::Moved
                        }
                        // Turned up between the look and the move.
                        Err(error) if item.free && error.is_already_there() => {
                            MoveOutcome::Arrived(item.target.clone())
                        }
                        Err(error) => {
                            let code = match &error {
                                crate::errors::FmError::Io { source: io, .. } => {
                                    crate::gfile::gio_code(io)
                                }
                                _ => None,
                            };
                            let native = crate::gfile::file(&item.source).is_native();
                            // The old folder left beside its place: what stands in it is
                            // not ours, and a copy would replace it, and delete it after.
                            let left_beside = run.left_aside.len() > aside_before;
                            if falls_back_to_copying(code, native) && !left_beside {
                                info!(source = %item.source.display(), %error, "The backend cannot move this; copying it instead");
                                // rename_over has put back anything it displaced, so the
                                // copy starts from the state the move found. Its size
                                // joins the total now. Nothing was in the way, or it is
                                // being replaced: nothing is merged into.
                                match plan_of(item, false) {
                                    Ok(settled) => {
                                        progress.total_bytes.fetch_add(
                                            settled.plan.total_bytes,
                                            std::sync::atomic::Ordering::Relaxed,
                                        );
                                        progress.file_count.fetch_add(
                                            settled.plan.file_count(),
                                            std::sync::atomic::Ordering::Relaxed,
                                        );
                                        Self::move_by_copying(
                                            item,
                                            settled,
                                            replace_existing_dir,
                                            progress,
                                            write_mode,
                                            &mut run,
                                        )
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
            let tally = &mut run.tally;
            match outcome {
                MoveOutcome::Moved => {
                    tally.moved += 1;
                    tally.items.push((item.source.clone(), item.target.clone(), merged));
                }
                MoveOutcome::MovedLeaving { source, left } => {
                    tally.moved += 1;
                    tally.items.push((item.source.clone(), item.target.clone(), merged));
                    run.left.push((source, left));
                }
                MoveOutcome::Cancelled => {
                    run.cancelled = true;
                    return run;
                }
                MoveOutcome::Failed(message) => {
                    tally.failed += 1;
                    tally.first_error.get_or_insert(message);
                }
                MoveOutcome::Arrived(target) => {
                    let name = target.file_name().unwrap_or_default().to_string_lossy();
                    tally.failed += 1;
                    tally.first_error.get_or_insert_with(|| {
                        super::copy_ops::arrived_message(&name, ConflictOperation::Move)
                    });
                    run.mismatches.push(crate::merge::Mismatch {
                        target,
                        clash: crate::merge::Clash::Arrived,
                    });
                }
                MoveOutcome::SourceLeftBehind { source, error } => {
                    tally.failed += 1;
                    tally.first_error.get_or_insert(error.clone());
                    run.left_behind.push((source, error));
                }
            }
        }
        run
    }

    /// Moves one item by copying it and then removing the source: what crossing
    /// filesystems takes, and merging within one; and where a backend refuses a native
    /// move ([`falls_back_to_copying`]), what the move turns into. What the merge could not
    /// do and what the copy left out go into `run`, to be said at the end.
    fn move_by_copying(
        item: &Planned,
        settled: crate::merge::Settled,
        replace_existing_dir: bool,
        progress: &crate::progress_dialog::MultiFileProgressReporter,
        write_mode: WriteMode,
        run: &mut MoveRun,
    ) -> MoveOutcome {
        let replace_dirs =
            if replace_existing_dir { vec![item.target.clone()] } else { Vec::new() };
        let plan = &settled.plan;
        run.mismatches.extend(settled.mismatches.iter().cloned());
        let mut tops = if item.free {
            crate::copy_manager::Tops::of(
                plan,
                &item.arrival.folder,
                std::slice::from_ref(&item.source),
            )
        } else {
            crate::copy_manager::Tops::default()
        };
        let result = crate::copy_manager::execute_copy_part(
            plan,
            &replace_dirs,
            progress,
            write_mode,
            &mut run.left_aside,
            &mut tops,
        );
        let source = &item.source;
        // Its place taken while it waited: nothing was copied, so nothing goes from the source.
        if let Some(place) = tops.arrived.pop() {
            return MoveOutcome::Arrived(place);
        }
        match result {
            // Nothing at all was copied — the selection was one Google document. That is
            // a move that did not happen, not a copy left beside its source.
            Ok(()) if plan.items.is_empty() && !plan.skipped.is_empty() => {
                warn!(source = %source.display(), "Nothing to move: no contents");
                MoveOutcome::Failed(plan.left_out_messages().join(" "))
            }
            // What was copied goes from the source, and only that: what the copy left out
            // — a Google document has no copy anywhere else, an archive's `..` no name to
            // reach it by — stays, and is said.
            Ok(()) => {
                run.skipped.extend(plan.left_out_messages());
                match remove_moved_items(plan, source, &tops.undated) {
                    SourceRemoval::Removed => {
                        info!(source = %source.display(), target = %item.target.display(), "Moved by copying");
                        MoveOutcome::Moved
                    }
                    SourceRemoval::Left(left) => {
                        info!(source = %source.display(), left, "Moved by copying, all but what was not copied");
                        MoveOutcome::MovedLeaving { source: source.clone(), left }
                    }
                    SourceRemoval::Failed(err) => {
                        warn!(source = %source.display(), error = %err, "Copied but failed to remove the source; keeping the copy");
                        MoveOutcome::SourceLeftBehind {
                            source: source.clone(),
                            error: err.to_string(),
                        }
                    }
                }
            }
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
        run: MoveRun,
        asked: usize,
        journalled: Journalled,
    ) {
        // Where things went, and where they came from: one folder each for a plain move, but
        // a move out of a search's results — or the undoing of one — has many of either.
        let mut arrived: Vec<&Path> =
            planned.iter().map(|item| item.arrival.folder.as_path()).collect();
        arrived.sort();
        arrived.dedup();
        let reporting = AppWindow::reporting_window(window);
        let app_window = reporting.as_ref();
        if let Some(app_window) = app_window {
            let mut left: Vec<&Path> =
                planned.iter().filter_map(|item| item.source.parent()).collect();
            left.sort();
            left.dedup();
            for folder in arrived.iter().chain(&left) {
                app_window.refresh_showing(folder);
            }
        }

        // A folder left beside its place makes a move that stopped short a failure, with
        // where the folder is for its reason: the list keeps it, and "Stop and Close" stays
        // to show it rather than closing over it. After a move that went through, it is a
        // toast.
        let stopped_short = run.cancelled || run.tally.failed > 0;
        let left_aside = (stopped_short && !run.left_aside.is_empty()).then(|| {
            let reasons: Vec<&str> =
                run.tally.first_error.iter().chain(&run.left_aside).map(String::as_str).collect();
            reasons.join("\n\n")
        });
        let outcome = match (&run.tally.first_error, &left_aside) {
            (_, Some(reason)) => OperationOutcome::Failed(reason.clone()),
            _ if run.cancelled => OperationOutcome::Cancelled,
            (Some(error), _) if run.tally.failed > 0 => OperationOutcome::Failed(error.clone()),
            _ => OperationOutcome::Completed,
        };
        crate::operations::end(id, outcome);
        if let (Some(app_window), Some(_)) = (app_window, &left_aside) {
            app_window.report_failed_operation(&run.left_aside.join("\n"));
        }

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

        // What stayed in the source, and why, after the toast that says what moved.
        let Some(app_window) = app_window else { return };
        for (source, left) in &run.left {
            let name = source.file_name().unwrap_or_default().to_string_lossy();
            app_window.show_toast(&tr!(
                "{n} file stayed in \"{}\"" | "{n} files stayed in \"{}\"" % *left,
                name
            ));
        }
        for message in &run.skipped {
            app_window.show_toast(message);
        }
        if !stopped_short {
            for message in &run.left_aside {
                app_window.show_toast(message);
            }
        }
        if !run.mismatches.is_empty() {
            Self::show_error_dialog(
                app_window,
                &tr!("Not everything was moved"),
                // Named below the folder moved into; below several, in full.
                &super::copy_ops::mismatch_messages(
                    &run.mismatches,
                    match arrived.as_slice() {
                        [one] => one,
                        _ => Path::new(""),
                    },
                    ConflictOperation::Move,
                ),
            );
        }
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
                    tr!("Move undone: {n} item put back"
                        | "Move undone: {n} items put back" % tally.moved)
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
                .map(|(from, to, merged)| Item {
                    merged: *merged,
                    ..Item::new(Some(from), Some(to), false)
                })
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

    #[test]
    fn the_files_of_a_tree_of_any_depth_are_counted() {
        use crate::utils::deep;
        let tmp = tempfile::TempDir::new().unwrap();
        let top = deep::tree(tmp.path());
        assert_eq!(deep::on_a_small_stack(move || files_under(&top)), 1);
    }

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
            MoveMechanism::Refused(KindClash::FolderOntoFile)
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
            MoveMechanism::Refused(KindClash::FileOntoFolder)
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
            assert!(matches!(choose_move_mechanism(onto_file), MoveMechanism::Refused(_)));
            assert!(matches!(choose_move_mechanism(onto_dir), MoveMechanism::Refused(_)));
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

        let situation = MoveSituation::look_at(&source, &target, &target_dir, ExistingDir::Replace);

        assert!(situation.target_exists);
        assert!(!situation.target_is_dir, "a link to a folder was taken for a folder");
        assert!(situation.source_is_dir);
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::Refused(KindClash::FolderOntoFile)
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

    // === remove_moved_items ===

    /// The plan of moving `source` into a folder beside it: what is removed afterwards.
    /// Carries out the move of `sources` into `dest`, each planned as the questions plan an
    /// item whose place was free.
    fn move_into_free_places(sources: &[PathBuf], dest: &Path) -> MoveRun {
        let planned: Vec<Planned> = sources
            .iter()
            .map(|source| Planned {
                source: source.clone(),
                target: dest.join(source.file_name().unwrap()),
                arrival: Arrival::into(dest),
                existing_dir: ExistingDir::default(),
                free: true,
            })
            .collect();
        AppWindow::carry_out_moves(
            &planned,
            MoveTally::default(),
            &crate::progress_dialog::MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            crate::merge::ExistingFiles::default(),
        )
    }

    /// Two files of one name out of a search's results, both moved into one folder whose
    /// place for them was free: the second was renamed over the first, and the first was
    /// gone for good. Should the second get past the questions, it now stays where it is.
    #[test]
    fn a_second_item_into_one_free_place_does_not_go_over_the_first() {
        let tmp = tempfile::TempDir::new().unwrap();
        let one = tmp.path().join("2023/a.jpg");
        let two = tmp.path().join("2024/a.jpg");
        for (path, content) in [(&one, "2023"), (&two, "2024")] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let dest = tmp.path().join("all");
        std::fs::create_dir(&dest).unwrap();

        let run = move_into_free_places(&[one.clone(), two.clone()], &dest);

        assert_eq!(std::fs::read_to_string(dest.join("a.jpg")).unwrap(), "2023");
        assert_eq!(std::fs::read_to_string(&two).unwrap(), "2024");
        assert!(!one.exists());
        assert_eq!((run.tally.moved, run.tally.failed), (1, 1));
        assert_eq!(
            run.mismatches,
            vec![crate::merge::Mismatch {
                target: dest.join("a.jpg"),
                clash: crate::merge::Clash::Arrived,
            }]
        );
    }

    /// A move waiting for its disk behind another one: the place free at its question is
    /// taken by the time its turn comes. What is there stays, and so does the source.
    #[test]
    fn what_turned_up_in_a_free_place_before_the_move_is_left_and_the_source_kept() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = tmp.path().join("card/a.jpg");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, "second card").unwrap();
        let dest = tmp.path().join("stick");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("a.jpg"), "first card").unwrap();

        let run = move_into_free_places(std::slice::from_ref(&source), &dest);

        assert_eq!(std::fs::read_to_string(dest.join("a.jpg")).unwrap(), "first card");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "second card");
        assert_eq!((run.tally.moved, run.tally.failed), (0, 1));
        assert_eq!(run.mismatches.len(), 1);
    }

    /// [`remove_moved_items`] after a copy that wrote over nothing.
    fn removed(plan: &CopyPlan, source: &Path) -> SourceRemoval {
        remove_moved_items(plan, source, &std::collections::HashSet::new())
    }

    fn plan_of(source: &Path) -> CopyPlan {
        let dest = source.parent().unwrap().join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        crate::copy_plan::build_copy_plan(
            &[source.to_path_buf()],
            &dest,
            SymlinkMode::Preserve,
            None,
        )
        .unwrap()
    }

    #[test]
    fn what_was_copied_of_a_file_is_removed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"data").unwrap();

        assert!(matches!(removed(&plan_of(&file), &file), SourceRemoval::Removed));
        assert!(!file.exists());
    }

    #[test]
    fn what_was_copied_of_a_directory_tree_is_removed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        std::fs::write(dir.join("a.txt"), b"data").unwrap();

        assert!(matches!(removed(&plan_of(&dir), &dir), SourceRemoval::Removed));
        assert!(!dir.exists());
    }

    /// A symbolic link to a directory must be unlinked, not walked into: the tree it points
    /// at is not ours to delete.
    #[cfg(unix)]
    #[test]
    fn a_moved_symlink_is_unlinked_without_touching_its_target() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("keep.txt"), b"keep").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(matches!(removed(&plan_of(&link), &link), SourceRemoval::Removed));
        assert!(link.symlink_metadata().is_err());
        assert!(real.join("keep.txt").exists(), "the link's target was deleted");
    }

    /// The whole tree used to go: a file that turned up while the copy ran — a download,
    /// a sync client's — was deleted without ever being copied anywhere.
    #[test]
    fn a_file_that_turned_up_after_the_plan_stays_with_its_folder() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"data").unwrap();
        let plan = plan_of(&dir);
        std::fs::write(dir.join("sub/new.txt"), b"arrived meanwhile").unwrap();

        assert!(matches!(removed(&plan, &dir), SourceRemoval::Left(1)));
        assert!(!dir.join("a.txt").exists(), "what was copied stayed");
        assert_eq!(std::fs::read(dir.join("sub/new.txt")).unwrap(), b"arrived meanwhile");
    }

    #[test]
    fn a_file_changed_after_the_plan_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"data").unwrap();
        let plan = plan_of(&dir);
        std::fs::write(dir.join("a.txt"), b"written to meanwhile").unwrap();

        assert!(matches!(removed(&plan, &dir), SourceRemoval::Left(1)));
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"written to meanwhile");
    }

    /// A file moved over another by copying it, as far as the copy goes: the plan, and what is
    /// left to be dated. The source is `dir/a.txt`, dated the start of 2020; the copy is at
    /// `dest/a.txt` and holds the same.
    fn copied_over(dir: &Path) -> (PathBuf, PathBuf, CopyPlan, crate::copy_manager::Tops) {
        let source = dir.join("a.txt");
        std::fs::write(&source, b"data").unwrap();
        set_date(&source, in_2020());
        let copy = dir.join("dest/a.txt");
        std::fs::create_dir(dir.join("dest")).unwrap();
        std::fs::write(&copy, b"what was there").unwrap();
        let plan = plan_of(&source);
        let mut tops = crate::copy_manager::Tops::default();
        crate::copy_manager::execute_copy_part(
            &plan,
            &[],
            &crate::progress_dialog::MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut Vec::new(),
            &mut tops,
        )
        .unwrap();
        (source, copy, plan, tops)
    }

    fn in_2020() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::new(1_577_836_800, 500)
    }

    fn set_date(path: &Path, date: std::time::SystemTime) {
        std::fs::File::open(path).unwrap().set_modified(date).unwrap();
    }

    #[test]
    fn a_copy_moved_over_a_file_is_dated_as_its_source_goes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, copy, plan, tops) = copied_over(tmp.path());

        let removal = remove_moved_items(&plan, &source, &tops.undated);

        assert!(matches!(removal, SourceRemoval::Removed));
        assert_eq!(copy.metadata().unwrap().modified().unwrap(), in_2020());
    }

    /// One file reached by two ways and moved onto itself: writing the copy changed the
    /// source's date, by as little as a part of a second. Nothing is deleted, and the date
    /// that tells it is left alone.
    #[test]
    fn a_source_dated_anew_by_its_own_copy_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, copy, plan, tops) = copied_over(tmp.path());
        set_date(&source, in_2020() + std::time::Duration::from_nanos(1_000));
        let written = copy.metadata().unwrap().modified().unwrap();
        assert_ne!(written, in_2020());

        let removal = remove_moved_items(&plan, &source, &tops.undated);

        assert!(matches!(removal, SourceRemoval::Left(1)));
        assert_eq!(std::fs::read(&source).unwrap(), b"data");
        assert_eq!(copy.metadata().unwrap().modified().unwrap(), written);
    }

    /// What a merge kept is out of the plan, and out of the removal with it: the source's
    /// is the only copy of it there is.
    #[test]
    fn a_file_the_merge_kept_stays_in_the_source() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("kept.txt"), b"ours").unwrap();
        std::fs::write(dir.join("moved.txt"), b"data").unwrap();
        let mut plan = plan_of(&dir);
        plan.items.retain(|item| !item.target().ends_with("kept.txt"));

        assert!(matches!(removed(&plan, &dir), SourceRemoval::Left(1)));
        assert_eq!(std::fs::read(dir.join("kept.txt")).unwrap(), b"ours");
        assert!(!dir.join("moved.txt").exists());
    }

    /// The scenario behind the rollback that used to destroy the last copy: the source
    /// directory can be emptied, but its read-only parent will not let it be unlinked.
    /// Whatever happens, this function must not report success — and must not be given
    /// the target to delete.
    #[cfg(unix)]
    #[test]
    fn removal_reports_failure_when_the_parent_is_read_only() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let parent = tmp.path().join("locked");
        std::fs::create_dir(&parent).unwrap();
        let source = parent.join("src");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("a.txt"), b"data").unwrap();
        let plan = plan_of(&source);

        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        let outcome = removed(&plan, &source);
        // Restore write access before the assertions, so a failure still leaves a
        // removable temporary directory behind.
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            matches!(outcome, SourceRemoval::Failed(_)),
            "emptying the directory is not removing it: {outcome:?}"
        );
    }
}
