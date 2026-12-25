// SPDX-License-Identifier: GPL-3.0-or-later

use crate::copy_manager::{Answers, Standing, WriteMode};
use crate::copy_plan::SymlinkMode;
use crate::file_panel::FilePanel;
use crate::progress_dialog::OperationOutcome;
use gtk::ApplicationWindow;
use gtk::glib::subclass::prelude::*;
use gtk::prelude::*;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tr::tr;
use tracing::{debug, error, info, warn};

/// What the copy dialog asked for, carried through the conflict questions to the copy.
///
/// One value rather than a parameter each: the walk over conflicts passes these along
/// untouched through four functions, and every new option used to widen all four.
///
/// The default is what the dialog opens with — no MD5 pass, links copied as links, the
/// page cache used — and so what a copy that asks nothing takes: a drop, Shift+F5, or F5
/// itself with `copy-at-once`. All but `background`, which is a setting's
/// ([`AppWindow::transfer_options`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CopyOptions {
    pub verify_checksums: bool,
    pub symlink_mode: SymlinkMode,
    pub write_mode: WriteMode,
    /// No progress window: the operation is shown only by the header bar's button.
    pub background: bool,
}

use crate::destination::Arrival;
use crate::file_entry::{self, Named};
use crate::gfile::{Info, Kind};
use crate::merge::{Clash, Mismatch};
use crate::transfer_look::Looked;
use crate::unreadable::Unread;

use super::AppWindow;
use super::replace_dialog::{ConflictOperation, ReplaceDecision};
use super::transfer_dialog::Transfer;

/// Whether F5 copies at once, and Shift+F5 asks through the dialog — or the other way.
pub(crate) const COPY_AT_ONCE_KEY: &str = "copy-at-once";
/// Whether a copy runs with no progress window — what the dialog's switch starts from.
pub(crate) const COPY_IN_BACKGROUND_KEY: &str = "copy-in-background";

/// A folder and a file meeting under one name, which no answer of the conflict dialog is
/// about: "Replace" would take a whole folder away for one file — a copy did exactly that,
/// in a dialog that called the folder a file — and "Merge" has nothing to merge. Refused
/// before anything is asked, for a copy as for a move, with a sentence that names a way out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KindClash {
    /// A folder onto a file, or onto a link, which is never walked into.
    FolderOntoFile,
    /// A file, or a link, onto a folder.
    FileOntoFolder,
}

impl KindClash {
    /// Whether the two sides clash, each taken as it is: a link is not followed, so a link
    /// to a folder is no folder here.
    pub(crate) fn between(source_is_dir: bool, target_is_dir: bool) -> Option<Self> {
        match (source_is_dir, target_is_dir) {
            (true, false) => Some(Self::FolderOntoFile),
            (false, true) => Some(Self::FileOntoFolder),
            _ => None,
        }
    }

    /// Whole sentences, one per case, each naming a way out: a message assembled from a
    /// frame and a noun cannot be translated into a language that inflects. A link in the
    /// way is called one — called a file, it read wrong next to the folder's icon the panel
    /// shows it with.
    pub(crate) fn message(
        self,
        name: &str,
        target_is_link: bool,
        operation: ConflictOperation,
    ) -> String {
        match (self, target_is_link, operation) {
            (Self::FolderOntoFile, false, ConflictOperation::Copy) => tr!(
                "\"{}\" in the target folder is a file, and a folder cannot take its place. Remove the file first, or copy the folder under another name.",
                name
            ),
            (Self::FolderOntoFile, false, ConflictOperation::Move) => tr!(
                "\"{}\" in the target folder is a file, and a folder cannot take its place. Remove the file first, or move the folder under another name.",
                name
            ),
            (Self::FolderOntoFile, true, ConflictOperation::Copy) => tr!(
                "\"{}\" in the target folder is a link, and a folder cannot take its place. Remove the link first, or copy the folder under another name.",
                name
            ),
            (Self::FolderOntoFile, true, ConflictOperation::Move) => tr!(
                "\"{}\" in the target folder is a link, and a folder cannot take its place. Remove the link first, or move the folder under another name.",
                name
            ),
            (Self::FileOntoFolder, _, ConflictOperation::Copy) => tr!(
                "\"{}\" in the target folder is a folder, and a file cannot take its place. Remove the folder first, or copy the file under another name.",
                name
            ),
            (Self::FileOntoFolder, _, ConflictOperation::Move) => tr!(
                "\"{}\" in the target folder is a folder, and a file cannot take its place. Remove the folder first, or move the file under another name.",
                name
            ),
        }
    }

    /// The sentence for `self` at `target`, asking the disk whether what is in the way is a
    /// link. Blocking: for the operation's own thread.
    pub(crate) fn message_at(
        self,
        target: &Path,
        operation: ConflictOperation,
        cancellable: &gio::Cancellable,
    ) -> String {
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        let link = crate::gfile::query(target, false, cancellable)
            .is_ok_and(|info| info.kind == crate::gfile::Kind::Symlink);
        self.message(&name, link, operation)
    }

    /// The sentence for `self` at `item`'s target, by what was looked at there: whether
    /// what is in the way is a link. For the questions, on the main thread.
    pub(crate) fn message_for(self, item: &Looked, operation: ConflictOperation) -> String {
        let target = item.target.as_deref().unwrap_or(&item.source);
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        let link = item.there_kind() == Some(crate::gfile::Kind::Symlink);
        self.message(&name, link, operation)
    }
}

