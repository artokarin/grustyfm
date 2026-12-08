// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;
use gtk::ApplicationWindow;
use gtk::glib;
use gtk::glib::subclass::prelude::*;
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{info, debug, error, warn};
use crate::file_panel::FilePanel;
use crate::progress_dialog::OperationOutcome;
use crate::copy_manager::WriteMode;
use crate::copy_plan::SymlinkMode;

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

use super::transfer_dialog::Transfer;
use super::AppWindow;
use super::replace_dialog::{ConflictOperation, ReplaceDecision};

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

/// One source the user has agreed to copy, and how its destination is to be treated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovedSource {
    pub(crate) path: PathBuf,
    pub(crate) existing_dir: ExistingDir,
}

/// The set of files approved for copying, plus the conflict-resolution mode.
///
/// Pulled out of the UI so the selection rules can be tested without GTK: the dialogs
/// are asynchronous, and the logic drifts away from the user's intent all too easily.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ConflictResolution {
    approved: Vec<ApprovedSource>,
    replace_all: bool,
    cancelled: bool,
}

impl ConflictResolution {
    /// Takes a file into the set without asking.
    ///
    /// Either there was no conflict — so there is nothing at the destination to
    /// replace — or "Replace all" is on, which carries the replacing answer with it.
    pub(crate) fn accept(&mut self, path: PathBuf) {
        let existing_dir = if self.replace_all {
            ExistingDir::Replace
        } else {
            ExistingDir::Merge
        };
        self.approved.push(ApprovedSource { path, existing_dir });
    }

    /// Applies the user's answer to the conflict over `path`.
    pub(crate) fn apply(&mut self, path: PathBuf, decision: ReplaceDecision) {
        match decision {
            ReplaceDecision::Merge => self.approved.push(ApprovedSource {
                path,
                existing_dir: ExistingDir::Merge,
            }),
            ReplaceDecision::Replace => self.approved.push(ApprovedSource {
                path,
                existing_dir: ExistingDir::Replace,
            }),
            ReplaceDecision::ReplaceAll => {
                self.replace_all = true;
                self.approved.push(ApprovedSource {
                    path,
                    existing_dir: ExistingDir::Replace,
                });
            }
            ReplaceDecision::Skip => {}
            ReplaceDecision::Cancel => {
                self.cancelled = true;
                self.approved.clear();
            }
        }
    }

