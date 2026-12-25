// SPDX-License-Identifier: GPL-3.0-or-later

use crate::copy_manager::{Cleanup, Places, Standing, WriteMode};
use crate::copy_plan::{CopyItem, CopyPlan, SymlinkMode};
use crate::file_panel::FilePanel;
use crate::progress_dialog::OperationOutcome;
use adw::prelude::*;
use gtk::ApplicationWindow;
use gtk::glib;
use gtk::glib::subclass::prelude::*;
use libadwaita as adw;
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{debug, error, info, warn};

use super::AppWindow;
use super::copy_ops::{CopyOptions, KindClash, ReplaceAll, clash_message};
use super::replace_dialog::{ConflictOperation, ReplaceDecision};
use super::transfer_dialog::Transfer;
use crate::destination::Arrival;
use crate::file_entry::{self, Named};
use crate::gfile::{Info, Kind};
use crate::journal::Journalled;
use crate::merge::{Clash, Mismatch};
use crate::traces::Copies;
use crate::transfer_look::Looked;
use crate::unreadable::Unread;

/// Whether F6 moves at once, and Shift+F6 asks through the dialog — or the other way.
pub(crate) const MOVE_AT_ONCE_KEY: &str = "move-at-once";
/// Whether a move runs with no progress window — what the dialog's switch starts from.
pub(crate) const MOVE_IN_BACKGROUND_KEY: &str = "move-in-background";

/// What becomes of a directory that already occupies the destination name.
///
/// "Replace" used to mean this silently and only ever one way: the files were poured
/// into the directory that was already there, and whatever it held besides survived.
/// For a file that is what replacing means; for a directory it is merging, which is a
/// different thing, so the user is now asked which one they meant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ExistingDir {
    /// Pour what is moved into the directory that is already there.
    #[default]
    Merge,
    /// Take the directory that is already there away first.
    Replace,
}

/// How one item fared.
enum MoveOutcome {
    Moved,
    /// Moved, all but what was not copied — files a merge kept, what changed or turned up
    /// meanwhile, special files: this many stay where they were.
    MovedLeaving(usize),
    /// Merged into a folder that had every file of it, with each kept as it was: nothing went, and
    /// this many stay where they were.
    Kept(usize),
    /// Moved, and something of the source could not be removed after it had been copied: what the
    /// disk said, and whether there are files in it still.
    NotCleared {
        error: String,
        files_left: bool,
    },
    /// Copied, and nothing of the source went: it could not be removed, as the disk said why, or
    /// it had changed, or the copy was not what it had been by then. No failure of the copy, which
    /// is there, and is journalled as one.
    Copied {
        copy: Vec<crate::journal::Item>,
        why: WhyNotMoved,
    },
    /// Failed, with the sentence that says why.
    Failed(String),
    /// Its place at the destination is taken by something the user did not answer about:
    /// that is left as it is, and nothing moved ([`Places`]).
    LeftOut(Mismatch),
    /// It could not be read, or a folder it was to replace stays for that reason, and the user
    /// had the move go on without it: what of it there is to say is in the run.
    Skipped,
    /// The user stopped the operation. Unlike a failure, that is an answer about the whole
    /// of it, so the items after this one are not tried.
    Cancelled,
}

/// Why something copied was not moved.
enum WhyNotMoved {
    /// It could not be removed.
    Refused(String),
    /// It was changed while it was copied, or another is in its place.
    Changed,
    /// The copy was: that is said of each file.
    CopyGone,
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

    /// Reads the facts off the disk, `there` being what is at the target now.
    ///
    /// Every one of them without following links, because a link is its own kind of
    /// object: a link to a folder sitting at the destination is a **file** here. A move
    /// swaps it whole, and merging into whatever it points at — possibly far outside the
    /// target folder — is never what was asked for. The conflict dialog describes it the
    /// same way, and for the same reason.
    fn look_at(
        source: &Path,
        there: Option<&Info>,
        target_dir: &Path,
        existing_dir: ExistingDir,
        cancellable: &gio::Cancellable,
    ) -> Self {
        Self {
            target_exists: there.is_some(),
            target_is_dir: there.is_some_and(|there| there.kind == Kind::Dir),
            source_is_dir: crate::gfile::is_dir(source, cancellable),
            same_filesystem: crate::gfile::same_filesystem(source, target_dir, cancellable),
            existing_dir,
        }
    }
}

/// How one move is actually carried out. What stands at the destination, and may be replaced,
/// each of the two deals with by the answer about it: a folder is moved aside first, a file is
/// replaced by the move or the copy itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveMechanism {
    /// A rename: instant and atomic.
    Rename,
    /// The copy plan and the copy engine, then `remove_moved_items`; `merging` when it pours
    /// into the folder there.
    CopyThenDelete { merging: bool },
    /// The two sides are of different kinds, which no answer in the dialog is about.
    Refused(KindClash),
}