/// What the journal keeps of a copy: what it did at the top of `folder`, each item with
/// where it came from, and — made where nothing stood — what it was like then.
pub(super) fn journal_items(
    plan: &crate::copy_plan::CopyPlan,
    done: &[PathBuf],
    created: &[(PathBuf, Option<u64>)],
    folder: &Path,
) -> Vec<crate::journal::Item> {
    use std::collections::HashMap;
    let sources: HashMap<&Path, &Path> = plan
        .items
        .iter()
        .filter(|item| item.target().parent() == Some(folder))
        .map(|item| (item.target(), item.source()))
        .collect();
    let created: HashMap<&Path, Option<u64>> =
        created.iter().map(|(target, made)| (target.as_path(), *made)).collect();
    done.iter()
        .filter_map(|target| {
            let source = sources.get(target.as_path())?;
            let made = created.get(target.as_path());
            Some(crate::journal::Item {
                made: made.copied().flatten(),
                ..crate::journal::Item::new(Some(source), Some(target), made.is_some())
            })
        })
        .collect()
}

/// What a copy into `folder` that came to its end has dealt with: the items its plan took up,
/// but for those it left something of out, as the window about them says — `mismatches`, and what
/// was `unread`. Those stay marked, to be found again and seen to.
fn dealt_with(
    plan: &crate::copy_plan::CopyPlan,
    mismatches: &[Mismatch],
    unread: &[Unread],
    folder: &Path,
) -> Vec<PathBuf> {
    let left_out: std::collections::HashSet<&std::ffi::OsStr> = mismatches
        .iter()
        .filter_map(|mismatch| mismatch.target.strip_prefix(folder).ok()?.iter().next())
        .collect();
    plan.items
        .iter()
        .filter(|item| item.target().parent() == Some(folder))
        .filter(|item| !item.target().file_name().is_some_and(|name| left_out.contains(name)))
        .filter(|item| !unread.iter().any(|unread| unread.source.starts_with(item.source())))
        .map(|item| item.source().to_path_buf())
        .collect()
}

/// The sentence for several of the items a copy or a move takes arriving under one name,
/// `name`: only the first of them goes. Said with the other refusals once the questions are
/// over. Two files of one name out of a search's results, moved into one folder, used to go
/// one over the other, and the first was gone for good.
pub(crate) fn duplicate_message(name: &str, operation: ConflictOperation) -> String {
    match operation {
        ConflictOperation::Copy => tr!(
            "Several of the items are called \"{}\", and the target folder can hold only one of that name: the first of them is copied, the others are not. Rename them first, or copy them into another folder.",
            name
        ),
        ConflictOperation::Move => tr!(
            "Several of the items are called \"{}\", and the target folder can hold only one of that name: the first of them is moved, the others stay where they are. Rename them first, or move them into another folder.",
            name
        ),
    }
}

/// The sentence for what stayed out of its place at the destination, `name`, and why.
pub(crate) fn clash_message(clash: &Clash, name: &str, operation: ConflictOperation) -> String {
    match (clash, operation) {
        (Clash::FolderOntoFile, _) => KindClash::FolderOntoFile.message(name, false, operation),
        (Clash::FolderOntoLink, _) => KindClash::FolderOntoFile.message(name, true, operation),
        (Clash::FileOntoFolder, _) => KindClash::FileOntoFolder.message(name, false, operation),
        (Clash::Arrived, ConflictOperation::Copy) => tr!(
            "\"{}\" turned up in the target folder after the question about it, so it was left as it is and the copy was not made. Copy it again to say what to do with it.",
            name
        ),
        (Clash::Arrived, ConflictOperation::Move) => tr!(
            "\"{}\" turned up in the target folder after the question about it, so it was left as it is, and what was to be moved there stays where it was. Move it again to say what to do with it.",
            name
        ),
        (Clash::Changed, ConflictOperation::Copy) => tr!(
            "\"{}\" in the target folder changed after the question about it, so it was left as it is and the copy was not made. Copy it again to say what to do with it.",
            name
        ),
        (Clash::Changed, ConflictOperation::Move) => tr!(
            "\"{}\" in the target folder changed after the question about it, so it was left as it is, and what was to be moved there stays where it was. Move it again to say what to do with it.",
            name
        ),
        (Clash::Gone, ConflictOperation::Copy) => tr!(
            "\"{}\" was copied, but the copy is not in the target folder any more: it was renamed or deleted meanwhile, or something else has taken its place.",
            name
        ),
        (Clash::Gone, ConflictOperation::Move) => tr!(
            "\"{}\" was copied, but the copy in the target folder is not what it was any more: it was changed, renamed or deleted meanwhile, or something else has taken its place. So the original stays where it was.",
            name
        ),
        (Clash::OneName(other), _) if name.rsplit('/').next() == Some(other) => {
            duplicate_message(name, operation)
        }
        (Clash::OneName(other), ConflictOperation::Copy) => tr!(
            "\"{}\" was not copied. The disk it was to go to does not tell this name from \"{}\". Rename one of the two and copy it again.",
            name,
            other
        ),
        (Clash::OneName(other), ConflictOperation::Move) => tr!(
            "\"{}\" was not moved and stays where it was. The disk it was to go to does not tell this name from \"{}\". Rename one of the two and move it again.",
            name,
            other
        ),
    }
}

/// How many of the mismatches are named; the rest are counted.
const MISMATCHES_NAMED: usize = 10;

/// The sentences for what was not copied or moved, its place at the destination being taken,
/// named by their path below `folder` — the same for a folder meeting a file inside a merge as
/// at the top. `None`, where there is nothing to say.
pub(crate) fn mismatch_messages(
    mismatches: &[Mismatch],
    folder: &Path,
    operation: ConflictOperation,
) -> Option<String> {
    let mut lines: Vec<String> = mismatches
        .iter()
        .take(MISMATCHES_NAMED)
        .map(|mismatch| {
            let name =
                mismatch.target.strip_prefix(folder).unwrap_or(&mismatch.target).to_string_lossy();
            clash_message(&mismatch.clash, &name, operation)
        })
        .collect();
    let rest = mismatches.len().saturating_sub(MISMATCHES_NAMED);
    if rest > 0 {
        lines.push(tr!("…and {n} more" | "…and {n} more" % rest));
    }
    (!lines.is_empty()).then(|| lines.join("\n\n"))
}