    /// Whether the user still has to be asked about the next conflict.
    pub(crate) fn needs_prompt(&self) -> bool {
        !self.replace_all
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

    /// The destination directories that have to be taken away before copying.
    ///
    /// Only directories: a file at the destination is replaced by the copy itself —
    /// `g_file_replace`, which keeps the old one until the new one is complete.
    pub(crate) fn directories_to_replace(&self, arrival: &Arrival) -> Vec<PathBuf> {
        self.approved
            .iter()
            .filter(|a| a.existing_dir == ExistingDir::Replace)
            .filter_map(|a| arrival.name_of(&a.path))
            .map(|name| arrival.folder.join(name))
            .filter(|target| crate::gfile::is_dir(target))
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
        self.imp()
            .settings
            .get()
            .is_some_and(|settings| settings.boolean(COPY_AT_ONCE_KEY))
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
                Self::check_file_conflicts_and_copy(&sources, &arrival, &panel, options, &window)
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
    // the copy launched — once, over the approved set.
    pub(super) fn check_file_conflicts_and_copy(
        source_paths: &[PathBuf],
        arrival: &Arrival,
        target_panel: &FilePanel,
        options: CopyOptions,
        parent_window: &ApplicationWindow,
    ) {
        Self::resolve_copy_conflicts(
            source_paths.to_vec(),
            arrival.clone(),
            target_panel.clone(),
            options,
            parent_window.clone(),
            0,
            ConflictResolution::default(),
        );
    }

    // Walks the selection from `index`, settling every conflict on the way.
    //
    // The loop runs as far as it can and only gives up the thread when it has to ask
    // the user something; the answer's callback calls back in with the next index. It
    // used to recurse for *every* file, conflict or not, and each frame held a fresh
    // clone of the whole selection — so the live memory grew with the square of the
    // number of files and the stack with their number. Selecting a large directory and
    // pressing F5 exhausted both before a single byte was copied.
    fn resolve_copy_conflicts(
        source_paths: Vec<PathBuf>,
        arrival: Arrival,
        target_panel: FilePanel,
        options: CopyOptions,
        parent_window: ApplicationWindow,
        start_index: usize,
        resolution: ConflictResolution,
    ) {
        let mut resolution = resolution;

        for index in start_index..source_paths.len() {
            let source_path = source_paths[index].clone();

            if !crate::utils::path_exists(&source_path) {
                let message = tr!("The file or directory does not exist:\n{}", source_path.display());
                Self::show_error_dialog(&parent_window, &tr!("Copy error"), &message);
                continue;
            }

            // file_name() is empty only for the root and for paths ending in "..";
            // there is nowhere to copy those, so they are skipped. The name is the one the
            // plan will give the copy, or the conflict would be looked for under another.
            let Some(file_name) = arrival.name_of(&source_path) else {
                warn!(path = %source_path.display(), "Skipping: could not work out the file name");
                continue;
            };
            let target_path = arrival.folder.join(file_name);

            // No conflict, or the user already chose "Replace all" — take it without asking
            if !crate::utils::path_exists(&target_path) || !resolution.needs_prompt() {
                resolution.accept(source_path);
                continue;
            }

            // The one case that cannot be settled here and now. The rest of the walk
            // resumes from the dialog's callback.
            let has_more_files = index + 1 < source_paths.len();

            let source_paths_for_dialog = source_paths.clone();
            let arrival_for_dialog = arrival.clone();
            let target_panel_for_dialog = target_panel.clone();
            let parent_window_for_dialog = parent_window.clone();
            let source_path_for_dialog = source_path.clone();

            Self::show_replace_dialog(
                &parent_window,
                &source_path,
                &target_path,
                ConflictOperation::Copy,
                has_more_files,
                move |decision| {
                    // An Fn callback, so the state is cloned on every call
                    let mut resolution = resolution.clone();
                    resolution.apply(source_path_for_dialog.clone(), decision);

                    if resolution.is_cancelled() {
                        debug!("Copy cancelled by the user");
                        return;
                    }

                    Self::resolve_copy_conflicts(
                        source_paths_for_dialog.clone(),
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

        // The whole list is settled — start copying the approved set
        if resolution.is_empty() {
            debug!("Copy abandoned: no files left");
            return;
        }

        Self::start_actual_copy_operation(
            &resolution,
            &arrival,
            &target_panel,
            options,
            &parent_window,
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
        use crate::journal::{Item, Kind, Operation, Outcome};
        let items = outcome
            .plan
            .items
            .iter()
            .filter(|item| item.target().parent() == Some(target_dir))
            .map(|item| {
                let fresh = outcome.created.iter().any(|made| made == item.target());
                Item::new(Some(item.source()), Some(item.target()), fresh)
            })
            .collect();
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
        let replace_dirs = resolution.directories_to_replace(arrival);
        let footprint = crate::operations::Footprint::Copy {
            sources: sources.clone(),
            destination: arrival.folder.clone(),
        };
        let title = Self::copy_title(&sources);
        let arrival = arrival.clone();
        let parent = parent_window.clone();
        let parent_window = parent_window.clone();

        // Queued, and started on its turn: copies onto a disk that is busy wait for it.
        let operation = crate::operations::begin(crate::operations::Kind::Copy, title, footprint, move |id, progress| {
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
                    if let Some(message) = outcome.plan.skipped_message() {
                        info!(skipped = ?outcome.plan.skipped, "Left out of the copy");
                        if let Some(window) = window {
                            window.show_toast(&message);
                        }
                    }

                    match outcome.result {
                        Ok(()) => {
                            info!(items = outcome.plan.items.len(), "All files copied successfully");
                            if let Some(window) = window {
                                window.unmark(&copied);
                            }
                            if options.verify_checksums {
                                Self::verify_copied_files(&outcome.plan, progress, &parent_window, id);
                            } else {
                                crate::operations::end(id, OperationOutcome::Completed);
                            }
                        }
                        Err(ref error) if error.is_cancelled() => {
                            debug!("Copy cancelled by user");
                            crate::operations::end(id, OperationOutcome::Cancelled);
                        }
                        Err(error) => {
                            // Said, and kept in the list: the copy used to just stop,
                            // leaving a half-filled target directory and no explanation.
                            error!(error = %error, "File copy failed");
                            crate::operations::end(id, OperationOutcome::Failed(error.to_string()));
                            if let Some(window) = window {
                                window.report_failed_operation(&tr!("Copying failed: {}", error));
                            }
                        }
                    }
                },
            );
        });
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

    /// Just the paths, for the cases that do not care how a directory is treated.
    fn paths_of(resolution: ConflictResolution) -> Vec<PathBuf> {
        resolution.into_approved().into_iter().map(|a| a.path).collect()
    }

    #[test]
    fn resolution_starts_empty() {
        let resolution = ConflictResolution::default();
        assert!(resolution.needs_prompt());
        assert!(!resolution.is_cancelled());
        assert!(resolution.is_empty());
    }

    #[test]
    fn accept_adds_file() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"));
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    /// Nothing was in the way, so there is no directory at the destination to take
    /// away — accepting must never imply replacing one.
    #[test]
    fn accept_without_a_conflict_does_not_replace_a_directory() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"));
        assert_eq!(
            resolution.into_approved()[0].existing_dir,
            ExistingDir::Merge
        );
    }

    #[test]
    fn replace_adds_only_current_file() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::Replace);
        // The next conflict still has to be asked about — this was the bug:
        // agreeing to replace one file overwrote every other one
        assert!(resolution.needs_prompt());
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    #[test]
    fn replace_all_stops_further_prompts() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::ReplaceAll);
        assert!(!resolution.needs_prompt());
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    #[test]
    fn skip_omits_file_but_continues() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::Skip);
        // Skipping one file does not abandon the whole operation
        assert!(!resolution.is_cancelled());
        assert!(resolution.needs_prompt());
        assert!(resolution.is_empty());
    }

    #[test]
    fn skip_keeps_previously_approved_files() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"));
        resolution.apply(path("b.txt"), ReplaceDecision::Skip);
        assert_eq!(paths_of(resolution), vec![path("a.txt")]);
    }

