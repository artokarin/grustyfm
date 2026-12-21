// SPDX-License-Identifier: GPL-3.0-or-later

use crate::copy_manager::WriteMode;
use crate::copy_plan::SymlinkMode;
use crate::file_panel::FilePanel;
use crate::progress_dialog::OperationOutcome;
use gtk::ApplicationWindow;
use gtk::glib;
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
    /// What a merge does with the files already in the folder it pours into: the answer
    /// to the question asked before it starts ([`super::merge_question`]).
    pub existing_files: crate::merge::ExistingFiles,
}

use crate::destination::Arrival;
use crate::transfer_look::Looked;

use super::AppWindow;
use super::replace_dialog::{ConflictOperation, ReplaceDecision};
use super::transfer_dialog::Transfer;

/// Whether F5 copies at once, and Shift+F5 asks through the dialog — or the other way.
pub(crate) const COPY_AT_ONCE_KEY: &str = "copy-at-once";
/// Whether a copy runs with no progress window — what the dialog's switch starts from.
pub(crate) const COPY_IN_BACKGROUND_KEY: &str = "copy-in-background";

/// What becomes of a directory that already occupies the destination name.
///
/// "Replace" used to mean this silently and only ever one way: the files were poured
/// into the directory that was already there, and whatever it held besides survived.
/// For a file that is what replacing means; for a directory it is merging, which is a
/// different thing, so the user is now asked which one they meant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ExistingDir {
    /// Pour the copy into the directory that is already there.
    #[default]
    Merge,
    /// Take the directory that is already there away first.
    Replace,
}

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
    pub(crate) fn message_at(self, target: &Path, operation: ConflictOperation) -> String {
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        let link = crate::gfile::query(target, false, None)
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
fn journal_items(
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

/// The sentence for what turned up, after the question, in a place that was free when it was
/// asked: left as it is, and what was to go there did not ([`crate::merge::Clash::Arrived`]).
pub(crate) fn arrived_message(name: &str, operation: ConflictOperation) -> String {
    match operation {
        ConflictOperation::Copy => tr!(
            "\"{}\" turned up in the target folder after the question about it, so it was left as it is and the copy was not made. Copy it again to say what to do with it.",
            name
        ),
        ConflictOperation::Move => tr!(
            "\"{}\" turned up in the target folder after the question about it, so it was left as it is, and what was to be moved there stays where it was. Move it again to say what to do with it.",
            name
        ),
    }
}

/// How many of a merge's mismatches are named; the rest are counted.
const MISMATCHES_NAMED: usize = 10;

/// The sentences for what a merge could not do, named by their path below `folder`, where
/// the merged folders are — the same sentences as for a folder meeting a file at the top.
pub(crate) fn mismatch_messages(
    mismatches: &[crate::merge::Mismatch],
    folder: &Path,
    operation: ConflictOperation,
) -> String {
    use crate::merge::Clash;
    let mut lines: Vec<String> = mismatches
        .iter()
        .take(MISMATCHES_NAMED)
        .map(|mismatch| {
            let name =
                mismatch.target.strip_prefix(folder).unwrap_or(&mismatch.target).to_string_lossy();
            match mismatch.clash {
                Clash::FolderOntoFile => KindClash::FolderOntoFile.message(&name, false, operation),
                Clash::FolderOntoLink => KindClash::FolderOntoFile.message(&name, true, operation),
                Clash::FileOntoFolder => KindClash::FileOntoFolder.message(&name, false, operation),
                Clash::Arrived => arrived_message(&name, operation),
            }
        })
        .collect();
    let rest = mismatches.len().saturating_sub(MISMATCHES_NAMED);
    if rest > 0 {
        lines.push(tr!("…and {n} more" | "…and {n} more" % rest));
    }
    lines.join("\n\n")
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

/// One source the user has agreed to copy, and how its destination is to be treated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovedSource {
    pub(crate) path: PathBuf,
    /// Where it goes: the folder and the name it arrives under.
    pub(crate) target: PathBuf,
    /// A folder stood at `target` when it was asked about.
    pub(crate) folder: bool,
    pub(crate) existing_dir: ExistingDir,
    /// Nothing was in its place when it was asked about, so nobody answered what to do with
    /// anything there: it goes only where nothing is still, and what has turned up there by
    /// then is left as it is ([`crate::merge::Clash::Arrived`]).
    pub(crate) free: bool,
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
        self.take(path, target, ExistingDir::Merge, true, false);
    }

    /// Takes a file into the set without asking, a conflict of a kind "Replace all" was
    /// pressed for — over a folder (`folder`) or over a file: it carries the replacing
    /// answer with it.
    pub(crate) fn accept_replacing(&mut self, path: PathBuf, target: PathBuf, folder: bool) {
        self.take(path, target, ExistingDir::Replace, false, folder);
    }

    fn take(
        &mut self,
        path: PathBuf,
        target: PathBuf,
        existing_dir: ExistingDir,
        free: bool,
        folder: bool,
    ) {
        self.claimed.insert(target.clone());
        self.approved.push(ApprovedSource { path, target, folder, existing_dir, free });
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

    /// Applies the user's answer to the conflict over `path`, which goes to `target`: over
    /// a folder (`folder`), or over a file.
    pub(crate) fn apply(
        &mut self,
        path: PathBuf,
        target: PathBuf,
        decision: ReplaceDecision,
        folder: bool,
    ) {
        match decision {
            ReplaceDecision::Merge => {
                self.merges.push(super::merge_question::Pour {
                    source: path.clone(),
                    target: target.clone(),
                });
                self.take(path, target, ExistingDir::Merge, false, folder);
            }
            ReplaceDecision::Replace => {
                self.take(path, target, ExistingDir::Replace, false, folder);
            }
            ReplaceDecision::ReplaceAll => {
                self.replace_all.set(folder);
                self.take(path, target, ExistingDir::Replace, false, folder);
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

    /// The sources whose place was free when they were asked about: they go only where
    /// nothing is still.
    pub(crate) fn free_sources(&self) -> Vec<PathBuf> {
        self.approved.iter().filter(|a| a.free).map(|a| a.path.clone()).collect()
    }

    /// The destination directories that have to be taken away before copying: those a
    /// folder stood in when the answer was "Replace".
    ///
    /// Only directories: a file at the destination is replaced by the copy itself —
    /// `g_file_replace`, which keeps the old one until the new one is complete. Decided by
    /// what was looked at before the questions, not asked of the disk again: this is the
    /// main thread. A folder gone since is no matter — there is nothing to take aside.
    pub(crate) fn directories_to_replace(&self) -> Vec<PathBuf> {
        self.approved
            .iter()
            .filter(|a| a.existing_dir == ExistingDir::Replace && a.folder)
            .map(|a| a.target.clone())
            .collect()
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
        source_paths: &[PathBuf],
        source_names: &[String],
        target_dir: &Path,
        target_panel: &FilePanel,
    ) {
        let sources = source_paths.to_vec();
        let fallback = target_panel.clone();
        let window = parent_window.clone();
        Self::show_transfer_dialog(
            parent_window,
            Transfer::Copy,
            source_paths,
            source_names,
            target_dir,
            target_panel,
            move |options, arrival| {
                let panel = Self::panel_at(&window, &arrival.folder).unwrap_or(fallback);
                // The dialog has judged where the files go: no second look at that.
                Self::check_file_conflicts_and_copy(
                    &sources, &arrival, &panel, options, &window, false,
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
                    source_path.display()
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
            if item.there.is_none() {
                resolution.accept(source_path, target_path);
                continue;
            }
            let folder = item.target_is_dir();

            // The kinds are checked before anything is asked, as a move does: no answer
            // on offer describes what could happen when a folder meets a file.
            if let Some(clash) = KindClash::between(item.source_is_dir(), folder) {
                resolution.refuse(clash.message_for(item, ConflictOperation::Copy));
                continue;
            }

            // "Replace all" pressed for this kind of conflict: taken without asking.
            if !resolution.needs_prompt(folder) {
                resolution.accept_replacing(source_path, target_path, folder);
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
                        folder,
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
                let Some(existing_files) = answer else {
                    debug!("Copy called off at the question about the files already there");
                    return;
                };
                Self::start_actual_copy_operation(
                    &resolution,
                    &arrival,
                    &target_panel,
                    CopyOptions { existing_files, ..options },
                    &window,
                );
            },
        );
    }

    /// Notes the copy in the journal — cancelled or failed too, since what it made by then
    /// is still there to be taken away; but not one that did nothing at all, which would
    /// only stand in Ctrl+Z's way with nothing to undo.
    fn journal_copy(
        outcome: &crate::copy_manager::CopyOutcome,
        target_dir: &Path,
        asked: usize,
        began: i64,
    ) {
        use crate::journal::{Kind, Operation, Outcome};
        let items = journal_items(&outcome.plan, &outcome.done, &outcome.created, target_dir);
        if items.is_empty() {
            debug!("The copy did nothing; not journalled");
            return;
        }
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
        arrival: &Arrival,
        _target_panel: &FilePanel,
        options: CopyOptions,
        parent_window: &ApplicationWindow,
    ) {
        let sources = resolution.source_paths();
        let replace_dirs = resolution.directories_to_replace();
        let free_sources = resolution.free_sources();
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
                // The completion callback runs on the main thread but must be Send to get
                // there. ThreadGuard is what makes that legal: it is Send for any T and grants
                // access only from the creating thread, which is exactly where idle_add_once
                // delivers. The reporter needs none of that — it is plain `Arc`s.
                let window_guard = glib::thread_guard::ThreadGuard::new(parent_window);
                let journal_target = arrival.folder.clone();
                let asked = sources.len();
                // What is copied comes off the marks, as in Total Commander; what is not stays on.
                let copied = sources.clone();
                let began = crate::utils::now();

                crate::copy_manager::copy_async(
                    sources,
                    arrival.folder.clone(),
                    arrival.rename.clone(),
                    options.symlink_mode,
                    replace_dirs,
                    free_sources,
                    options.write_mode,
                    options.existing_files,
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
                        // What a merge left as it was, by the answer given, and what it could not
                        // do at all.
                        if let Some(window) = window {
                            if !outcome.kept.is_empty() {
                                window.show_toast(&tr!(
                                "{n} file was not replaced: it was in the target folder already"
                                    | "{n} files were not replaced: they were in the target folder already"
                                    % outcome.kept.len()
                            ));
                            }
                            if !outcome.mismatches.is_empty() {
                                Self::show_error_dialog(
                                    window.upcast_ref::<ApplicationWindow>(),
                                    &tr!("Not everything was copied"),
                                    &mismatch_messages(
                                        &outcome.mismatches,
                                        &journal_target,
                                        ConflictOperation::Copy,
                                    ),
                                );
                            }
                        }

                        match outcome.result {
                            Ok(()) => {
                                info!(
                                    items = outcome.plan.items.len(),
                                    "All files copied successfully"
                                );
                                if let Some(window) = window {
                                    window.unmark(&copied);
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

    /// Just the paths, for the cases that do not care how a directory is treated.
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

    /// Nothing was in the way, so there is no directory at the destination to take
    /// away — accepting must never imply replacing one.
    #[test]
    fn accept_without_a_conflict_does_not_replace_a_directory() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"), dest("a.txt"));
        assert_eq!(resolution.into_approved()[0].existing_dir, ExistingDir::Merge);
    }

    #[test]
    fn replace_adds_only_current_file() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::Replace, false);
        // The next conflict still has to be asked about — this was the bug:
        // agreeing to replace one file overwrote every other one
        assert!(resolution.needs_prompt(false));
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    #[test]
    fn replace_all_stops_further_prompts_of_its_own_kind() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::ReplaceAll, false);
        assert!(!resolution.needs_prompt(false));
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    /// Pressed on a file, "Replace all" used to sweep up the folders further down the list
    /// as well, and a whole folder went for good with no question about it.
    #[test]
    fn replace_all_on_a_file_leaves_folders_to_their_own_question() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::ReplaceAll, false);
        assert!(resolution.needs_prompt(true));

        let mut resolution = ConflictResolution::default();
        resolution.apply(path("dir"), dest("dir"), ReplaceDecision::ReplaceAll, true);
        assert!(resolution.needs_prompt(false));
        assert!(!resolution.needs_prompt(true));
    }

    #[test]
    fn skip_omits_file_but_continues() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::Skip, false);
        // Skipping one file does not abandon the whole operation
        assert!(!resolution.is_cancelled());
        assert!(resolution.needs_prompt(false));
        assert!(resolution.is_empty());
    }

    #[test]
    fn skip_keeps_previously_approved_files() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"), dest("a.txt"));
        resolution.apply(path("b.txt"), dest("b.txt"), ReplaceDecision::Skip, false);
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    #[test]
    fn cancel_discards_everything() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"), dest("a.txt"));
        resolution.apply(path("b.txt"), dest("b.txt"), ReplaceDecision::Cancel, false);
        assert!(resolution.is_cancelled());
        assert!(resolution.is_empty());
    }

    #[test]
    fn replace_then_skip_keeps_only_replaced() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::Replace, false);
        resolution.apply(path("b.txt"), dest("b.txt"), ReplaceDecision::Skip, false);
        resolution.apply(path("c.txt"), dest("c.txt"), ReplaceDecision::Replace, false);
        assert_eq!(paths_of(resolution), vec![path("a.txt"), path("c.txt")]);
    }

    #[test]
    fn replace_all_then_accepts_rest_without_prompting() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), dest("a.txt"), ReplaceDecision::ReplaceAll, false);
        // Any further conflicting file is taken replacing, bypassing the dialog
        assert!(!resolution.needs_prompt(false));
        resolution.accept_replacing(path("b.txt"), dest("b.txt"), false);
        resolution.accept_replacing(path("c.txt"), dest("c.txt"), false);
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
        resolution.apply(path("dir"), dest("dir"), ReplaceDecision::Merge, true);
        assert_eq!(resolution.into_approved()[0].existing_dir, ExistingDir::Merge);
    }

    #[test]
    fn replace_takes_the_existing_directory_away() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("dir"), dest("dir"), ReplaceDecision::Replace, true);
        assert_eq!(resolution.into_approved()[0].existing_dir, ExistingDir::Replace);
    }

    /// "Replace all" is the destructive answer applied to everything that follows, so
    /// the files it sweeps up must carry the replacing decision too.
    #[test]
    fn replace_all_carries_the_replacing_answer_to_later_files() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("first"), dest("first"), ReplaceDecision::ReplaceAll, false);
        resolution.accept_replacing(path("second"), dest("second"), false);

        let approved = resolution.into_approved();
        assert_eq!(approved[1].existing_dir, ExistingDir::Replace);
    }

    /// Only the folders that stood in the way are listed for replacement — as they were
    /// when asked about, the disk not asked again: a file at the destination is replaced by
    /// the copy itself, in one atomic rename.
    #[test]
    fn only_folders_answered_replace_are_listed_for_replacement() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("/somewhere/dir"), dest("dir"), ReplaceDecision::Replace, true);
        resolution.apply(
            path("/somewhere/file.txt"),
            dest("file.txt"),
            ReplaceDecision::Replace,
            false,
        );
        resolution.apply(path("/somewhere/all"), dest("all"), ReplaceDecision::ReplaceAll, true);
        resolution.accept_replacing(path("/somewhere/swept"), dest("swept"), true);
        resolution.accept(path("/somewhere/free"), dest("free"));

        assert_eq!(
            resolution.directories_to_replace(),
            vec![dest("dir"), dest("all"), dest("swept")]
        );
    }

    /// A merge takes nothing away, and is poured into where it was answered: the folder it
    /// meets, asked about next.
    #[test]
    fn merging_asks_for_no_replacement() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("/somewhere/dir"), dest("dir"), ReplaceDecision::Merge, true);

        assert!(resolution.directories_to_replace().is_empty());
        assert_eq!(
            resolution.pours(),
            vec![super::super::merge_question::Pour {
                source: path("/somewhere/dir"),
                target: dest("dir"),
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
        resolution.apply(path("b.txt"), dest("b.txt"), ReplaceDecision::Replace, false);
        resolution.apply(path("dir"), dest("dir"), ReplaceDecision::Merge, true);
        resolution.accept_replacing(path("c.txt"), dest("c.txt"), false);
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
        resolution.apply(path("2023/a.jpg"), dest("a.jpg"), ReplaceDecision::Skip, false);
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

    /// Only what was taken with nothing in its place is free: an answer about what was
    /// there — replace, merge — lets the copy go over it.
    #[test]
    fn only_what_met_nothing_is_free() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"), dest("a.txt"));
        resolution.apply(path("b.txt"), dest("b.txt"), ReplaceDecision::Replace, false);
        resolution.apply(path("c.txt"), dest("c.txt"), ReplaceDecision::ReplaceAll, false);
        resolution.accept_replacing(path("d.txt"), dest("d.txt"), false);
        resolution.apply(path("dir"), dest("dir"), ReplaceDecision::Merge, true);
        assert_eq!(resolution.free_sources(), vec![path("a.txt")]);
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
        let plan =
            crate::copy_plan::build_copy_plan(&sources, &folder, SymlinkMode::Preserve, None)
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
}