/// Which kinds of conflict "Replace all" has been pressed for: those are replaced from then
/// on without asking. Each kind on its own — pressed on a file, it used to take whole
/// folders further down the list away as well, and no question about them was ever shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReplaceAll {
    files: bool,
    folders: bool,
}

impl ReplaceAll {
    /// Whether a conflict over a folder (`folder`) or over a file is answered already.
    pub(crate) fn covers(self, folder: bool) -> bool {
        if folder { self.folders } else { self.files }
    }

    /// "Replace all" pressed on a conflict over a folder (`folder`) or over a file.
    pub(crate) fn set(&mut self, folder: bool) {
        if folder {
            self.folders = true;
        } else {
            self.files = true;
        }
    }
}

/// One source the user has agreed to copy, and what it may do to what stands in its place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovedSource {
    pub(crate) path: PathBuf,
    /// What was answered about what stood in its place. `None`: nothing did, so nobody
    /// answered about anything there, and it goes only where nothing is still
    /// ([`crate::copy_manager::Places`]).
    pub(crate) standing: Option<Standing>,
}

/// The set of files approved for copying, plus the conflict-resolution mode.
///
/// Pulled out of the UI so the selection rules can be tested without GTK: the dialogs
/// are asynchronous, and the logic drifts away from the user's intent all too easily.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ConflictResolution {
    approved: Vec<ApprovedSource>,
    replace_all: ReplaceAll,
    cancelled: bool,
    /// What was left out without a question — a folder meeting a file, a source gone — to
    /// be said once, together, when the walk is over.
    messages: Vec<String>,
    /// The sources answered "Merge", each with the folder it pours into: what is in those
    /// already is asked about next.
    merges: Vec<super::merge_question::Pour>,
    /// The places at the destination the items taken so far go to: a later item of the
    /// same name is left out ([`Self::taken`]).
    claimed: std::collections::HashSet<PathBuf>,
    /// The places whose items of one name have been said to be left out: once a name.
    said: std::collections::HashSet<PathBuf>,
}

impl ConflictResolution {
    /// Takes a file into the set, going to `target`: there was no conflict, so there is
    /// nothing at the destination to replace — and nothing may be replaced there later.
    pub(crate) fn accept(&mut self, path: PathBuf, target: PathBuf) {
        self.take(path, target, None);
    }

    /// Takes a file into the set without asking, a conflict of a kind "Replace all" was
    /// pressed for, over what is `there`: it carries the replacing answer with it.
    pub(crate) fn accept_replacing(&mut self, path: PathBuf, target: PathBuf, there: &Info) {
        self.take(path, target, Some(Standing::Replace(there.clone())));
    }

    fn take(&mut self, path: PathBuf, target: PathBuf, standing: Option<Standing>) {
        self.claimed.insert(target);
        self.approved.push(ApprovedSource { path, standing });
    }

    /// Whether an item taken already goes to `target`. A second item of that name would
    /// go over it: two files of one name from a search's results, copied into one folder,
    /// left the last of them alone there. It is left out instead ([`Self::refuse_duplicate`]).
    pub(crate) fn taken(&self, target: &Path) -> bool {
        self.claimed.contains(target)
    }

    /// Leaves out an item whose place in the target folder an earlier one has taken, saying
    /// so once for each name.
    pub(crate) fn refuse_duplicate(&mut self, target: &Path) {
        if self.said.insert(target.to_path_buf()) {
            let name = target.file_name().unwrap_or_default().to_string_lossy();
            self.messages.push(duplicate_message(&name, ConflictOperation::Copy));
        }
    }

    /// Applies the user's answer to the conflict over `path`, which goes to `target`, where
    /// `there` stood when it was asked about.
    pub(crate) fn apply(
        &mut self,
        path: PathBuf,
        target: PathBuf,
        decision: ReplaceDecision,
        there: &Info,
    ) {
        match decision {
            ReplaceDecision::Merge => {
                self.merges.push(super::merge_question::Pour {
                    source: path.clone(),
                    target: target.clone(),
                    leaving: Vec::new(),
                });
                self.take(path, target, Some(Standing::Merge));
            }
            ReplaceDecision::Replace => self.accept_replacing(path, target, there),
            ReplaceDecision::ReplaceAll => {
                self.replace_all.set(there.kind == Kind::Dir);
                self.accept_replacing(path, target, there);
            }
            ReplaceDecision::Skip => {}
            ReplaceDecision::Cancel => {
                self.cancelled = true;
                self.approved.clear();
                self.merges.clear();
            }
        }
    }

    /// The folders the copy pours into, for the question about what is in them already.
    pub(crate) fn pours(&self) -> Vec<super::merge_question::Pour> {
        self.merges.clone()
    }

    /// Leaves an item out, saying why once the walk is over.
    pub(crate) fn refuse(&mut self, message: String) {
        self.messages.push(message);
    }

    /// Why items were left out without a question.
    pub(crate) fn messages(&self) -> &[String] {
        &self.messages
    }

    /// Whether the user still has to be asked about the next conflict, over a folder
    /// (`folder`) or over a file.
    pub(crate) fn needs_prompt(&self, folder: bool) -> bool {
        !self.replace_all.covers(folder)
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.approved.is_empty()
    }

    pub(crate) fn source_paths(&self) -> Vec<PathBuf> {
        self.approved.iter().map(|a| a.path.clone()).collect()
    }

    /// All that the copy may write over: what was answered about the places of its items, and
    /// `files`, about the files in the folders it pours into.
    pub(crate) fn answers(&self, files: crate::merge::Answer) -> Answers {
        let places = self
            .approved
            .iter()
            .filter_map(|a| a.standing.clone().map(|standing| (a.path.clone(), standing)))
            .collect();
        Answers { places, files }
    }