    #[test]
    fn cancel_discards_everything() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"));
        resolution.apply(path("b.txt"), ReplaceDecision::Cancel);
        assert!(resolution.is_cancelled());
        assert!(resolution.is_empty());
    }

    #[test]
    fn replace_then_skip_keeps_only_replaced() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::Replace);
        resolution.apply(path("b.txt"), ReplaceDecision::Skip);
        resolution.apply(path("c.txt"), ReplaceDecision::Replace);
        assert_eq!(paths_of(resolution), vec![path("a.txt"), path("c.txt")]);
    }

    #[test]
    fn replace_all_then_accepts_rest_without_prompting() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("a.txt"), ReplaceDecision::ReplaceAll);
        // Any further conflicting file goes through accept, bypassing the dialog
        assert!(!resolution.needs_prompt());
        resolution.accept(path("b.txt"));
        resolution.accept(path("c.txt"));
        assert_eq!(
            paths_of(resolution),
            vec![path("a.txt"), path("b.txt"), path("c.txt")]
        );
    }

    #[test]
    fn non_conflicting_files_pass_through() {
        let mut resolution = ConflictResolution::default();
        resolution.accept(path("a.txt"));
        resolution.accept(path("b.txt"));
        assert!(resolution.needs_prompt());
        assert_eq!(paths_of(resolution), vec![path("a.txt"), path("b.txt")]);
    }

    // === Merging versus replacing a folder ===

    #[test]
    fn merge_keeps_the_existing_directory() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("dir"), ReplaceDecision::Merge);
        assert_eq!(
            resolution.into_approved()[0].existing_dir,
            ExistingDir::Merge
        );
    }

    #[test]
    fn replace_takes_the_existing_directory_away() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("dir"), ReplaceDecision::Replace);
        assert_eq!(
            resolution.into_approved()[0].existing_dir,
            ExistingDir::Replace
        );
    }

    /// "Replace all" is the destructive answer applied to everything that follows, so
    /// the files it sweeps up must carry the replacing decision too.
    #[test]
    fn replace_all_carries_the_replacing_answer_to_later_files() {
        let mut resolution = ConflictResolution::default();
        resolution.apply(path("first"), ReplaceDecision::ReplaceAll);
        resolution.accept(path("second"));

        let approved = resolution.into_approved();
        assert_eq!(approved[1].existing_dir, ExistingDir::Replace);
    }

    /// Only real directories are listed for replacement: a file at the destination is
    /// replaced by the copy itself, in one atomic rename.
    #[test]
    fn only_existing_directories_are_listed_for_replacement() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target_dir = tmp.path();
        std::fs::create_dir(target_dir.join("dir")).unwrap();
        std::fs::write(target_dir.join("file.txt"), b"x").unwrap();

        let mut resolution = ConflictResolution::default();
        resolution.apply(path("/somewhere/dir"), ReplaceDecision::Replace);
        resolution.apply(path("/somewhere/file.txt"), ReplaceDecision::Replace);
        resolution.apply(path("/somewhere/absent"), ReplaceDecision::Replace);

        assert_eq!(
            resolution.directories_to_replace(&Arrival::into(target_dir)),
            vec![target_dir.join("dir")]
        );
    }

    #[test]
    fn merging_asks_for_no_replacement() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("dir")).unwrap();

        let mut resolution = ConflictResolution::default();
        resolution.apply(path("/somewhere/dir"), ReplaceDecision::Merge);

        assert!(resolution.directories_to_replace(&Arrival::into(tmp.path())).is_empty());
    }
}