/// Chooses how one move is carried out, from what is on disk and what the user answered.
///
/// Pure, over a snapshot, so the whole table is an ordinary unit test: no GTK, no
/// filesystem, no thread pool. Every arm is one row of it.
fn choose_move_mechanism(situation: MoveSituation) -> MoveMechanism {
    match situation {
        // Mismatched kinds. `rename` answers ENOTDIR and EISDIR, and the copy engine
        // fails just as surely a few hundred files later — neither "Replace" nor "Merge"
        // describes anything that could happen here.
        MoveSituation {
            target_exists: true, target_is_dir: false, source_is_dir: true, ..
        } => MoveMechanism::Refused(KindClash::FolderOntoFile),
        MoveSituation {
            target_exists: true, target_is_dir: true, source_is_dir: false, ..
        } => MoveMechanism::Refused(KindClash::FileOntoFolder),

        // A folder merged into a folder. `rename` cannot merge: it replaces the destination or
        // refuses it. So merging within one volume costs exactly what merging across two costs.
        MoveSituation {
            target_exists: true,
            target_is_dir: true,
            existing_dir: ExistingDir::Merge,
            ..
        } => MoveMechanism::CopyThenDelete { merging: true },

        // Nothing in the way, or something to be replaced.
        MoveSituation { same_filesystem: true, .. } => MoveMechanism::Rename,
        MoveSituation { same_filesystem: false, .. } => {
            MoveMechanism::CopyThenDelete { merging: false }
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

/// What became of the source of a move once it had been copied.
#[derive(Debug)]
struct Removal {
    /// How much of it went: files, links and folders.
    taken: usize,
    /// What was copied and is not there any more as it was copied, with all that is under it. The
    /// originals stay.
    gone: Vec<Mismatch>,
    left: SourceLeft,
}

/// What is left of a source.
#[derive(Debug)]
enum SourceLeft {
    /// Nothing: the move is complete.
    Nothing,
    /// This many files, which the copy did not take, or has not got any more.
    Files(usize),
    /// Something that could not be removed; and whether there may be files in it still.
    Refused { error: std::io::Error, files_left: bool },
}

/// Takes away from the source what the copy took over: each file and link of `plan` while
/// it is still what the plan found — the same size and time, a link leading where it did — then
/// each folder of the plan, deepest first, once it is empty and while it is a folder. Nothing
/// else: a file a merge kept, one that changed or turned up while the copy ran, one that took
/// the place of an empty folder, a special file the plan left out — those stay where they are,
/// and the folders holding them. It used to delete the whole source tree, all of that with it,
/// and none of it existed anywhere else.
///
/// **And only while its copy is there**, as the copy left it ([`Copies`]). By the time a big folder is
/// copied the first of its files may be hours old: one that had been deleted at the destination
/// since, or written over, went from the source all the same, and was nowhere then.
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
/// The copies not dated yet are given their source's date here, between the look at the source
/// and its deletion: [`Places::undated`] says why not before.
fn remove_moved_items(
    plan: &CopyPlan,
    source: &Path,
    places: &Places,
    leaving: &[PathBuf],
    cleanup: &Cleanup,
) -> Removal {
    use crate::gfile;
    let until = cleanup.until(source);
    let dates = crate::copy_manager::Dates::default();
    let mut first_error = None;
    let (mut taken, mut gone) = (0, Vec::new());
    // The folder the copy went to: the plan begins with what is at the top of it.
    let folder = plan.items.first().and_then(|top| top.target().parent()).unwrap_or(source);
    let copies = Copies::in_folder(folder, &places.traces, cleanup.until(folder));
    let around = crate::within::Within::around(source, until);
    let (mut copies, mut around) = match (copies, around) {
        (Ok(copies), Ok(around)) => (copies, around),
        (Err(error), _) | (_, Err(error)) => {
            return Removal { taken, gone, left: SourceLeft::Refused { error, files_left: true } };
        }
    };

    let mut folders = Vec::new();
    // The folder whose copy is gone: nothing under it is asked about.
    let mut stays: Option<&Path> = None;
    for item in &plan.items {
        // Given up: nothing more is looked at, and nothing deleted.
        if until.is_cancelled() {
            break;
        }
        let target = item.target();
        if stays.is_some_and(|folder| target.starts_with(folder)) {
            continue;
        }
        let there = copies.has(target);
        if !matches!(there, Ok(true)) && matches!(item, CopyItem::Directory { .. }) {
            stays = Some(target);
        }
        match there {
            Ok(true) => {}
            Ok(false) => {
                gone.push(Mismatch { target: target.to_path_buf(), clash: Clash::Gone });
                continue;
            }
            Err(error) => {
                let given_up = gfile::is_cancelled(&error);
                first_error.get_or_insert(error);
                if given_up {
                    folders.clear();
                    break;
                }
                continue;
            }
        }
        if matches!(item, CopyItem::Directory { .. }) {
            folders.push(item);
            continue;
        }
        if let CopyItem::File { modified, .. } = item
            && places.undated.contains(target)
            && gfile::query(item.source(), false, until).is_ok_and(|now| as_planned(item)(&now))
        {
            dates.carry(target, *modified, cleanup.until(target));
        }
        match around.delete(item.source(), as_planned(item), until) {
            Ok(()) => taken += 1,
            // Not what was copied, or gone by itself: nothing for the move to take away.
            Err(error)
                if crate::within::is_another(&error)
                    || error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
        if !until.is_cancelled() {
            cleanup.heard();
        }
    }

    for item in folders.into_iter().rev() {
        let folder = item.source();
        if until.is_cancelled() {
            break;
        }
        match around.delete(folder, as_planned(item), until) {
            Ok(()) => taken += 1,
            // Not empty is what a folder with something left in it says — each backend in
            // words of its own, so it is asked rather than read off the error. Something
            // passed over for its name counts.
            Err(error)
                if crate::within::is_another(&error)
                    || error.kind() == std::io::ErrorKind::NotFound
                    || gfile::holds_anything(folder, until).unwrap_or(false) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
        if !until.is_cancelled() {
            cleanup.heard();
        }
    }

    // Gone only where the disk says so. That it could not be asked used to pass for that, and
    // with a server that had stopped answering the move counted as done.
    let left = match gfile::query(source, false, until) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => SourceLeft::Nothing,
        Err(error) => SourceLeft::Refused { error: first_error.unwrap_or(error), files_left: true },
        Ok(_) => {
            let (files, all) = files_under(source, leaving, cleanup);
            match first_error {
                Some(error) => SourceLeft::Refused { error, files_left: files > 0 || !all },
                None => SourceLeft::Files(files),
            }
        }
    };
    Removal { taken, gone, left }
}

/// Whether what is at the source of `item` now is what the plan found there, as it was.
fn as_planned(item: &CopyItem) -> impl FnOnce(&Info) -> bool + Send + 'static {
    let item = item.clone();
    move |now| match item {
        CopyItem::File { size, modified, .. } => {
            now.kind == Kind::File && now.size == size && now.modified == modified
        }
        CopyItem::Symlink { link_target, .. } => {
            now.kind == Kind::Symlink && now.symlink_target == Some(link_target)
        }
        CopyItem::Directory { .. } => now.kind == Kind::Dir,
    }
}

/// How many files and links are at `path` and under it, the disks in `leaving` not looked into; and
/// whether that is all, or something would not be looked into. Blocking.
fn files_under(path: &Path, leaving: &[PathBuf], cleanup: &Cleanup) -> (usize, bool) {
    use crate::gfile;
    let until = cleanup.until(path);
    // A loop over a stack of its own: a call for each folder overflowed the thread's stack
    // in a tree some thousands of folders deep.
    let (mut count, mut all) = (0, true);
    let mut stack = vec![(path.to_path_buf(), None)];
    while let Some((entry, info)) = stack.pop() {
        if leaving.contains(&entry) {
            continue;
        }
        // What its folder's listing said it is, or else what it says itself.
        match info.map_or_else(|| gfile::query(&entry, false, until), Ok) {
            Ok(info) if info.kind == Kind::Dir => {
                match gfile::list_children(&entry, until) {
                    Ok(children) => {
                        // What no name could reach stays as well, and is counted with the rest.
                        count += children.passed_over.len();
                        let below = children.entries.into_iter();
                        stack.extend(below.map(|child| (entry.join(child.name), child.info)));
                    }
                    Err(_) => all = false,
                }
                cleanup.heard();
            }
            Ok(_) => count += 1,
            Err(error) => all &= error.kind() == std::io::ErrorKind::NotFound,
        }
    }
    (count, all)
}

/// The outcomes of the items moved so far: so that the end shows one toast rather than
/// one per item.
#[derive(Clone, Default)]
struct MoveTally {
    moved: usize,
    failed: usize,
    /// What the user had it go on without: no failure, nor anything moved.
    skipped: usize,
    /// How many of the `moved` left something where they were.
    in_part: usize,
    /// Where each moved thing was and where it went, and whether it poured into a folder
    /// that was there: what the journal keeps, and what undoing moves back — but what was
    /// merged.
    items: Vec<(PathBuf, PathBuf, bool)>,
    /// What went wrong first, for the journal; the user has been told each time.
    first_error: Option<String>,
    /// What the items that were not moved have left at the destination: a copy of a part of
    /// each, stopped or broken off, the source being whole. Undone as any copy is.
    parts: Vec<crate::journal::Item>,
    /// What was copied whole and not moved, nothing having gone from the source; and whether that
    /// was for its having changed. Undone as any copy is.
    copied: Vec<(crate::journal::Item, bool)>,
    /// When the walk began.
    began: i64,
}

impl MoveTally {
    fn total(&self) -> usize {
        self.moved + self.failed + self.skipped
    }

    /// How it ended, for the journal.
    fn outcome(&self, cancelled: bool) -> crate::journal::Outcome {
        use crate::journal::Outcome;
        match &self.first_error {
            _ if cancelled => Outcome::Cancelled,
            None if self.failed == 0 => Outcome::Completed,
            error => Outcome::Failed(error.clone().unwrap_or_default()),
        }
    }

    /// Of a move back, `asked` items of it: whether it left anything undone, or `None` where
    /// nothing went back at all, and it can be asked for again.
    fn undone(&self, asked: usize) -> Option<bool> {
        (self.moved > 0).then_some(self.moved < asked || self.in_part > 0)
    }
}

/// One item to move, as the questions left it: where from, where to, and what to do with
/// what is already there.
#[derive(Clone, Debug)]
struct Planned {
    source: PathBuf,
    target: PathBuf,
    /// The folder `target` is in, and the name given there, if one was: what a copy of it
    /// is planned into and named by.
    arrival: Arrival,
    /// What was answered about what stood at `target`. `None`: nothing did, so nobody answered
    /// about anything there, and it goes only where nothing is still ([`Places`]).
    standing: Option<Standing>,
    /// The disks mounted inside it, where it goes by copying: they stay, as the user was told.
    /// Moved within its own disk, a folder takes them along.
    leaving: Vec<PathBuf>,
}

impl Planned {
    /// Why it cannot go to its place, `there` being what is in it now: something nobody
    /// answered about — another move's, that went first while this one waited for the same
    /// disk, or another program's.
    fn left_out(&self, there: Option<&Info>) -> Option<Clash> {
        match (&self.standing, there?) {
            (None, _) => Some(Clash::Arrived),
            (Some(Standing::Replace(seen)), there) if !there.still(seen) => Some(Clash::Changed),
            (Some(_), _) => None,
        }
    }

    /// The answer about a folder in its place, as [`choose_move_mechanism`] takes it.
    fn existing_dir(&self) -> ExistingDir {
        match self.standing {
            Some(Standing::Replace(_)) => ExistingDir::Replace,
            Some(Standing::Merge) | None => ExistingDir::Merge,
        }
    }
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
    /// What was answered about it.
    files: crate::merge::Answer,
    /// The places the items planned so far go to: a later item of the same name is left
    /// out, as [`super::copy_ops::ConflictResolution::taken`] has it for a copy.
    claimed: std::collections::HashSet<PathBuf>,
    /// The places whose items of one name have been said to be left out: once a name.
    said: std::collections::HashSet<PathBuf>,
}

impl Decisions {
    /// Takes the item `looked` at into the move, and its place with it, by the answer about what
    /// is `standing` there.
    fn plan(&mut self, looked: &Looked, target: PathBuf, standing: Option<Standing>) {
        let (source, arrival) = (looked.source.clone(), looked.arrival.clone());
        let mut planned = Planned { source, target, arrival, standing, leaving: Vec::new() };
        let situation = MoveSituation::of(looked, planned.existing_dir());
        if matches!(choose_move_mechanism(situation), MoveMechanism::CopyThenDelete { .. }) {
            planned.leaving = looked.mounted.clone();
        }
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
    Rename,
    /// The plan settled for what a folder merged into holds already, and the places it goes
    /// to; `merging` when it pours into one.
    Copy {
        settled: Box<(crate::merge::Settled, Places)>,
        merging: bool,
    },
    Refused(String),
    /// Its place is taken by something nobody answered about ([`MoveOutcome::LeftOut`]).
    LeftOut(Clash),
}

/// What the operation's thread hands back.
struct MoveRun {
    tally: MoveTally,
    /// Copied, but the original could not be removed: each says so in a window of its own.
    left_behind: Vec<LeftBehind>,
    /// Moved all but this many files, which stay where they were: a toast each.
    left: Vec<(PathBuf, usize)>,
    /// What was not moved, its place at the destination being taken.
    mismatches: Vec<Mismatch>,
    /// What could not be read, and the folders that for that reason replaced nothing.
    unread: Vec<Unread>,
    not_replaced: Vec<PathBuf>,
    /// What the copies left out — online documents, special files — said in a toast each.
    skipped: Vec<String>,
    /// What the move left for the user to see to: a folder beside its place under a hidden
    /// name, not put back after a failure, not deleted after success.
    cleanup: Cleanup,
    cancelled: bool,
}

/// An original that could not be removed once it was copied, or not all of it.
struct LeftBehind {
    source: PathBuf,
    target: PathBuf,
    /// What the disk said.
    error: String,
    remains: Remains,
}

/// What there is of such an original.
enum Remains {
    /// All of it.
    Everything,
    /// A part, and the rest is only in the copy.
    APart,
    /// The folder, with no files in it.
    NoFiles,
}

impl LeftBehind {
    /// The words of its window: the paths and the reason, while the user can still connect them to
    /// what they picked, and where the files are now. It used to say of each of them that both
    /// copies were on the disk, with the original emptied and its folder alone left.
    fn message(&self) -> String {
        let shown = crate::utils::format_path_for_display;
        let (source, target, error) = (shown(&self.source), shown(&self.target), &self.error);
        match self.remains {
            Remains::Everything => tr!(
                "The data was copied, but the original \"{}\" could not be removed:\n\n{}\n\nBoth copies are still on disk.",
                source,
                error
            ),
            Remains::APart => tr!(
                "The original \"{}\" could be removed only in part:\n\n{}\n\nWhat has gone from it is now only in the copy, \"{}\".",
                source,
                error,
                target
            ),
            Remains::NoFiles => tr!(
                "The files were moved, but the folder \"{}\" could not be removed:\n\n{}\n\nThere are no files left in it: all of them are now in \"{}\".",
                source,
                error,
                target
            ),
        }
    }
}

impl MoveRun {
    fn stopped(
        tally: MoveTally,
        progress: &crate::progress_dialog::MultiFileProgressReporter,
        cancelled: bool,
    ) -> Self {
        MoveRun {
            tally,
            left_behind: Vec::new(),
            left: Vec::new(),
            mismatches: Vec::new(),
            unread: Vec::new(),
            not_replaced: Vec::new(),
            skipped: Vec::new(),
            cleanup: Cleanup::of(progress),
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
        sources: &[Named],
        target_dir: &Path,
        source_panel: &FilePanel,
        target_panel: &FilePanel,
    ) {
        let paths = file_entry::paths_of(sources);
        let source_panel = source_panel.clone();
        let fallback = target_panel.clone();
        let window = parent_window.clone();
        Self::show_transfer_dialog(
            parent_window,
            Transfer::Move,
            sources,
            target_dir,
            target_panel,
            move |options, arrival| {
                let panel = Self::panel_at(&window, &arrival.folder).unwrap_or(fallback);
                // The dialog has judged where the files go: no second look at that.
                Self::move_files_multiple(
                    &paths,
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
                        match answer {
                            Some(files) => decisions.files = files,
                            // Called off: nothing moves — said as a cancelled move is, which also
                            // lets an undo that asked go.
                            None => decisions.cancelled = true,
                        }
                        Self::start_moving(
                            &window, &items, decisions, asked, began, journalled, options,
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
            let source = item.source.clone();
            index += 1;
            if item.source_info.is_none() {
                asking.decisions.messages.push(tr!(
                    "The file or directory does not exist:\n{}",
                    crate::utils::format_path_for_display(&source)
                ));
                continue;
            }
            if item.mounted.contains(&source) {
                asking.decisions.messages.push(tr!(
                    "\"{}\" was not moved: a disk or a server is connected there. What is on it can be copied with F5.",
                    crate::utils::format_path_for_display(&source)
                ));
                asking.decisions.refused += 1;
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
            let Some(there) = item.there.clone() else {
                asking.decisions.plan(&item, target, None);
                continue;
            };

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

            if asking.replace_all.covers(folder) && !item.holds_a_source {
                // "Replace all" carries the replacing answer to every item of its kind it
                // sweeps up, the way ConflictResolution::accept_replacing does for a copy.
                asking.decisions.plan(&item, target, Some(Standing::Replace(there)));
                continue;
            }

            // The "Replace all" button appears only when more items are still to come
            let has_more = index < asking.items.len();
            let window = asking.window.clone();
            let (asked, asked_target) = (item.clone(), target.clone());
            Self::show_replace_dialog(
                &window,
                &asked,
                &asked_target,
                ConflictOperation::Move,
                has_more,
                move |decision| {
                    // An Fn callback, so the state is cloned on every call
                    let mut asking = asking.clone();
                    let mut plan =
                        |standing| asking.decisions.plan(&item, target.clone(), Some(standing));
                    match decision {
                        ReplaceDecision::Replace => plan(Standing::Replace(there.clone())),
                        ReplaceDecision::ReplaceAll => {
                            plan(Standing::Replace(there.clone()));
                            asking.replace_all.set(folder);
                        }
                        // Offered only when there is a real directory on both sides
                        // (`can_merge`). This is the one answer `rename` cannot express,
                        // so it costs a copy and a delete even within one volume.
                        ReplaceDecision::Merge => {
                            plan(Standing::Merge);
                            asking.decisions.merges.push(super::merge_question::Pour {
                                source: source.clone(),
                                target: target.clone(),
                                leaving: item.mounted.clone(),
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
        Self::ask_about_disks(asking);
    }

    /// Asks whether to move what goes by copying without the disks mounted inside it, if there are
    /// any: a disk stays where it is, and so do the folders it is in. It used to be copied with the
    /// rest, and everything on it deleted after.
    fn ask_about_disks(asking: Asking) {
        let Asking { window, mut decisions, then, .. } = asking;
        let planned = &decisions.planned;
        let disks: Vec<PathBuf> = planned.iter().flat_map(|item| item.leaving.clone()).collect();
        let Some(said) = super::helpers::disks_that_stay(&disks, planned.len() == 1) else {
            return then(decisions);
        };
        let heading = match planned.as_slice() {
            [one] => {
                let name = one.source.file_name().unwrap_or_default().to_string_lossy();
                tr!("Move the folder \"{}\"?", name)
            }
            many => tr!("Move {n} item?" | "Move {n} items?" % many.len()),
        };
        let go_on = match disks.as_slice() {
            [_] => tr!("Move everything but the disk"),
            _ => tr!("Move everything but the disks"),
        };
        let dialog = crate::ui::question(&heading, &said);
        dialog.add_responses(&[("cancel", &tr!("Cancel")), ("move", &go_on)]);
        dialog.set_default_response(Some("move"));
        dialog.set_close_response("cancel");
        dialog.choose(Some(&window), gio::Cancellable::NONE, move |answer| {
            decisions.cancelled = answer != "move";
            then(decisions);
        });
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
        let tally = MoveTally { failed: decisions.refused, began, ..MoveTally::default() };
        if decisions.cancelled || decisions.planned.is_empty() {
            let window = window.downcast_ref::<AppWindow>();
            Self::report_move_result(window, tally, asked, decisions.cancelled, journalled);
            return;
        }

        // Answered "Merge", not merely left at the default an item with nothing in its way
        // has: counted so, every move looked like a merge and took a turn at its disk.
        let merges = !decisions.merges.is_empty();
        let (planned, files) = (decisions.planned, decisions.files);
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
                let ui = crate::thread_pool::Carried::new(window);
                crate::thread_pool::spawn_own("operation", move || {
                    let run = Self::carry_out_moves(&planned, tally, &progress, write_mode, &files);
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
        files: &crate::merge::Answer,
    ) -> MoveRun {
        let cancellable = &progress.cancellable;
        // The plan of what copying `item` takes, settled by the answers: about its place, which
        // is the one the plan makes at the top, and about the files in a folder it is merged
        // into. Named only by a name the user gave: otherwise a copy's plan names it itself, as
        // F5's does — the target may end in a Drive id, which a native move keeps and a copy
        // would turn into the title.
        let plan_of = |item: &Planned| {
            // Of a disk mounted since the questions nobody has said that it stays.
            let mounted = crate::mounts::inside([item.source.as_path()]).concat();
            if let Some(disk) = mounted.iter().find(|disk| !item.leaving.contains(disk)) {
                return Err(crate::errors::FmError::io(
                    crate::within::another_disk_at(disk),
                    tr!(
                        "Moving {} to {}",
                        crate::utils::format_path_for_display(&item.source),
                        crate::utils::format_path_for_display(&item.target)
                    ),
                ));
            }
            let folder = item.arrival.folder.as_path();
            let answers = item
                .standing
                .iter()
                .map(|standing| (item.source.clone(), standing.clone()))
                .collect();
            let plan = crate::copy_plan::build_copy_plan_named(
                std::slice::from_ref(&item.source),
                folder,
                item.arrival.rename.as_deref(),
                // A link moved is a link: skipped, it would go with its source.
                SymlinkMode::Preserve,
                &item.leaving,
                crate::copy_plan::Unreadable::Asked(progress, &answers),
                cancellable,
            )?;
            Places::settle(plan, folder, &answers, files, cancellable)
        };

        let mut steps = Vec::with_capacity(planned.len());
        for item in planned {
            if progress.checkpoint() {
                return MoveRun::stopped(tally, progress, true);
            }
            let there = crate::gfile::query(&item.target, false, cancellable).ok();
            if let Some(clash) = item.left_out(there.as_ref()) {
                steps.push(Step::LeftOut(clash));
                continue;
            }
            let situation = MoveSituation::look_at(
                &item.source,
                there.as_ref(),
                &item.arrival.folder,
                item.existing_dir(),
                cancellable,
            );
            steps.push(match choose_move_mechanism(situation) {
                MoveMechanism::Rename => Step::Rename,
                MoveMechanism::CopyThenDelete { merging } => match plan_of(item) {
                    Ok(settled) => Step::Copy { settled: Box::new(settled), merging },
                    Err(error) if error.is_cancelled() => {
                        return MoveRun::stopped(tally, progress, true);
                    }
                    Err(error) => Step::Refused(error.to_string()),
                },
                // Reachable even though the questions checked for this: the disk can
                // change in between.
                MoveMechanism::Refused(clash) => {
                    let operation = ConflictOperation::Move;
                    Step::Refused(clash.message_at(&item.target, operation, cancellable))
                }
            });
        }
        let (bytes, files) = steps.iter().fold((0, 0), |(bytes, files), step| match step {
            Step::Copy { settled, .. } => {
                (bytes + settled.0.plan.total_bytes, files + settled.0.plan.file_count())
            }
            _ => (bytes, files),
        });
        progress.set_total(bytes, files);

        // Two items under names the disk takes for one: the second does not go over the first,
        // whose original is gone, whatever was answered about what stood there before.
        let twins = crate::copy_manager::twins(planned.iter().map(|item| item.target.as_path()));
        let mut went = std::collections::HashSet::new();

        let mut run = MoveRun::stopped(tally, progress, false);
        for (index, (item, mut step)) in planned.iter().zip(steps).enumerate() {
            if progress.checkpoint() {
                run.cancelled = true;
                return run;
            }
            let arrived = |earlier| went.contains(&earlier);
            let target_of = |index: usize| planned[index].target.as_path();
            if let Some(earlier) =
                crate::copy_manager::taken_by(&twins, index, arrived, target_of, cancellable)
            {
                let name = earlier.file_name().unwrap_or_default().to_string_lossy();
                step = Step::LeftOut(Clash::OneName(name.into_owned()));
            }
            let merged = matches!(step, Step::Copy { merging: true, .. });
            let left_out =
                |clash| MoveOutcome::LeftOut(Mismatch { target: item.target.clone(), clash });
            let outcome = match step {
                Step::Refused(message) => MoveOutcome::Failed(message),
                Step::LeftOut(clash) => left_out(clash),
                Step::Copy { settled, .. } => {
                    let (settled, places) = *settled;
                    Self::move_by_copying(item, settled, places, progress, write_mode, &mut run)
                }
                // Within one volume a move is atomic and instant. Replacing a folder needs
                // the old one moved aside first — a move refuses a destination directory
                // that is not empty — which is what `rename_over` does.
                Step::Rename => {
                    let over = match &item.standing {
                        Some(Standing::Replace(seen)) => Some(seen),
                        Some(Standing::Merge) | None => None,
                    };
                    let aside_before = run.cleanup.len();
                    match crate::copy_manager::rename_over(
                        &item.source,
                        &item.target,
                        over,
                        &run.cleanup,
                        cancellable,
                    ) {
                        Ok(()) => {
                            info!(source = %item.source.display(), target = %item.target.display(), "Moved natively");
                            MoveOutcome::Moved
                        }
                        Err(error) if error.is_cancelled() => MoveOutcome::Cancelled,
                        // Turned up, or changed, between the look and the move.
                        Err(error) if error.is_already_there() => left_out(match item.standing {
                            Some(_) => Clash::Changed,
                            None => Clash::Arrived,
                        }),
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
                            let left_beside = run.cleanup.len() > aside_before;
                            if falls_back_to_copying(code, native) && !left_beside {
                                info!(source = %item.source.display(), %error, "The backend cannot move this; copying it instead");
                                // rename_over has put back anything it displaced, so the
                                // copy starts from the state the move found. Its size
                                // joins the total now.
                                match plan_of(item) {
                                    Ok((settled, places)) => {
                                        progress.total_bytes.fetch_add(
                                            settled.plan.total_bytes,
                                            std::sync::atomic::Ordering::Relaxed,
                                        );
                                        progress.file_count.fetch_add(
                                            settled.plan.file_count(),
                                            std::sync::atomic::Ordering::Relaxed,
                                        );
                                        Self::move_by_copying(
                                            item, settled, places, progress, write_mode, &mut run,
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
            if matches!(
                outcome,
                MoveOutcome::Moved
                    | MoveOutcome::MovedLeaving(_)
                    | MoveOutcome::Kept(_)
                    | MoveOutcome::NotCleared { .. }
                    | MoveOutcome::Copied { .. }
            ) {
                went.insert(index);
            }
            let tally = &mut run.tally;
            let left_behind = |error, remains| LeftBehind {
                source: item.source.clone(),
                target: item.target.clone(),
                error,
                remains,
            };
            // How many files stayed. None, where all that did is what could not be read, which
            // is said.
            if let MoveOutcome::MovedLeaving(left @ 1..) | MoveOutcome::Kept(left @ 1..) = outcome {
                run.left.push((item.source.clone(), left));
            }
            if matches!(
                outcome,
                MoveOutcome::Moved | MoveOutcome::MovedLeaving(_) | MoveOutcome::NotCleared { .. }
            ) {
                tally.moved += 1;
                tally.items.push((item.source.clone(), item.target.clone(), merged));
            }
            match outcome {
                MoveOutcome::Moved => {}
                MoveOutcome::MovedLeaving(_) => tally.in_part += 1,
                MoveOutcome::Kept(_) => tally.skipped += 1,
                MoveOutcome::NotCleared { error, files_left } => {
                    tally.in_part += 1;
                    tally.first_error.get_or_insert(error.clone());
                    let remains = if files_left { Remains::APart } else { Remains::NoFiles };
                    run.left_behind.push(left_behind(error, remains));
                }
                MoveOutcome::Copied { copy, why } => {
                    let changed = matches!(why, WhyNotMoved::Changed);
                    tally.copied.extend(copy.into_iter().map(|copy| (copy, changed)));
                    match why {
                        WhyNotMoved::Refused(error) => {
                            tally.failed += 1;
                            tally.first_error.get_or_insert(error.clone());
                            run.left_behind.push(left_behind(error, Remains::Everything));
                        }
                        WhyNotMoved::Changed | WhyNotMoved::CopyGone => tally.skipped += 1,
                    }
                }
                MoveOutcome::Cancelled => {
                    run.cancelled = true;
                    return run;
                }
                MoveOutcome::Failed(message) => {
                    tally.failed += 1;
                    tally.first_error.get_or_insert(message);
                }
                MoveOutcome::Skipped => tally.skipped += 1,
                MoveOutcome::LeftOut(mismatch) => {
                    let name = mismatch.target.file_name().unwrap_or_default().to_string_lossy();
                    tally.failed += 1;
                    tally.first_error.get_or_insert_with(|| {
                        clash_message(&mismatch.clash, &name, ConflictOperation::Move)
                    });
                    run.mismatches.push(mismatch);
                }
            }
        }
        run
    }

    /// Moves one item by copying it and then removing the source: what crossing
    /// filesystems takes, and merging within one; and where a backend refuses a native
    /// move ([`falls_back_to_copying`]), what the move turns into. What was not copied, its
    /// place being taken or for want of contents, goes into `run`, to be said at the end.
    fn move_by_copying(
        item: &Planned,
        settled: crate::merge::Settled,
        mut places: Places,
        progress: &crate::progress_dialog::MultiFileProgressReporter,
        write_mode: WriteMode,
        run: &mut MoveRun,
    ) -> MoveOutcome {
        let mut plan = settled.plan;
        let unread = run.unread.len();
        let result = crate::copy_manager::execute_copy_part(
            &plan,
            progress,
            write_mode,
            &mut places,
            &run.cleanup,
        );
        let source = &item.source;
        // Its place taken while it waited: nothing was copied, so nothing goes from the source.
        if let Some(mismatch) = places.nothing_went() {
            return MoveOutcome::LeftOut(mismatch);
        }
        run.mismatches.extend(settled.mismatches);
        run.mismatches.append(&mut places.left);
        run.unread.append(&mut plan.unread);
        run.unread.append(&mut places.unread);
        run.not_replaced.append(&mut plan.not_replaced);
        run.not_replaced.append(&mut places.not_replaced);
        // What was left out was not copied: its original stays.
        places.drop_left_out(&mut plan);
        match result {
            // Nothing at all was copied — the selection was one Google document. That is
            // a move that did not happen, not a copy left beside its source.
            Ok(()) if plan.items.is_empty() && !plan.skipped.is_empty() => {
                warn!(source = %source.display(), "Nothing to move: no contents");
                MoveOutcome::Failed(plan.left_out_messages().join(" "))
            }
            Ok(()) if plan.items.is_empty() && run.unread.len() > unread => MoveOutcome::Skipped,
            // What was copied goes from the source, and only that: what the copy left out
            // — a Google document has no copy anywhere else, an archive's `..` no name to
            // reach it by — stays, and is said.
            Ok(()) => {
                run.skipped.extend(plan.left_out_messages());
                let removal =
                    remove_moved_items(&plan, source, &places, &item.leaving, &run.cleanup);
                let Removal { taken, mut gone, left } = removal;
                info!(source = %source.display(), target = %item.target.display(), taken, gone = gone.len(), ?left, "Copied, and removed from its place");
                // The copy itself, whole: there is nothing at its place to call a copy.
                if let Some(top) = gone.iter().position(|gone| gone.target == item.target) {
                    return MoveOutcome::LeftOut(gone.swap_remove(top));
                }
                let copy_gone = !gone.is_empty();
                run.mismatches.append(&mut gone);
                let why = match left {
                    SourceLeft::Nothing => return MoveOutcome::Moved,
                    SourceLeft::Files(left) if places.done.is_empty() => {
                        return MoveOutcome::Kept(left);
                    }
                    SourceLeft::Refused { error, .. } if places.done.is_empty() => {
                        return MoveOutcome::Failed(crate::copy_manager::why(&error));
                    }
                    SourceLeft::Files(left) if taken > 0 => return MoveOutcome::MovedLeaving(left),
                    SourceLeft::Files(_) if copy_gone => WhyNotMoved::CopyGone,
                    SourceLeft::Files(_) => WhyNotMoved::Changed,
                    SourceLeft::Refused { error, files_left } => {
                        let error = crate::copy_manager::why(&error);
                        if taken > 0 {
                            return MoveOutcome::NotCleared { error, files_left };
                        }
                        WhyNotMoved::Refused(error)
                    }
                };
                let copy = Self::copied_part(item, &plan, &mut places, progress);
                MoveOutcome::Copied { copy, why }
            }
            // Nothing goes from the source now, and what has been copied stays: gigabytes of a
            // folder may be there, to go on from. It is journalled as the copy it is.
            Err(error) => {
                run.tally.parts.extend(Self::copied_part(item, &plan, &mut places, progress));
                if error.is_cancelled() {
                    return MoveOutcome::Cancelled;
                }
                error!(%error, "Move failed");
                MoveOutcome::Failed(error.to_string())
            }
        }
    }

    /// What a move that did not go through has made of `item` at the destination, for the journal: a
    /// copy like any other.
    fn copied_part(
        item: &Planned,
        plan: &CopyPlan,
        places: &mut Places,
        progress: &crate::progress_dialog::MultiFileProgressReporter,
    ) -> Vec<crate::journal::Item> {
        let made = std::mem::take(&mut places.made);
        let made = crate::copy_manager::made_by(made, &places.traces, progress);
        super::copy_ops::journal_items(plan, &places.done, &made, &item.arrival.folder)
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
        let stopped_short = run.cancelled || run.tally.failed > 0 || !run.left_behind.is_empty();
        let left_messages = run.cleanup.into_messages();
        let left_aside = (stopped_short && !left_messages.is_empty()).then(|| {
            let reasons: Vec<&str> =
                run.tally.first_error.iter().chain(&left_messages).map(String::as_str).collect();
            reasons.join("\n\n")
        });
        let outcome = match (&run.tally.first_error, &left_aside) {
            (_, Some(reason)) => OperationOutcome::Failed(reason.clone()),
            _ if run.cancelled => OperationOutcome::Cancelled,
            (Some(error), _) if stopped_short => OperationOutcome::Failed(error.clone()),
            _ => OperationOutcome::Completed,
        };
        crate::operations::end(id, outcome);
        if let (Some(app_window), Some(_)) = (app_window, &left_aside) {
            app_window.report_failed_operation(&left_messages.join("\n"));
        }

        // A half-done move is the one outcome the toast cannot express: it has to name the
        // path that was left behind, and say where the data is. That is worth a window.
        for left in &run.left_behind {
            if let Some(app_window) = app_window {
                Self::show_error_dialog(app_window, &tr!("Move error"), &left.message());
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
            for message in &left_messages {
                app_window.show_toast(message);
            }
        }
        // Named below the folder moved into; below several, in full.
        let below = match arrived.as_slice() {
            [one] => one,
            _ => Path::new(""),
        };
        let moving = ConflictOperation::Move;
        app_window.say_what_was_left_out(
            moving,
            super::copy_ops::mismatch_messages(&run.mismatches, below, moving),
            &run.not_replaced,
            &run.unread,
        );
    }

    /// The outcome of the whole operation: what moved, in one toast and in the journal, and
    /// then what was copied of the items that did not.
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
        match journalled {
            Journalled::New => Self::report_moved(window, &tally, asked, cancelled),
            Journalled::UndoOf(id) => Self::report_moved_back(window, &tally, asked, id),
        }
        Self::report_copies(window, tally, cancelled);
    }

    /// A move back, which is journalled as the undoing of the move it takes back.
    fn report_moved_back(window: Option<&AppWindow>, tally: &MoveTally, asked: usize, id: u64) {
        let undone = tally.undone(asked);
        crate::journal::end_undo(id, undone);
        // What stayed of an item is said by name after this.
        let message = match undone {
            None => return,
            Some(true) if tally.moved < asked => {
                tr!("Move undone in part: {} of {} put back", tally.moved, asked)
            }
            Some(true) => tr!("Move undone in part"),
            Some(false) => {
                tr!("Move undone: {n} item put back"
                    | "Move undone: {n} items put back" % tally.moved)
            }
        };
        if let Some(window) = window {
            window.show_toast(&message);
        }
    }

    fn report_moved(window: Option<&AppWindow>, tally: &MoveTally, asked: usize, cancelled: bool) {
        use crate::journal::{Item, Kind, Operation};
        if tally.total() == 0 {
            return;
        }

        let items = tally
            .items
            .iter()
            .map(|(from, to, merged)| Item {
                merged: *merged,
                ..Item::new(Some(from), Some(to), false)
            })
            .collect();
        let outcome = tally.outcome(cancelled);
        let id =
            crate::journal::record(Operation::new(Kind::Move, tally.began, items, asked, outcome));

        let message = if tally.moved == tally.total() {
            tr!("{n} item moved" | "{n} items moved" % tally.moved)
        } else if tally.moved == 0 {
            // Said with what there is of it at the destination (`report_copies`).
            if !tally.parts.is_empty() || !tally.copied.is_empty() {
                return;
            }
            tr!("Nothing was moved")
        } else {
            // Every failure has its own reason, and each is already in the log
            tr!("Moved {} of {}", tally.moved, tally.total())
        };

        if let Some(window) = window {
            match id {
                Some(id) => window.show_toast_with_undo(&message, id),
                None => window.show_toast(&message),
            }
        }
    }

    /// Says what was copied of the items that were not moved, and journals it as a copy, after
    /// the move: Ctrl+Z takes the copy away first, and then moves the rest back.
    ///
    /// It used to stay with nothing said, and Ctrl+Z went on to the operation before.
    ///
    /// Not so with an item some of whose source is gone: the copy is all there is of that. That is a
    /// move, if not a whole one ([`MoveOutcome::NotCleared`]).
    fn report_copies(window: Option<&AppWindow>, tally: MoveTally, cancelled: bool) {
        use crate::journal::{Kind, Operation};
        let outcome = tally.outcome(cancelled);
        let parts = match tally.parts.as_slice() {
            [] => None,
            [one] => Some(tr!(
                "\"{}\" was not moved: only a part of it was copied, and the original is untouched",
                one.name()
            )),
            many => Some(tr!(
                "{n} item was not moved: only a part of it was copied, and the original is untouched"
                    | "{n} items were not moved: only a part of each was copied, and the originals are untouched"
                        % many.len()
            )),
        };
        let copied = match tally.copied.as_slice() {
            [] => None,
            [(one, true)] => Some(tr!(
                "\"{}\" was copied but not moved: the original has changed meanwhile and stays where it was",
                one.name()
            )),
            [(one, false)] => Some(tr!(
                "\"{}\" was copied but not moved: the original stays where it was",
                one.name()
            )),
            many => Some(tr!("{n} item was copied but not moved: the original stays where it was"
                | "{n} items were copied but not moved: the originals stay where they were"
                    % many.len())),
        };
        let copied_items = tally.copied.into_iter().map(|(copy, _)| copy).collect();
        for (message, items) in [(parts, tally.parts), (copied, copied_items)] {
            let Some(message) = message else { continue };
            let asked = items.len();
            let copy = Operation::new(Kind::Copy, tally.began, items, asked, outcome.clone());
            let undoable = copy.undoable();
            let id = crate::journal::record(copy);
            if let Some(window) = window {
                match id.filter(|_| undoable) {
                    Some(id) => window.show_toast_with_undo(&message, id),
                    None => window.show_toast(&message),
                }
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
        assert_eq!(
            deep::on_a_small_stack(move || files_under(&top, &[], &Cleanup::default())),
            (1, true)
        );
    }

    #[test]
    fn the_files_left_are_counted_without_a_question_about_each() {
        let tmp = tempfile::TempDir::new().unwrap();
        let count = |files: usize| {
            let folder = tmp.path().join(files.to_string());
            std::fs::create_dir(&folder).unwrap();
            for n in 0..files {
                std::fs::write(folder.join(n.to_string()), b"").unwrap();
            }
            crate::gfile::asked::by(|| files_under(&folder, &[], &Cleanup::default()))
        };
        assert_eq!((count(5), count(50)), ((2, (5, true)), (2, (50, true))));
    }

    #[cfg(unix)]
    #[test]
    fn same_filesystem_in_tmpdir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("test.txt");
        std::fs::write(&file, "hello").unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir(&sub).unwrap();

        assert!(crate::gfile::same_filesystem(&file, &sub, &crate::gfile::never()));
    }

    #[cfg(unix)]
    #[test]
    fn same_filesystem_nonexistent_returns_false() {
        let tmp = tempfile::TempDir::new().unwrap();
        let nonexistent = tmp.path().join("no_such_file");
        assert!(!crate::gfile::same_filesystem(&nonexistent, tmp.path(), &crate::gfile::never()));
    }

    /// A broken link has no target to resolve, so following it used to fail here and
    /// report "different filesystems" for a move that is really a plain rename.
    #[cfg(unix)]
    #[test]
    fn same_filesystem_sees_a_broken_symlink_as_local() {
        let tmp = tempfile::TempDir::new().unwrap();
        let link = tmp.path().join("broken.link");
        std::os::unix::fs::symlink("/nonexistent_target_12345", &link).unwrap();

        assert!(crate::gfile::same_filesystem(&link, tmp.path(), &crate::gfile::never()));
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
        assert_eq!(choose_move_mechanism(situation(ExistingDir::Merge)), MoveMechanism::Rename);
    }

    #[test]
    fn an_absent_destination_across_volumes_is_copied_and_deleted() {
        let situation = MoveSituation { same_filesystem: false, ..situation(ExistingDir::Merge) };
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::CopyThenDelete { merging: false }
        );
    }

    /// `rename` replaces a file atomically.
    #[test]
    fn a_file_over_a_file_on_one_volume_is_a_plain_rename() {
        let situation = MoveSituation { target_exists: true, ..situation(ExistingDir::Replace) };
        assert_eq!(choose_move_mechanism(situation), MoveMechanism::Rename);
    }

    #[test]
    fn a_file_over_a_file_across_volumes_is_copied() {
        let situation = MoveSituation {
            target_exists: true,
            same_filesystem: false,
            ..situation(ExistingDir::Replace)
        };
        assert_eq!(
            choose_move_mechanism(situation),
            MoveMechanism::CopyThenDelete { merging: false }
        );
    }

    #[test]
    fn replacing_a_folder_on_one_volume_is_a_rename() {
        assert_eq!(
            choose_move_mechanism(folder_over_folder(ExistingDir::Replace, true)),
            MoveMechanism::Rename
        );
    }

    /// `rename` can replace a folder but it cannot pour into one, so merging costs a copy
    /// and a delete even when both sides are on the same partition.
    #[test]
    fn merging_a_folder_on_one_volume_falls_back_to_copying() {
        assert_eq!(
            choose_move_mechanism(folder_over_folder(ExistingDir::Merge, true)),
            MoveMechanism::CopyThenDelete { merging: true }
        );
    }

    #[test]
    fn replacing_a_folder_across_volumes_merges_nothing() {
        assert_eq!(
            choose_move_mechanism(folder_over_folder(ExistingDir::Replace, false)),
            MoveMechanism::CopyThenDelete { merging: false }
        );
    }

    #[test]
    fn merging_a_folder_across_volumes_pours_into_it() {
        assert_eq!(
            choose_move_mechanism(folder_over_folder(ExistingDir::Merge, false)),
            MoveMechanism::CopyThenDelete { merging: true }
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

        let there = crate::gfile::query(&target, false, &crate::gfile::never()).unwrap();
        let situation = MoveSituation::look_at(
            &source,
            Some(&there),
            &target_dir,
            ExistingDir::Replace,
            &crate::gfile::never(),
        );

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
            None,
            &target_dir,
            ExistingDir::Replace,
            &crate::gfile::never(),
        );

        assert!(!situation.source_is_dir, "a link to a folder was taken for a folder");
        assert!(!situation.target_exists);
        assert_eq!(choose_move_mechanism(situation), MoveMechanism::Rename);
    }

    // === remove_moved_items ===

    /// Carries out the move of `sources` into `dest`, each planned as the questions plan an
    /// item whose place was free.
    fn move_into_free_places(sources: &[PathBuf], dest: &Path) -> MoveRun {
        let planned: Vec<Planned> =
            sources.iter().map(|source| planned(source, dest, None)).collect();
        move_planned(&planned)
    }

    fn planned(source: &Path, dest: &Path, standing: Option<Standing>) -> Planned {
        Planned {
            source: source.to_path_buf(),
            target: dest.join(source.file_name().unwrap()),
            arrival: Arrival::into(dest),
            standing,
            leaving: Vec::new(),
        }
    }

    fn move_planned(planned: &[Planned]) -> MoveRun {
        AppWindow::carry_out_moves(
            planned,
            MoveTally::default(),
            &crate::progress_dialog::MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &crate::merge::Answer::default(),
        )
    }

    /// What could not be read, and the user had the move go on without, stays in the source; an
    /// item that was all of it was not moved, nor did it fail.
    #[test]
    fn what_cannot_be_read_stays_in_the_source() {
        use crate::unreadable::{Answer, tests::answering};
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let from = tmp.path().join("from");
        let dest = tmp.path().join("to");
        // Poured into the folders there, which takes a copy within one disk too.
        for folder in ["tree/sub", "shut"] {
            std::fs::create_dir_all(from.join(folder)).unwrap();
            std::fs::create_dir_all(dest.join(folder)).unwrap();
        }
        for file in ["tree/a.txt", "tree/sub/closed.txt", "tree/z.txt", "shut/x.txt"] {
            std::fs::write(from.join(file), "data").unwrap();
        }
        let mode = |path: &str, mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(from.join(path), mode).unwrap();
        };
        mode("tree/sub/closed.txt", 0o000);
        mode("shut", 0o000);
        let pour = |name: &str| planned(&from.join(name), &dest, Some(Standing::Merge));
        let items = [pour("shut"), pour("tree")];
        let progress = crate::progress_dialog::MultiFileProgressReporter::new();

        let (asked, run) = answering(
            &progress,
            |_| Some(Answer::Skip),
            || {
                let run = AppWindow::carry_out_moves(
                    &items,
                    MoveTally::default(),
                    &progress,
                    WriteMode::Cached,
                    &crate::merge::Answer::default(),
                );
                (run.tally, run.left, run.unread, run.not_replaced, run.cancelled)
            },
        );
        mode("shut", 0o755);

        let (tally, left, unread, not_replaced, cancelled) = run;
        assert!(!cancelled && not_replaced.is_empty());
        assert_eq!((tally.moved, tally.failed, tally.skipped, tally.total()), (1, 0, 1, 2));
        assert!(tally.first_error.is_none() && tally.parts.is_empty());
        let names: Vec<&str> = unread.iter().map(|unread| unread.name.as_str()).collect();
        assert_eq!(names, ["shut", "tree/sub/closed.txt"]);
        assert_eq!(asked.len(), 2);
        assert_eq!(left, [(from.join("tree"), 1)]);
        assert!(from.join("shut/x.txt").exists() && from.join("tree/sub/closed.txt").exists());
        assert!(!from.join("tree/a.txt").exists() && !from.join("tree/z.txt").exists());
        assert!(dest.join("tree/a.txt").exists() && dest.join("tree/z.txt").exists());
        assert!(!dest.join("tree/sub/closed.txt").exists());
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
            [Mismatch { target: dest.join("a.jpg"), clash: Clash::OneName("a.jpg".into()) }]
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

    /// The answer "Replace" about what is in the place of `source` in `dest` now.
    fn replacing(source: &Path, dest: &Path) -> Planned {
        let there = crate::gfile::query(
            &dest.join(source.file_name().unwrap()),
            false,
            &crate::gfile::never(),
        );
        planned(source, dest, Some(Standing::Replace(there.unwrap())))
    }

    /// Two cards moved onto one disk, both answered "Replace" about the photo there: the second
    /// went over the first one's, which had already gone from its card. A file and a folder.
    #[test]
    fn a_move_answered_about_a_file_does_not_replace_another() {
        for folder in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let make = |at: &str, content: &str| {
                let path = tmp.path().join(at);
                let file = if folder { path.join("in.jpg") } else { path.clone() };
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, content).unwrap();
                file
            };
            let dest = tmp.path().join("disk");
            let there = make("disk/a", "old");
            set_date(&dest.join("a"), in_2020());
            let left = make("two/a", "card two");
            make("one/a", "card one");
            let [one, two] = ["one/a", "two/a"].map(|at| tmp.path().join(at));
            let moves = [replacing(&one, &dest), replacing(&two, &dest)];

            let first = move_planned(&moves[..1]);
            let second = move_planned(&moves[1..]);

            assert_eq!((first.tally.moved, first.tally.failed), (1, 0), "a folder: {folder}");
            assert_eq!((second.tally.moved, second.tally.failed), (0, 1), "a folder: {folder}");
            let clash = Clash::Changed;
            assert_eq!(second.mismatches, [Mismatch { target: dest.join("a"), clash }]);
            assert_eq!(std::fs::read_to_string(&there).unwrap(), "card one");
            assert_eq!(std::fs::read_to_string(&left).unwrap(), "card two");
        }
    }

    /// As it is on a server that does not say when a thing was made: two folders moved to the place
    /// of a third, each answered "Replace" about that one, and all three of one date, which a move
    /// keeps. The second took the first for the third, and its original was gone.
    #[test]
    fn a_folder_that_a_move_has_put_there_is_not_the_one_asked_about() {
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = |at: &str| {
            let path = tmp.path().join(at);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("a.txt"), at).unwrap();
            set_date(&path, in_2020());
            path
        };
        let there = folder("server/project");
        let sources = ["one/project", "two/project"].map(folder);
        let dest = there.parent().unwrap();
        let moves = sources.each_ref().map(|source| {
            let mut item = replacing(source, dest);
            let Some(Standing::Replace(seen)) = &mut item.standing else { unreachable!() };
            seen.created = None;
            item
        });

        let first = move_planned(&moves[..1]);
        let second = move_planned(&moves[1..]);

        assert_eq!((first.tally.moved, second.tally.moved), (1, 0));
        assert_eq!(second.mismatches, [Mismatch { target: there.clone(), clash: Clash::Changed }]);
        assert_eq!(std::fs::read_to_string(there.join("a.txt")).unwrap(), "one/project");
        assert!(sources[1].join("a.txt").exists());
    }

    /// The answer was about a file, and a folder is in its place: said as a change, with the
    /// rest of what was left out, and not as a file that met a folder.
    #[test]
    fn a_folder_in_the_place_of_the_file_asked_about_is_a_change() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = tmp.path().join("a");
        std::fs::write(&source, "moved").unwrap();
        let dest = tmp.path().join("dest");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("a"), "asked").unwrap();
        let item = replacing(&source, &dest);
        std::fs::remove_file(dest.join("a")).unwrap();
        std::fs::create_dir(dest.join("a")).unwrap();

        let run = move_planned(&[item]);

        let clash = Clash::Changed;
        assert_eq!(run.mismatches, [Mismatch { target: dest.join("a"), clash }]);
        assert!(dest.join("a").is_dir() && source.is_file());
    }

    /// The places of two items are one, as a disk that does not tell the case of letters has
    /// it — here the second is simply given the first's. The answer was about both, and what
    /// the first has put there looks the same as what was there; the second does not go over it.
    #[test]
    fn of_two_items_with_one_place_the_second_is_not_moved() {
        let tmp = tempfile::TempDir::new().unwrap();
        let from = tmp.path().join("from");
        let dest = tmp.path().join("dest");
        for dir in [&from, &dest] {
            std::fs::create_dir(dir).unwrap();
        }
        let [upper, lower] = ["A.jpg", "a.jpg"].map(|name| {
            let source = from.join(name);
            std::fs::write(&source, name).unwrap();
            set_date(&source, in_2020());
            source
        });
        std::fs::write(dest.join("A.jpg"), "old..").unwrap();
        set_date(&dest.join("A.jpg"), in_2020());
        let there =
            crate::gfile::query(&dest.join("A.jpg"), false, &crate::gfile::never()).unwrap();
        let mut moves = [&upper, &lower]
            .map(|source| planned(source, &dest, Some(Standing::Replace(there.clone()))));
        moves[1].target = dest.join("A.jpg");

        let run = move_planned(&moves);

        assert_eq!((run.tally.moved, run.tally.failed), (1, 1));
        let clash = Clash::OneName("A.jpg".into());
        assert_eq!(run.mismatches, [Mismatch { target: dest.join("A.jpg"), clash }]);
        assert_eq!(std::fs::read_to_string(dest.join("A.jpg")).unwrap(), "A.jpg");
        assert_eq!(std::fs::read_to_string(&lower).unwrap(), "a.jpg");
    }

    /// Merged into a folder with "Replace all", a move takes only what the question listed: a
    /// file that turned up there since stays, and so does the one that was to go over it.
    #[test]
    fn what_a_merge_leaves_out_stays_in_the_source() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = tmp.path().join("tree");
        let dest = tmp.path().join("dest");
        for dir in [&tree, &dest.join("tree")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for name in ["asked.txt", "arrived.txt", "new.txt"] {
            std::fs::write(tree.join(name), "moved").unwrap();
        }
        std::fs::write(dest.join("tree/asked.txt"), "old").unwrap();
        let asked =
            crate::gfile::query(&dest.join("tree/asked.txt"), false, &crate::gfile::never())
                .unwrap();
        let answer = crate::merge::Answer {
            policy: crate::merge::ExistingFiles::Replace,
            about: std::collections::HashMap::from([(dest.join("tree/asked.txt"), asked)]),
        };
        std::fs::write(dest.join("tree/arrived.txt"), "theirs").unwrap();

        let run = AppWindow::carry_out_moves(
            &[planned(&tree, &dest, Some(Standing::Merge))],
            MoveTally::default(),
            &crate::progress_dialog::MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &answer,
        );

        assert_eq!(run.left, [(tree.clone(), 1)]);
        assert_eq!(
            run.mismatches,
            [Mismatch { target: dest.join("tree/arrived.txt"), clash: Clash::Arrived }]
        );
        let there = |name: &str| std::fs::read_to_string(dest.join("tree").join(name)).unwrap();
        assert_eq!(
            ["asked.txt", "arrived.txt", "new.txt"].map(there),
            ["moved", "theirs", "moved"]
        );
        assert_eq!(std::fs::read_to_string(tree.join("arrived.txt")).unwrap(), "moved");
        assert!(!tree.join("asked.txt").exists());
    }

    /// Merged into a folder that has every file of it, each kept by the answer, nothing moved:
    /// the journal is given nothing, or Ctrl+Z would stop at it and come no further.
    #[test]
    fn a_merge_that_kept_every_file_leaves_nothing_to_journal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = tmp.path().join("tree");
        let dest = tmp.path().join("dest");
        for dir in [&tree, &dest.join("tree")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("a.txt"), "a").unwrap();
        }
        let item = planned(&tree, &dest, Some(Standing::Merge));

        let run = move_planned(std::slice::from_ref(&item));
        assert_eq!(run.left, [(tree.clone(), 1)]);
        assert!(run.tally.items.is_empty(), "{:?}", run.tally.items);
        // Nor is it a move, or an undone one: undoing it stays to be asked for again.
        assert_eq!((run.tally.moved, run.tally.skipped), (0, 1));
        assert_eq!(run.tally.undone(1), None);

        std::fs::write(tree.join("b.txt"), "b").unwrap();
        let run = move_planned(&[item]);
        assert_eq!(run.left, [(tree.clone(), 1)]);
        assert_eq!(run.tally.undone(1), Some(true), "something stayed");
        assert_eq!(run.tally.items, [(tree, dest.join("tree"), true)]);
    }

    /// What the copy itself leaves out stays in the source as well: a file whose place inside a
    /// folder merged into was free when the plan was made, and taken by the time it was
    /// copied — by the item moved just before it, here. Its original used to go.
    #[test]
    fn what_the_copy_leaves_out_inside_a_folder_stays_in_the_source() {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = tmp.path().join("tree");
        let there = tmp.path().join("dest/tree");
        for dir in [&tree, &there] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let first = tmp.path().join("a.jpg");
        std::fs::write(&first, "first").unwrap();
        std::fs::write(tree.join("a.jpg"), "second").unwrap();
        std::fs::write(tree.join("b.jpg"), "moved").unwrap();

        let run = move_planned(&[
            planned(&first, &there, None),
            planned(&tree, &tmp.path().join("dest"), Some(Standing::Merge)),
        ]);

        assert_eq!(run.left, [(tree.clone(), 1)]);
        assert_eq!(
            run.mismatches,
            [Mismatch { target: there.join("a.jpg"), clash: Clash::Arrived }]
        );
        assert_eq!(std::fs::read_to_string(there.join("a.jpg")).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(tree.join("a.jpg")).unwrap(), "second");
        assert!(there.join("b.jpg").exists() && !tree.join("b.jpg").exists());
    }

    /// Moves `item` by copying it, as onto another disk; `before` is called with the plan made.
    fn move_copying(
        item: &Planned,
        progress: &crate::progress_dialog::MultiFileProgressReporter,
        before: &dyn Fn(),
    ) -> (MoveOutcome, MoveRun) {
        let never = crate::gfile::never();
        let folder = item.arrival.folder.as_path();
        let sources = std::slice::from_ref(&item.source);
        let plan =
            crate::copy_plan::build_copy_plan(sources, folder, SymlinkMode::Preserve, &never);
        let answers = item.standing.iter().map(|seen| (item.source.clone(), seen.clone()));
        let (settled, places) =
            Places::settle(plan.unwrap(), folder, &answers.collect(), &Default::default(), &never)
                .unwrap();
        before();
        let mut run = MoveRun::stopped(MoveTally::default(), progress, false);
        let mode = WriteMode::Cached;
        let outcome = AppWindow::move_by_copying(item, settled, places, progress, mode, &mut run);
        (outcome, run)
    }

    /// A folder of three files and the folder it is to be moved into.
    fn three_to_move(tmp: &Path) -> (PathBuf, PathBuf) {
        let (tree, dest) = (tmp.join("tree"), tmp.join("dest"));
        for dir in [&tree, &dest] {
            std::fs::create_dir(dir).unwrap();
        }
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(tree.join(name), name).unwrap();
        }
        (tree, dest)
    }

    /// A move onto another disk stopped halfway used to leave what it had copied with nothing
    /// said of it, and nothing for Ctrl+Z, which went on to the operation before.
    #[test]
    fn what_a_move_stopped_halfway_has_copied_is_there_to_be_undone() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (tree, dest) = three_to_move(tmp.path());
        let item = planned(&tree, &dest, None);
        let progress = crate::progress_dialog::MultiFileProgressReporter::detached();
        let order = crate::copy_manager::tests::order_of(&tree, &dest);

        let (outcome, run) = crate::copy_manager::tests::stopped_at(
            &order[2],
            &progress,
            || {},
            || move_copying(&item, &progress, &|| {}),
        );

        assert!(matches!(outcome, MoveOutcome::Cancelled));
        assert_eq!(std::fs::read_dir(&tree).unwrap().count(), 3, "the source is whole");
        let there: Vec<_> = std::fs::read_dir(dest.join("tree")).unwrap().flatten().collect();
        assert_eq!(there.len(), 1);
        assert_eq!(there[0].file_name(), order[1].file_name().unwrap());
        let [part] = run.tally.parts.as_slice() else { panic!("{:?}", run.tally.parts) };
        assert_eq!((&part.from, &part.to), (&Some(tree), &Some(dest.join("tree"))));
        let print = crate::fingerprint::of(&dest.join("tree"), &crate::gfile::never()).unwrap();
        assert!(part.fresh);
        assert_eq!(part.made, Some(print.value));
        assert!(run.tally.items.is_empty(), "nothing was moved");
    }

    /// Broken off by an error, the same; and the items after it go on being moved.
    #[test]
    fn what_a_move_that_failed_halfway_has_copied_is_there_to_be_undone() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let (tree, dest) = three_to_move(tmp.path());
        // A file nobody may read. Root may.
        let closed = tree.join("b.txt");
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&closed).is_ok() {
            return;
        }
        let progress = crate::progress_dialog::MultiFileProgressReporter::detached();

        let (outcome, run) = move_copying(&planned(&tree, &dest, None), &progress, &|| {});

        assert!(matches!(outcome, MoveOutcome::Failed(_)));
        assert_eq!(std::fs::read_dir(&tree).unwrap().count(), 3);
        assert_eq!(run.tally.parts.len(), 1);
        assert!(run.tally.parts[0].fresh);
    }

    /// Replacing a folder, one that stopped puts the old folder back and takes its own away:
    /// there is no part of it left to speak of.
    #[test]
    fn a_folder_put_back_by_a_move_that_stopped_leaves_no_part_of_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (tree, dest) = three_to_move(tmp.path());
        std::fs::create_dir(dest.join("tree")).unwrap();
        std::fs::write(dest.join("tree/old.txt"), "old").unwrap();
        let progress = crate::progress_dialog::MultiFileProgressReporter::detached();

        let (outcome, run) = crate::copy_manager::tests::stopped_at(
            &tree.join("c.txt"),
            &progress,
            || {},
            || move_copying(&replacing(&tree, &dest), &progress, &|| {}),
        );

        assert!(matches!(outcome, MoveOutcome::Cancelled));
        assert_eq!(std::fs::read_to_string(dest.join("tree/old.txt")).unwrap(), "old");
        assert!(run.tally.parts.is_empty(), "{:?}", run.tally.parts);
    }

    /// Poured into a folder that was there, the part is not to be taken away with it: it is
    /// journalled, and an undo says why it cannot.
    #[test]
    fn a_part_merged_into_a_folder_is_not_offered_to_be_undone() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (tree, dest) = three_to_move(tmp.path());
        std::fs::create_dir(dest.join("tree")).unwrap();
        let item = planned(&tree, &dest, Some(Standing::Merge));
        let progress = crate::progress_dialog::MultiFileProgressReporter::detached();

        let (_, run) = crate::copy_manager::tests::stopped_at(
            &crate::copy_manager::tests::order_of(&tree, &dest)[2],
            &progress,
            || {},
            || move_copying(&item, &progress, &|| {}),
        );

        assert_eq!(run.tally.parts.len(), 1);
        assert!(!run.tally.parts[0].fresh);
    }

    /// Moves onto a real disk that does not tell the case of letters, within it and from
    /// another: see `casefold_probe` in [`crate::copy_manager`], which this is run with.
    #[test]
    #[ignore]
    fn casefold_probe_of_moves() {
        let Ok(base) = std::env::var("GRUSTYFM_CASEFOLD_DIR") else {
            panic!("set GRUSTYFM_CASEFOLD_DIR to a folder that does not tell the case of letters");
        };
        let elsewhere = tempfile::TempDir::new().unwrap();
        let beside = Path::new(&base).parent().unwrap().join("beside");
        std::fs::create_dir(&beside).unwrap();
        for (from, native) in [(beside.as_path(), true), (elsewhere.path(), false)] {
            let dest = Path::new(&base).join(if native { "native" } else { "copied" });
            std::fs::create_dir(&dest).unwrap();
            std::fs::create_dir(from.join("Net")).unwrap();
            std::fs::create_dir(from.join("net")).unwrap();
            for name in ["IMG_1.jpg", "img_1.JPG", "Net/one.txt", "net/two.txt"] {
                std::fs::write(from.join(name), name).unwrap();
            }
            let sources = ["IMG_1.jpg", "img_1.JPG", "Net", "net"].map(|name| from.join(name));
            assert_eq!(
                crate::gfile::same_filesystem(&sources[0], &dest, &crate::gfile::never()),
                native
            );

            let run = move_into_free_places(&sources, &dest);

            assert_eq!((run.tally.moved, run.tally.failed), (2, 2), "native: {native}");
            let clashes: Vec<_> = run.mismatches.into_iter().map(|left| left.clash).collect();
            assert_eq!(clashes, ["IMG_1.jpg", "Net"].map(|name| Clash::OneName(name.into())));
            let read = |path: PathBuf| std::fs::read_to_string(path).unwrap();
            assert_eq!(read(dest.join("IMG_1.jpg")), "IMG_1.jpg");
            assert_eq!(read(dest.join("Net/one.txt")), "Net/one.txt");
            assert!(!dest.join("Net/two.txt").exists());
            assert_eq!(read(from.join("img_1.JPG")), "img_1.JPG");
            assert_eq!(read(from.join("net/two.txt")), "net/two.txt");
            assert!(!from.join("IMG_1.jpg").exists() && !from.join("Net").exists());
        }
    }

    /// [`remove_moved_items`], for what became of the source by it.
    fn removed((plan, places): &(CopyPlan, Places), source: &Path) -> SourceLeft {
        remove_moved_items(plan, source, places, &[], &Cleanup::default()).left
    }

    /// `source` copied into the folder `dest` beside it, over what is there, as a move copies it.
    fn copied(source: &Path) -> (CopyPlan, Places) {
        let dest = source.parent().unwrap().join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let sources = [source.to_path_buf()];
        let never = crate::gfile::never();
        let plan =
            crate::copy_plan::build_copy_plan(&sources, &dest, SymlinkMode::Preserve, &never)
                .unwrap();
        let mut places = Places::over_everything(&plan, &dest);
        crate::copy_manager::execute_copy_part(
            &plan,
            &crate::progress_dialog::MultiFileProgressReporter::detached(),
            WriteMode::Cached,
            &mut places,
            &Cleanup::default(),
        )
        .unwrap();
        (plan, places)
    }

    #[test]
    fn what_was_copied_of_a_file_is_removed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"data").unwrap();

        assert!(matches!(removed(&copied(&file), &file), SourceLeft::Nothing));
        assert!(!file.exists());
    }

    /// A source that could not be asked about is not one that is gone: with its server silent the
    /// move used to count as done. Nothing more is deleted there either.
    #[test]
    fn a_source_that_does_not_answer_is_not_taken_for_removed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = tmp.path().join("tree");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("a.txt"), "a").unwrap();
        let copy = copied(&source);

        let _far = crate::mounts::pretended::mounted_at(tmp.path());
        let reporter = crate::progress_dialog::MultiFileProgressReporter {
            patience: crate::aside::Patience::lost(),
            ..crate::progress_dialog::MultiFileProgressReporter::detached()
        };
        let removal =
            remove_moved_items(&copy.0, &source, &copy.1, &[], &Cleanup::of(&reporter)).left;
        assert!(
            matches!(&removal, SourceLeft::Refused { error, files_left: true }
                if crate::gfile::is_cancelled(error)),
            "{removal:?}"
        );
        assert_eq!(std::fs::read_to_string(source.join("a.txt")).unwrap(), "a");

        let removal = removed(&copy, &source);
        assert!(matches!(removal, SourceLeft::Nothing), "{removal:?}");
        assert!(!source.exists());
    }

    #[test]
    fn what_was_copied_of_a_directory_tree_is_removed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        std::fs::write(dir.join("a.txt"), b"data").unwrap();

        assert!(matches!(removed(&copied(&dir), &dir), SourceLeft::Nothing));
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

        assert!(matches!(removed(&copied(&link), &link), SourceLeft::Nothing));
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
        let copy = copied(&dir);
        std::fs::write(dir.join("sub/new.txt"), b"arrived meanwhile").unwrap();

        assert!(matches!(removed(&copy, &dir), SourceLeft::Files(1)));
        assert!(!dir.join("a.txt").exists(), "what was copied stayed");
        assert_eq!(std::fs::read(dir.join("sub/new.txt")).unwrap(), b"arrived meanwhile");
    }

    #[test]
    fn a_file_changed_after_the_plan_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"data").unwrap();
        let copy = copied(&dir);
        std::fs::write(dir.join("a.txt"), b"written to meanwhile").unwrap();

        assert!(matches!(removed(&copy, &dir), SourceLeft::Files(1)));
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"written to meanwhile");
    }

    /// An empty folder of the source had been deleted while the copy ran, and a file written in its
    /// place: it went for the folder, and nobody had copied it. So did a link that leads elsewhere
    /// than the one that was copied.
    #[test]
    fn what_took_the_place_of_what_was_copied_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir_all(dir.join("tmp")).unwrap();
        std::fs::write(dir.join("a.txt"), b"data").unwrap();
        std::os::unix::fs::symlink("a.txt", dir.join("link")).unwrap();
        std::os::unix::fs::symlink("a.txt", dir.join("same link")).unwrap();
        let copy = copied(&dir);
        std::fs::remove_dir(dir.join("tmp")).unwrap();
        std::fs::write(dir.join("tmp"), b"written meanwhile").unwrap();
        std::fs::remove_file(dir.join("link")).unwrap();
        std::os::unix::fs::symlink("b.txt", dir.join("link")).unwrap();

        let removal = removed(&copy, &dir);

        assert!(matches!(removal, SourceLeft::Files(2)), "{removal:?}");
        assert_eq!(std::fs::read(dir.join("tmp")).unwrap(), b"written meanwhile");
        assert_eq!(std::fs::read_link(dir.join("link")).unwrap(), Path::new("b.txt"));
        assert!(!dir.join("a.txt").exists() && !dir.join("same link").is_symlink());
    }

    /// A file moved over another by copying it, as far as the copy goes: the plan, and what is
    /// left to be dated. The source is `dir/a.txt`, dated the start of 2020; the copy is at
    /// `dest/a.txt` and holds the same.
    fn copied_over(dir: &Path) -> (PathBuf, PathBuf, (CopyPlan, Places)) {
        let source = dir.join("a.txt");
        std::fs::write(&source, b"data").unwrap();
        set_date(&source, in_2020());
        let copy = dir.join("dest/a.txt");
        std::fs::create_dir(dir.join("dest")).unwrap();
        std::fs::write(&copy, b"what was there").unwrap();
        let copied = copied(&source);
        (source, copy, copied)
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
        let (source, copy, copied) = copied_over(tmp.path());

        let removal = removed(&copied, &source);

        assert!(matches!(removal, SourceLeft::Nothing));
        assert_eq!(copy.metadata().unwrap().modified().unwrap(), in_2020());
    }

    /// One file reached by two ways and moved onto itself: writing the copy changed the
    /// source's date, by as little as a part of a second. Nothing is deleted, and the date
    /// that tells it is left alone.
    #[test]
    fn a_source_dated_anew_by_its_own_copy_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, copy, copied) = copied_over(tmp.path());
        set_date(&source, in_2020() + std::time::Duration::from_nanos(1_000));
        let written = copy.metadata().unwrap().modified().unwrap();
        assert_ne!(written, in_2020());

        let removal = removed(&copied, &source);

        assert!(matches!(removal, SourceLeft::Files(1)));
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
        let mut copy = copied(&dir);
        copy.0.items.retain(|item| !item.target().ends_with("kept.txt"));

        assert!(matches!(removed(&copy, &dir), SourceLeft::Files(1)));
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
        let copy = copied(&source);

        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        let outcome = removed(&copy, &source);
        // Restore write access before the assertions, so a failure still leaves a
        // removable temporary directory behind.
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            matches!(outcome, SourceLeft::Refused { files_left: false, .. }),
            "emptying the directory is not removing it: {outcome:?}"
        );
    }

    /// What was copied goes from the source only while the copy is there, as it was left: one
    /// deleted at the destination since, written over, or gone with its folder, is nowhere but in
    /// the source. Every original used to go, whatever had become of its copy.
    #[test]
    fn an_original_whose_copy_is_gone_stays() {
        for far in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let (dir, dest) = (tmp.path().join("d"), tmp.path().join("dest"));
            for folder in [&dir.join("gone/deep"), &dir.join("kept"), &dest] {
                std::fs::create_dir_all(folder).unwrap();
            }
            let files = ["changed", "deleted", "gone/deep/b", "gone/a", "kept/a", "whole"];
            for file in files {
                std::fs::write(dir.join(file), b"data").unwrap();
            }
            let _far = far.then(|| crate::mounts::pretended::mounted_at(&dest));
            let (plan, places) = copied(&dir);
            let there = dest.join("d");
            std::fs::write(there.join("changed"), b"by somebody else").unwrap();
            std::fs::remove_file(there.join("deleted")).unwrap();
            std::fs::remove_dir_all(there.join("gone")).unwrap();

            let removal = remove_moved_items(&plan, &dir, &places, &[], &Cleanup::default());

            let mut gone: Vec<_> = removal.gone.iter().map(|gone| gone.target.clone()).collect();
            gone.sort();
            assert_eq!(gone, ["changed", "deleted", "gone"].map(|name| there.join(name)));
            assert!(removal.gone.iter().all(|gone| gone.clash == Clash::Gone));
            assert!(matches!(removal.left, SourceLeft::Files(4)), "far: {far}, {removal:?}");
            // `whole`, `kept/a` and `kept`.
            assert_eq!(removal.taken, 3);
            let left: Vec<_> = files.into_iter().filter(|file| dir.join(file).exists()).collect();
            assert_eq!(left, &files[..4]);
        }
    }

    /// The same where the whole folder copied into has gone.
    #[test]
    fn nothing_goes_from_the_source_once_the_folder_copied_into_is_gone() {
        for far in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let (file, dest) = (tmp.path().join("a.txt"), tmp.path().join("dest"));
            std::fs::write(&file, b"data").unwrap();
            std::fs::create_dir(&dest).unwrap();
            let _far = far.then(|| crate::mounts::pretended::mounted_at(&dest));
            let (plan, places) = copied(&file);
            std::fs::remove_dir_all(&dest).unwrap();

            let removal = remove_moved_items(&plan, &file, &places, &[], &Cleanup::default());

            assert_eq!((removal.taken, removal.gone.len()), (0, 1), "far: {far}");
            assert_eq!(std::fs::read(&file).unwrap(), b"data");
        }
    }

    /// A tree of `files` in a folder of its own, and a folder of its name to pour it into: what is
    /// moved by copying within one disk.
    fn to_merge(tmp: &Path, files: &[&str]) -> (PathBuf, PathBuf, Planned) {
        let (source, dest) = (tmp.join("from/tree"), tmp.join("to"));
        std::fs::create_dir_all(dest.join("tree")).unwrap();
        for file in files.iter().map(|file| source.join(file)) {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"data").unwrap();
        }
        let item = planned(&source, &dest, Some(Standing::Merge));
        (source, dest, item)
    }

    /// Of a source that could not be removed it is said what there is of it, and the journal has a
    /// move wherever something of it is gone: that is only in the copy, which Ctrl+Z would
    /// take away for the operation before.
    #[test]
    fn what_is_left_of_a_source_that_would_not_go_is_said_as_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let locked = |folder: &Path, mode| {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let moved = |files: &[&str], closed: &str| {
            let tmp = tempfile::TempDir::new().unwrap();
            let (_, dest, item) = to_merge(tmp.path(), files);
            let closed = tmp.path().join(closed);
            locked(&closed, 0o555);
            let run = move_planned(&[item]);
            locked(&closed, 0o755);
            assert!(files.iter().all(|file| dest.join("tree").join(file).exists()));
            let said = run.left_behind.iter().map(LeftBehind::message).collect::<Vec<_>>();
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(run.tally.first_error.is_some());
            let tally = run.tally;
            let journalled = (tally.items.len(), tally.copied.len());
            ((tally.moved, tally.in_part, tally.failed), journalled, said[0].clone())
        };

        // Emptied, and not removed itself.
        let (tally, journalled, said) = moved(&["a.txt"], "from");
        assert_eq!((tally, journalled), ((1, 1, 0), (1, 0)));
        assert!(said.contains("no files left"), "{said}");

        // Some of it gone.
        let (tally, journalled, said) = moved(&["a.txt", "closed/b.txt"], "from/tree/closed");
        assert_eq!((tally, journalled), ((1, 1, 0), (1, 0)));
        assert!(said.contains("only in part"), "{said}");

        // None of it: a copy beside its original.
        let (tally, journalled, said) = moved(&["a.txt"], "from/tree");
        assert_eq!((tally, journalled), ((0, 0, 1), (0, 1)));
        assert!(said.contains("Both copies"), "{said}");
    }

    /// An original written to while it was copied stays, and what there is at the destination is a
    /// copy: it was journalled as moved, and undoing that put the earlier contents over the later.
    #[test]
    fn a_file_written_to_while_it_was_moved_is_journalled_as_copied() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, dest, item) = to_merge(tmp.path(), &["a.txt"]);
        let (file, written) = (source.join("a.txt"), source.join("a.txt"));

        let run = crate::copy_manager::halfway::through(
            &file,
            move || std::fs::write(written, b"an hour of work").unwrap(),
            || move_planned(&[item]),
        );

        assert_eq!((run.tally.moved, run.tally.failed, run.tally.skipped), (0, 0, 1));
        assert!(run.tally.items.is_empty() && run.mismatches.is_empty());
        let [(copy, changed)] = run.tally.copied.as_slice() else { panic!() };
        assert_eq!((copy.to.as_deref(), changed), (Some(&*dest.join("tree")), &true));
        assert_eq!(std::fs::read(&file).unwrap(), b"an hour of work");
    }

    /// A file whose copy was renamed away while it was being written is not moved, and its original
    /// is the only one there is under its name.
    #[test]
    fn a_file_whose_copy_was_taken_away_meanwhile_is_not_moved() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, dest, item) = to_merge(tmp.path(), &["a.txt"]);
        let copy = dest.join("tree/a.txt");
        let theirs = copy.clone();

        let run = crate::copy_manager::halfway::through(
            &source.join("a.txt"),
            move || std::fs::remove_file(theirs).unwrap(),
            || move_planned(&[item]),
        );

        assert_eq!(run.mismatches, [Mismatch { target: copy, clash: Clash::Gone }]);
        assert_eq!(std::fs::read(source.join("a.txt")).unwrap(), b"data");
        assert!(run.tally.items.is_empty() && run.tally.copied.is_empty());
    }

    /// Moved by copying, everything but the disk mounted inside goes, and what is on the disk stays;
    /// of a disk nobody was asked about, nothing goes at all. It used to be copied with the rest,
    /// and deleted.
    #[test]
    fn a_move_by_copying_leaves_the_disk_inside_where_it_is() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, dest) = (tmp.path().join("from/tree"), tmp.path().join("to"));
        let server = source.join("way/server");
        for folder in [&server, &source.join("empty"), &dest.join("tree")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        for file in ["a.txt", "way/b.txt", "way/server/kept.txt"] {
            std::fs::write(source.join(file), "data").unwrap();
        }
        let _disk = crate::mounts::pretended::disks_at(&[&server]);
        // Poured into the folder there, which takes a copy within one disk too.
        let mut item = planned(&source, &dest, Some(Standing::Merge));

        let run = move_planned(std::slice::from_ref(&item));
        assert_eq!((run.tally.moved, run.tally.failed), (0, 1));
        assert!(run.tally.first_error.unwrap().contains("server"));
        assert!(source.join("a.txt").exists() && !dest.join("tree/a.txt").exists());

        item.leaving = vec![server.clone()];
        let run = move_planned(&[item]);
        assert_eq!((run.tally.moved, run.tally.in_part, run.tally.failed), (1, 1, 0));
        assert!(run.left.is_empty(), "the disk stays as the user was told: {:?}", run.left);
        assert_eq!(std::fs::read(server.join("kept.txt")).unwrap(), b"data");
        assert!(!source.join("a.txt").exists() && !source.join("way/b.txt").exists());
        assert!(!source.join("empty").exists());
        assert!(dest.join("tree/way/b.txt").exists() && dest.join("tree/empty").exists());
        assert!(!dest.join("tree/way/server").exists());
    }

    /// Only where it goes by copying: within its own disk a folder takes along what is mounted in
    /// it.
    #[test]
    fn a_disk_inside_is_asked_about_where_the_move_copies() {
        let disk = PathBuf::from("/from/tree/disk");
        let looked = |same_filesystem| Looked {
            source: "/from/tree".into(),
            arrival: Arrival::into(Path::new("/to")),
            source_info: None,
            target: Some("/to/tree".into()),
            there: None,
            same_filesystem,
            holds_a_source: false,
            mounted: vec![disk.clone()],
        };
        let mut decisions = Decisions::default();
        for same_filesystem in [true, false] {
            decisions.plan(&looked(same_filesystem), "/to/tree".into(), None);
        }
        let left: Vec<_> = decisions.planned.into_iter().map(|item| item.leaving).collect();
        assert_eq!(left, [vec![], vec![disk]]);
    }
}