    #[cfg(test)]
    pub(crate) fn into_approved(self) -> Vec<ApprovedSource> {
        self.approved
    }
}

impl AppWindow {
    /// What a copy or a move that asks nothing takes: the dialog's defaults, and the
    /// setting's choice of the background — what the dialog's switch starts from too.
    pub(crate) fn transfer_options(&self, transfer: Transfer) -> CopyOptions {
        let key = match transfer {
            Transfer::Copy => COPY_IN_BACKGROUND_KEY,
            Transfer::Move => super::move_ops::MOVE_IN_BACKGROUND_KEY,
        };
        let background = self.imp().settings.get().is_some_and(|settings| settings.boolean(key));
        CopyOptions { background, ..CopyOptions::default() }
    }

    /// Whether F5 copies at once, without the dialog (`copy-at-once`).
    pub(super) fn copies_at_once(&self) -> bool {
        self.imp().settings.get().is_some_and(|settings| settings.boolean(COPY_AT_ONCE_KEY))
    }

    /// The F5 button's tooltip, which says what a click does: Shift turns the setting's way
    /// round. A Ctrl+click does as a Shift+click, but only Shift is followed here — the
    /// tooltip names the key, and the key is Shift+F5.
    pub(super) fn sync_copy_tooltip(&self) {
        let shifted = self.imp().shift_held.get();
        let tooltip = match (self.copies_at_once(), shifted) {
            (false, false) => tr!("Copy the file (F5)"),
            (false, true) => tr!("Copy at once, without the dialog (Shift+F5)"),
            (true, false) => tr!("Copy at once, without the dialog (F5)"),
            (true, true) => tr!("Open the copy dialog (Shift+F5)"),
        };
        let button = &self.imp().copy_button;
        if button.tooltip_text().as_deref() != Some(tooltip.as_str()) {
            button.set_tooltip_text(Some(&tooltip));
        }
    }

    /// F5's dialog, and the copy it starts: into `target_dir` in `target_panel` unless the
    /// path is edited. The panel read again afterwards is the one showing where it went.
    pub(crate) fn show_copy_dialog_multiple(
        parent_window: &ApplicationWindow,
        sources: &[Named],
        target_dir: &Path,
        target_panel: &FilePanel,
    ) {
        let paths = file_entry::paths_of(sources);
        let fallback = target_panel.clone();
        let window = parent_window.clone();
        Self::show_transfer_dialog(
            parent_window,
            Transfer::Copy,
            sources,
            target_dir,
            target_panel,
            move |options, arrival| {
                let panel = Self::panel_at(&window, &arrival.folder).unwrap_or(fallback);
                // The dialog has judged where the files go: no second look at that.
                Self::check_file_conflicts_and_copy(
                    &paths, &arrival, &panel, options, &window, false,
                )
            },
        );
    }

    /// The panel of `window` standing in `folder`, if one is.
    pub(super) fn panel_at(window: &ApplicationWindow, folder: &Path) -> Option<FilePanel> {
        let window = window.downcast_ref::<AppWindow>()?;
        let (active, other) = window.panels();
        [active, other].into_iter().find(|panel| panel.current_path() == folder)
    }

    // Resolving name conflicts before the copy.
    //
    // Copying happens in one batch: a single progress dialog covers the whole set. So
    // the user is asked about every conflict first, one after another, and only then is
    // the copy launched — once, over the approved set. What the questions go by is looked
    // at first, off the main thread ([`crate::transfer_look`]); with `check_blocks` — a
    // copy with no dialog to have judged where it goes — that includes whether it goes
    // where the files are already, or into one of them.
    pub(super) fn check_file_conflicts_and_copy(
        source_paths: &[PathBuf],
        arrival: &Arrival,
        target_panel: &FilePanel,
        options: CopyOptions,
        parent_window: &ApplicationWindow,
        check_blocks: bool,
    ) {
        let items = source_paths.iter().map(|source| (source.clone(), arrival.clone())).collect();
        let (arrival, target_panel, window) =
            (arrival.clone(), target_panel.clone(), parent_window.clone());
        Self::look_before_asking(parent_window, items, false, check_blocks, move |looked| {
            let Some(looked) = looked else { return };
            Self::resolve_copy_conflicts(
                looked.into(),
                arrival,
                target_panel,
                options,
                window,
                0,
                ConflictResolution::default(),
            );
        });
    }

    // Walks the selection from `index`, settling every conflict on the way, by what was
    // looked at before: nothing here asks the disk.
    //
    // The loop runs as far as it can and only gives up the thread when it has to ask
    // the user something; the answer's callback calls back in with the next index. It
    // used to recurse for *every* file, conflict or not, and each frame held a fresh
    // clone of the whole selection — so the live memory grew with the square of the
    // number of files and the stack with their number. Selecting a large directory and
    // pressing F5 exhausted both before a single byte was copied.
    fn resolve_copy_conflicts(
        looked: Rc<[Looked]>,
        arrival: Arrival,
        target_panel: FilePanel,
        options: CopyOptions,
        parent_window: ApplicationWindow,
        start_index: usize,
        resolution: ConflictResolution,
    ) {
        let mut resolution = resolution;

        for index in start_index..looked.len() {
            let item = &looked[index];
            let source_path = item.source.clone();

            if item.source_info.is_none() {
                resolution.refuse(tr!(
                    "The file or directory does not exist:\n{}",
                    crate::utils::format_path_for_display(&source_path)
                ));
                continue;
            }

            // No name only for the root and for paths ending in ".."; there is nowhere to
            // copy those, so they are skipped. The name is the one the plan will give the
            // copy, or the conflict would be looked for under another.
            let Some(target_path) = item.target.clone() else {
                warn!(path = %source_path.display(), "Skipping: could not work out the file name");
                continue;
            };

            // An item before it goes there already, one of the same name — out of a search's
            // results, say. Left out, and said: the two went one over the other.
            if resolution.taken(&target_path) {
                resolution.refuse_duplicate(&target_path);
                continue;
            }

            // No conflict: nothing is in the way.
            let Some(there) = item.there.clone() else {
                resolution.accept(source_path, target_path);
                continue;
            };
            let folder = item.target_is_dir();

            // The kinds are checked before anything is asked, as a move does: no answer
            // on offer describes what could happen when a folder meets a file.
            if let Some(clash) = KindClash::between(item.source_is_dir(), folder) {
                resolution.refuse(clash.message_for(item, ConflictOperation::Copy));
                continue;
            }

            // "Replace all" pressed for this kind of conflict: taken without asking.
            if !resolution.needs_prompt(folder) && !item.holds_a_source {
                resolution.accept_replacing(source_path, target_path, &there);
                continue;
            }

            // The one case that cannot be settled here and now. The rest of the walk
            // resumes from the dialog's callback.
            let has_more_files = index + 1 < looked.len();

            let looked_for_dialog = looked.clone();
            let arrival_for_dialog = arrival.clone();
            let target_panel_for_dialog = target_panel.clone();
            let parent_window_for_dialog = parent_window.clone();
            let source_path_for_dialog = source_path.clone();
            let target_path_for_dialog = target_path.clone();

            Self::show_replace_dialog(
                &parent_window,
                item,
                &target_path,
                ConflictOperation::Copy,
                has_more_files,
                move |decision| {
                    // An Fn callback, so the state is cloned on every call
                    let mut resolution = resolution.clone();
                    resolution.apply(
                        source_path_for_dialog.clone(),
                        target_path_for_dialog.clone(),
                        decision,
                        &there,
                    );

                    if resolution.is_cancelled() {
                        debug!("Copy cancelled by the user");
                        return;
                    }

                    Self::resolve_copy_conflicts(
                        looked_for_dialog.clone(),
                        arrival_for_dialog.clone(),
                        target_panel_for_dialog.clone(),
                        options,
                        parent_window_for_dialog.clone(),
                        index + 1,
                        resolution,
                    );
                },
            );
            return;
        }

        // The whole list is settled. What was left out without a question is said once,
        // together — then the approved set is copied.
        if !resolution.messages().is_empty() {
            Self::show_error_dialog(
                &parent_window,
                &tr!("Copy error"),
                &resolution.messages().join("\n\n"),
            );
        }
        if resolution.is_empty() {
            debug!("Copy abandoned: no files left");
            return;
        }

        // Then what the folders merged into hold already, asked about once — or nothing,
        // where they hold none of these files.
        let pours = resolution.pours();
        let window = parent_window.clone();
        Self::ask_about_existing_files(
            &parent_window,
            pours,
            options.symlink_mode,
            move |answer| {
                let Some(files) = answer else {
                    debug!("Copy called off at the question about the files already there");
                    return;
                };
                Self::start_actual_copy_operation(
                    &resolution,
                    files,
                    &arrival,
                    &target_panel,
                    options,
                    &window,
                );
            },
        );
    }

    /// Notes the copy in the journal — cancelled or failed too, since what it made by then
    /// is still there to be taken away.
    fn journal_copy(
        outcome: &crate::copy_manager::CopyOutcome,
        target_dir: &Path,
        asked: usize,
        began: i64,
    ) {
        use crate::journal::{Kind, Operation, Outcome};
        let items = journal_items(&outcome.plan, &outcome.done, &outcome.created, target_dir);
        let result = match &outcome.result {
            Ok(()) => Outcome::Completed,
            Err(error) if error.is_cancelled() => Outcome::Cancelled,
            Err(error) => Outcome::Failed(error.to_string()),
        };
        crate::journal::record(Operation::new(Kind::Copy, began, items, asked, result));
    }

    // Starts the copy proper, once the conflicts are settled.
    //
    // Nothing here walks the source tree: that happens on a worker thread inside
    // copy_async, and the dialog is told what it is showing when the plan comes back.
    // Building the list here used to freeze the window for as long as the walk took.
    fn start_actual_copy_operation(
        resolution: &ConflictResolution,
        files: crate::merge::Answer,
        arrival: &Arrival,
        _target_panel: &FilePanel,
        options: CopyOptions,
        parent_window: &ApplicationWindow,
    ) {
        let sources = resolution.source_paths();
        let answers = resolution.answers(files);
        let footprint = crate::operations::Footprint::Copy {
            sources: sources.clone(),
            destination: arrival.folder.clone(),
        };
        let title = Self::copy_title(&sources);
        let arrival = arrival.clone();
        let parent = parent_window.clone();
        let parent_window = parent_window.clone();

        // Queued, and started on its turn: copies onto a disk that is busy wait for it.
        let operation = crate::operations::begin(
            crate::operations::Kind::Copy,
            title,
            footprint,
            move |id, progress| {
                // Only the main thread may touch it, which is where the completion callback
                // runs. The reporter needs none of that — it is plain `Arc`s.
                let window_guard = crate::thread_pool::Carried::new(parent_window);
                let journal_target = arrival.folder.clone();
                let asked = sources.len();
                let began = crate::utils::now();

                crate::copy_manager::copy_async(
                    sources,
                    arrival.folder.clone(),
                    arrival.rename.clone(),
                    options.symlink_mode,
                    answers,
                    options.write_mode,
                    progress.clone(),
                    move |outcome| {
                        let parent_window = window_guard.into_inner();
                        let reporting = AppWindow::reporting_window(&parent_window);
                        let window = reporting.as_ref();

                        // Whatever the outcome: after a cancellation or an error some of the
                        // files may already be on disk.
                        if let Some(window) = window {
                            window.refresh_showing(&journal_target);
                        }

                        Self::journal_copy(&outcome, &journal_target, asked, began);

                        // Said whatever the outcome: a copy that failed later on had still left
                        // these out, and what reports the failure does not list them.
                        if outcome.plan.leaves_out() {
                            info!(
                                skipped = ?outcome.plan.skipped,
                                misnamed = ?outcome.plan.misnamed,
                                "Left out of the copy"
                            );
                        }
                        if let Some(window) = window {
                            for message in outcome.plan.left_out_messages() {
                                window.show_toast(&message);
                            }
                        }
                        // What a merge left as it was, by the answer given, and what was not copied,
                        // its place being taken.
                        if let Some(window) = window {
                            if !outcome.kept.is_empty() {
                                window.show_toast(&tr!(
                                "{n} file was not replaced: it was in the target folder already"
                                    | "{n} files were not replaced: they were in the target folder already"
                                    % outcome.kept.len()
                            ));
                            }
                            let copying = ConflictOperation::Copy;
                            window.say_what_was_left_out(
                                copying,
                                mismatch_messages(&outcome.mismatches, &journal_target, copying),
                                &outcome.not_replaced,
                                &outcome.unread,
                            );
                        }

                        match outcome.result {
                            Ok(()) => {
                                info!(
                                    items = outcome.plan.items.len(),
                                    "All files copied successfully"
                                );
                                if let Some(window) = window {
                                    // What is copied comes off the marks, as in Total
                                    // Commander; what is not stays on.
                                    window.unmark(&dealt_with(
                                        &outcome.plan,
                                        &outcome.mismatches,
                                        &outcome.unread,
                                        &journal_target,
                                    ));
                                    // The old folder a replacement could not delete, beside the new.
                                    for message in &outcome.left_aside {
                                        window.show_toast(message);
                                    }
                                }
                                if options.verify_checksums {
                                    Self::verify_copied_files(
                                        &outcome.plan,
                                        progress,
                                        &parent_window,
                                        id,
                                    );
                                } else {
                                    crate::operations::end(id, OperationOutcome::Completed);
                                }
                            }
                            Err(ref error)
                                if error.is_cancelled() && outcome.left_aside.is_empty() =>
                            {
                                debug!("Copy cancelled by user");
                                crate::operations::end(id, OperationOutcome::Cancelled);
                            }
                            // A folder left beside its place makes a stopped copy a failure, with
                            // where the folder is for its reason: the list keeps it, and "Stop
                            // and Close" stays to show it rather than closing over it.
                            Err(ref error) if error.is_cancelled() => {
                                warn!(left = ?outcome.left_aside, "A cancelled copy left a folder aside");
                                let reason = outcome.left_aside.join("\n\n");
                                crate::operations::end(
                                    id,
                                    OperationOutcome::Failed(reason.clone()),
                                );
                                if let Some(window) = window {
                                    window.report_failed_operation(&reason);
                                }
                            }
                            Err(error) => {
                                // Said, and kept in the list: the copy used to just stop,
                                // leaving a half-filled target directory and no explanation.
                                error!(error = %error, "File copy failed");
                                let reason = std::iter::once(error.to_string())
                                    .chain(outcome.left_aside.iter().cloned())
                                    .collect::<Vec<_>>()
                                    .join("\n\n");
                                crate::operations::end(
                                    id,
                                    OperationOutcome::Failed(reason.clone()),
                                );
                                if let Some(window) = window {
                                    window.report_failed_operation(&tr!(
                                        "Copying failed: {}",
                                        reason
                                    ));
                                }
                            }
                        }
                    },
                );
            },
        );
        if !options.background {
            crate::progress_dialog::present_in_front(&parent, &operation);
        }
    }

    /// What the operations' list calls a copy: by its name, for one item.
    fn copy_title(sources: &[PathBuf]) -> String {
        match sources {
            [one] => tr!(
                "Copying \"{}\"",
                one.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()
            ),
            many => tr!("Copying {n} item" | "Copying {n} items" % many.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> PathBuf {
        PathBuf::from(name)
    }

    /// Where the source `name` arrives: under its own name, in one target folder.
    fn dest(name: &str) -> PathBuf {
        Path::new("/dest").join(Path::new(name).file_name().unwrap())
    }

    /// A file, or a folder, in the place of an item, as it was looked at.
    fn there(kind: Kind) -> Info {
        Info {
            kind,
            size: 1,
            symlink_target: None,
            mode: None,
            owner: None,
            fs_id: None,
            file_id: None,
            modified: None,
            created: None,
            names: None,
            placed: None,
        }
    }

    fn a_file() -> Info {
        there(Kind::File)
    }

    fn a_folder() -> Info {
        there(Kind::Dir)
    }

    /// Just the paths, for the cases that do not care what stood in their places.
    fn paths_of(resolution: ConflictResolution) -> Vec<PathBuf> {
        resolution.into_approved().into_iter().map(|a| a.path).collect()
    }

    #[test]
    fn resolution_starts_empty() {
        let resolution = ConflictResolution::default();
        assert!(resolution.needs_prompt(false) && resolution.needs_prompt(true));
        assert!(!resolution.is_cancelled());
        assert!(resolution.is_empty());
    }

    #[test]
    fn accept_adds_file() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"), dest("a.txt"));
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    /// Nothing was in the way, so nobody answered about anything there: accepting must never
    /// let the copy replace something.
    #[test]
    fn accept_without_a_conflict_lets_nothing_be_replaced() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"), dest("a.txt"));
        assert_eq!(resolution.into_approved()[0].standing, None);
    }

    #[test]
    fn replace_adds_only_current_file() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::Replace, &a_file());
        // The next conflict still has to be asked about — this was the bug:
        // agreeing to replace one file overwrote every other one
        assert!(resolution.needs_prompt(false));
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    #[test]
    fn replace_all_stops_further_prompts_of_its_own_kind() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::ReplaceAll, &a_file());
        assert!(!resolution.needs_prompt(false));
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    /// Pressed on a file, "Replace all" used to sweep up the folders further down the list
    /// as well, and a whole folder went for good with no question about it.
    #[test]
    fn replace_all_on_a_file_leaves_folders_to_their_own_question() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::ReplaceAll, &a_file());
        assert!(resolution.needs_prompt(true));

        let mut resolution = ConflictResolution::default();
        resolution.apply(path("dir"), dest("dir"), ReplaceDecision::ReplaceAll, &a_folder());
        assert!(resolution.needs_prompt(false));
        assert!(!resolution.needs_prompt(true));
    }

    #[test]
    fn skip_omits_file_but_continues() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::Skip, &a_file());
        // Skipping one file does not abandon the whole operation
        assert!(!resolution.is_cancelled());
        assert!(resolution.needs_prompt(false));
        assert!(resolution.is_empty());
    }

    #[test]
    fn skip_keeps_previously_approved_files() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"), dest("a.txt"));
        resolution.apply(path("b.txt"), dest("b.txt"), ReplaceDecision::Skip, &a_file());
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    #[test]
    fn cancel_discards_everything() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"), dest("a.txt"));
        resolution.apply(path("b.txt"), dest("b.txt"), ReplaceDecision::Cancel, &a_file());
        assert!(resolution.is_cancelled());
        assert!(resolution.is_empty());
    }

    #[test]
    fn replace_then_skip_keeps_only_replaced() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::Replace, &a_file());
        resolution.apply(path("b.txt"), dest("b.txt"), ReplaceDecision::Skip, &a_file());
        resolution.apply(path("c.txt"), dest("c.txt"), ReplaceDecision::Replace, &a_file());
        assert_eq!(paths_of(resolution), vec![path("a.txt"), path("c.txt")]);
    }

    #[test]
    fn replace_all_then_accepts_rest_without_prompting() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::ReplaceAll, &a_file());
        // Any further conflicting file is taken replacing, bypassing the dialog
        assert!(!resolution.needs_prompt(false));
        resolution.accept_replacing(path("b.txt"), dest("b.txt"), &a_file());
        resolution.accept_replacing(path("c.txt"), dest("c.txt"), &a_file());
        assert_eq!(paths_of(resolution), vec![path("a.txt"), path("b.txt"), path("c.txt")]);
    }

    #[test]
    fn non_conflicting_files_pass_through() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"), dest("a.txt"));
        resolution.accept(path("b.txt"), dest("b.txt"));
        assert!(resolution.needs_prompt(false));
        assert_eq!(paths_of(resolution), vec![path("a.txt"), path("b.txt")]);
    }

    // === Merging versus replacing a folder ===

    #[test]
    fn merge_keeps_the_existing_directory() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("dir"), dest("dir"), ReplaceDecision::Merge, &a_folder());
        assert_eq!(resolution.into_approved()[0].standing, Some(Standing::Merge));
    }

    #[test]
    fn replace_takes_the_existing_directory_away() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("dir"), dest("dir"), ReplaceDecision::Replace, &a_folder());
        assert_eq!(resolution.into_approved()[0].standing, Some(Standing::Replace(a_folder())));
    }

    /// "Replace all" is the destructive answer applied to everything that follows, so
    /// the files it sweeps up must carry the replacing decision too.
    #[test]
    fn replace_all_carries_the_replacing_answer_to_later_files() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("first"), dest("first"), ReplaceDecision::ReplaceAll, &a_file());
        resolution.accept_replacing(path("second"), dest("second"), &a_file());

        let approved = resolution.into_approved();
        assert_eq!(approved[1].standing, Some(Standing::Replace(a_file())));
    }

    /// All that the copy may write over is what was answered about, each as it was then: what
    /// met nothing has no answer, and goes only where nothing is still.
    #[test]
    fn the_answers_hold_what_was_asked_about_as_it_was() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("/from/free"), dest("free"));
        resolution.apply(path("/from/dir"), dest("dir"), ReplaceDecision::Replace, &a_folder());
        resolution.apply(path("/from/a"), dest("a"), ReplaceDecision::ReplaceAll, &a_file());
        resolution.accept_replacing(path("/from/b"), dest("b"), &a_file());
        resolution.apply(path("/from/skip"), dest("skip"), ReplaceDecision::Skip, &a_file());
        resolution.apply(path("/from/pour"), dest("pour"), ReplaceDecision::Merge, &a_folder());

        let answers = resolution.answers(crate::merge::Answer::default());

        assert_eq!(
            answers.places,
            std::collections::HashMap::from([
                (path("/from/dir"), Standing::Replace(a_folder())),
                (path("/from/a"), Standing::Replace(a_file())),
                (path("/from/b"), Standing::Replace(a_file())),
                (path("/from/pour"), Standing::Merge),
            ])
        );
    }

    /// A merge takes nothing away, and is poured into where it was answered: the folder it
    /// meets, asked about next.
    #[test]
    fn merging_asks_for_no_replacement() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("/somewhere/dir"), dest("dir"), ReplaceDecision::Merge, &a_folder());

        assert_eq!(
            resolution.pours(),
            vec![super::super::merge_question::Pour {
                source: path("/somewhere/dir"),
                target: dest("dir"),
                leaving: Vec::new(),
            }]
        );
    }

    // === A folder meeting a file ===

    #[test]
    fn a_folder_and_a_file_under_one_name_clash_either_way() {
        assert_eq!(KindClash::between(true, false), Some(KindClash::FolderOntoFile));
        assert_eq!(KindClash::between(false, true), Some(KindClash::FileOntoFolder));
        assert_eq!(KindClash::between(true, true), None, "a folder over a folder is a question");
        assert_eq!(KindClash::between(false, false), None, "a file over a file is a question");
    }

    #[test]
    fn what_was_left_out_is_said_together_and_copies_nothing() {
        let mut resolution = ConflictResolution::default();
        resolution.refuse("one".into());
        resolution.accept(path("a.txt"), dest("a.txt"));
        resolution.refuse("two".into());
        assert_eq!(resolution.messages(), ["one", "two"]);
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    /// Two files of one name out of a search's results, copied into one folder: the second
    /// went over the first. Whatever the first was answered, the place is its.
    #[test]
    fn a_place_taken_by_an_item_is_taken_for_the_rest() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("2023/a.jpg"), dest("a.jpg"));
        resolution.apply(path("b.txt"), dest("b.txt"), ReplaceDecision::Replace, &a_file());
        resolution.apply(path("dir"), dest("dir"), ReplaceDecision::Merge, &a_folder());
        resolution.accept_replacing(path("c.txt"), dest("c.txt"), &a_file());
        for name in ["a.jpg", "b.txt", "dir", "c.txt"] {
            assert!(resolution.taken(&dest(name)), "{name}");
        }
        assert!(!resolution.taken(&dest("d.txt")));
    }

    /// Skipped, the first leaves its place to the next of its name: that one meets what is
    /// in the folder, and is asked about it as the first was.
    #[test]
    fn a_skipped_or_cancelled_item_takes_no_place() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("2023/a.jpg"), dest("a.jpg"), ReplaceDecision::Skip, &a_file());
        assert!(!resolution.taken(&dest("a.jpg")));
    }

    /// Three of one name: the first goes, the other two are said once, together.
    #[test]
    fn the_items_of_a_name_taken_are_said_once_and_left_out() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("2023/a.jpg"), dest("a.jpg"));
        resolution.refuse_duplicate(&dest("a.jpg"));
        resolution.refuse_duplicate(&dest("a.jpg"));
        assert_eq!(resolution.messages().len(), 1);
        assert!(resolution.messages()[0].contains("\"a.jpg\""), "{:?}", resolution.messages());
        assert_eq!(paths_of(resolution), vec![path("2023/a.jpg")]);
    }

    /// Two names a disk takes for one are both named; one name twice is what it is said to be.
    #[test]
    fn a_name_the_disk_takes_for_another_is_said_with_it() {
        use ConflictOperation::{Copy, Move};
        for operation in [Copy, Move] {
            let clash = Clash::OneName("IMG_1.jpg".into());
            let said = clash_message(&clash, "trip/img_1.JPG", operation);
            assert!(
                said.contains("\"trip/img_1.JPG\"") && said.contains("\"IMG_1.jpg\""),
                "{said}"
            );
            let twice = clash_message(&clash, "trip/IMG_1.jpg", operation);
            assert_eq!(twice, duplicate_message("trip/IMG_1.jpg", operation));
        }
    }

    /// The journal keeps what the copy did, and of that what it made where nothing stood
    /// with what it was like; what it did not come to is not in it at all.
    #[test]
    fn the_journal_keeps_what_the_copy_did() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sources: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|name| {
                let source = tmp.path().join(name);
                std::fs::write(&source, name).unwrap();
                source
            })
            .collect();
        let folder = tmp.path().join("dst");
        let plan = crate::copy_plan::build_copy_plan(
            &sources,
            &folder,
            SymlinkMode::Preserve,
            &crate::gfile::never(),
        )
        .unwrap();
        let done = vec![folder.join("a.txt"), folder.join("b.txt")];
        let created = vec![(folder.join("a.txt"), Some(42))];

        let items = journal_items(&plan, &done, &created, &folder);

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].from.as_deref(), Some(sources[0].as_path()));
        assert_eq!((items[0].fresh, items[0].made), (true, Some(42)));
        assert_eq!(items[1].to.as_deref(), Some(folder.join("b.txt").as_path()));
        assert_eq!((items[1].fresh, items[1].made), (false, None));
        // A copy that did nothing leaves nothing to journal.
        assert!(journal_items(&plan, &[], &[], &folder).is_empty());
    }

    /// The marks come off what was copied, and stay on an item left out, or a folder something
    /// in was. They came off everything, and the two of a hundred that the window named had to
    /// be looked for again.
    #[test]
    fn what_was_not_copied_stays_marked() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (from, folder) = (tmp.path().join("from"), tmp.path().join("to"));
        std::fs::create_dir_all(from.join("tree/deep")).unwrap();
        std::fs::create_dir_all(from.join("whole")).unwrap();
        for file in ["a.txt", "b.txt", "tree/deep/c.txt", "whole/d.txt"] {
            std::fs::write(from.join(file), b"x").unwrap();
        }
        let sources = ["a.txt", "b.txt", "tree", "whole"].map(|name| from.join(name));
        let plan = crate::copy_plan::build_copy_plan(
            &sources,
            &folder,
            SymlinkMode::Preserve,
            &gio::Cancellable::new(),
        )
        .unwrap();
        let left = |at: &str| Mismatch { target: folder.join(at), clash: Clash::Arrived };

        let whole = |names: &[&str]| names.iter().map(|name| from.join(name)).collect::<Vec<_>>();
        assert_eq!(dealt_with(&plan, &[], &[], &folder), sources);
        assert_eq!(
            dealt_with(&plan, &[left("b.txt"), left("tree/deep/c.txt")], &[], &folder),
            whole(&["a.txt", "whole"])
        );
        let unread = Unread {
            source: from.join("tree/deep/closed.txt"),
            name: "tree/deep/closed.txt".into(),
            folder: false,
            reason: String::new(),
        };
        assert_eq!(dealt_with(&plan, &[], &[unread], &folder), whole(&["a.txt", "b.txt", "whole"]));
    }
}
