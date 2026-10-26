// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;
use gtk::{ApplicationWindow, AlertDialog, gio, glib};
use libadwaita::{Toast, ToastOverlay};
use std::path::PathBuf;
use tr::tr;
use tracing::{info, debug, error};
use crate::file_panel::FilePanel;
use crate::journal::{Journalled, Kind};

use super::AppWindow;

impl AppWindow {
    /// `first_name` is what the panel calls the first of `file_paths` — the one the
    /// question names when it is alone. Not its path's last component: on Google Drive
    /// that is an id, and the user is asked about a file they cannot recognise.
    pub(crate) fn delete_files_multiple(
        parent_window: &ApplicationWindow,
        file_paths: &[PathBuf],
        first_name: &str,
        source_panel: &FilePanel,
        toast_overlay: &ToastOverlay,
    ) {
        // A whole question per case, rather than one built from a verb and a noun
        // the translator cannot inflect.
        let count = file_paths.len();
        let question = if count == 1 {
            let file_name = first_name;
            if crate::gfile::leads_to_dir(&file_paths[0]) {
                tr!("Delete the folder \"{}\"?", file_name)
            } else {
                tr!("Delete the file \"{}\"?", file_name)
            }
        } else {
            tr!("Delete {n} item?" | "Delete {n} items?" % count)
        };

        // There is no wastebasket on a server: gvfs answers `trash` with "operation not
        // supported" while deleting works (measured on WebDAV). The selection comes from
        // one directory, so it is all on a server or none of it is — and deciding by
        // location rather than by trying is what lets the confirmation say what will
        // happen *before* the user agrees to it.
        let permanent = file_paths.iter().any(|path| crate::remote::deletes_permanently(path));

        let detail = if permanent {
            tr!("The files are on a server and will be deleted permanently, without going to the wastebasket.")
        } else {
            tr!("The files will be moved to the wastebasket.")
        };

        // The confirmation dialog
        let dialog = AlertDialog::builder()
            .modal(true)
            .message(question)
            .detail(detail)
            .buttons(vec![tr!("Cancel"), tr!("Delete")])
            .cancel_button(0)
            .default_button(1)
            .build();

        let file_paths = file_paths.to_vec();
        let source_panel = source_panel.clone();
        let window_for_report = parent_window.clone();
        let toast_overlay = toast_overlay.clone();

        dialog.choose(Some(parent_window), Some(&gio::Cancellable::new()), move |result| {
            if !matches!(result, Ok(1)) {
                debug!("Delete cancelled");
                return;
            }

            if permanent {
                Self::delete_permanently(
                    file_paths,
                    &source_panel,
                    &window_for_report,
                    &toast_overlay,
                    Journalled::New,
                );
            } else {
                Self::move_to_wastebasket(
                    file_paths,
                    source_panel,
                    window_for_report,
                    toast_overlay,
                    Journalled::New,
                );
            }
        });
    }

    /// Moves the files to the wastebasket, which is gio's job and an asynchronous one.
    ///
    /// A `gio trash` subprocess used to be run per file, synchronously on the UI thread,
    /// which froze the window for the whole operation.
    ///
    /// `journalled` says whether this is a deletion of the user's or the undoing of a copy.
    pub(super) fn move_to_wastebasket(
        file_paths: Vec<PathBuf>,
        source_panel: FilePanel,
        parent_window: ApplicationWindow,
        toast_overlay: ToastOverlay,
        journalled: Journalled,
    ) {
        glib::spawn_future_local(async move {
            let began = crate::utils::now();
            let mut failures = Vec::new();

            for file_path in &file_paths {
                match crate::gfile::file(file_path)
                    .trash_future(glib::Priority::DEFAULT)
                    .await
                {
                    Ok(()) => info!(path = %file_path.display(), "File moved to trash"),
                    Err(error) => {
                        error!(path = %file_path.display(), %error, "Failed to move file to trash");
                        failures.push((file_path.clone(), error.to_string()));
                    }
                }
            }

            source_panel.refresh();
            Self::finish_deletion(
                journalled,
                Kind::Trash,
                began,
                &file_paths,
                &failures,
                &parent_window,
                &toast_overlay,
            );
        });
    }

    /// Deletes the files outright, on a worker thread.
    ///
    /// Recursive, and that is why this is not one `g_file_delete`: gio refuses a directory
    /// that is not empty ("Directory not empty", measured on WebDAV), so the one call would
    /// fail on exactly the case a file manager has to handle. [`crate::gfile::delete_tree`]
    /// does the walking, through the backend.
    ///
    /// On the pool rather than the main loop because it is a walk of unknown size across a
    /// network: the widgets it reports back to are carried through a `ThreadGuard` and
    /// touched only in the completion callback, which runs on the main thread.
    pub(super) fn delete_permanently(
        file_paths: Vec<PathBuf>,
        source_panel: &FilePanel,
        parent_window: &ApplicationWindow,
        toast_overlay: &ToastOverlay,
        journalled: Journalled,
    ) {
        let ui = glib::thread_guard::ThreadGuard::new((
            source_panel.clone(),
            parent_window.clone(),
            toast_overlay.clone(),
        ));

        let began = crate::utils::now();
        crate::thread_pool::spawn(move || {
            let mut failures = Vec::new();

            for file_path in &file_paths {
                // Through the backend, recursively, links deleted as links and never
                // walked — `g_file_delete` itself refuses a directory that is not empty.
                match crate::gfile::delete_tree(file_path, None) {
                    Ok(()) => info!(path = %file_path.display(), "File deleted permanently"),
                    Err(error) => {
                        error!(path = %file_path.display(), %error, "Failed to delete file");
                        failures.push((file_path.clone(), error.to_string()));
                    }
                }
            }

            glib::idle_add_once(move || {
                let (source_panel, parent_window, toast_overlay) = ui.into_inner();
                source_panel.refresh();
                Self::finish_deletion(
                    journalled,
                    Kind::Delete,
                    began,
                    &file_paths,
                    &failures,
                    &parent_window,
                    &toast_overlay,
                );
            });
        });
    }

    /// Journals a deletion and says how it went — or, for the undoing of a copy, marks the
    /// copy undone and says that.
    #[allow(clippy::too_many_arguments)]
    fn finish_deletion(
        journalled: Journalled,
        kind: Kind,
        began: i64,
        file_paths: &[PathBuf],
        failures: &[(PathBuf, String)],
        parent_window: &ApplicationWindow,
        toast_overlay: &ToastOverlay,
    ) {
        let permanent = kind == Kind::Delete;
        let total = file_paths.len();
        match journalled {
            Journalled::New => {
                let id = Self::journal_deletion(kind, began, file_paths, failures);
                let undo = (!permanent).then_some(id);
                Self::report_delete_result(parent_window, toast_overlay, total, failures, permanent, undo);
            }
            Journalled::UndoOf(id) => {
                let done = total - failures.len();
                crate::journal::end_undo(id, (done > 0).then_some(!failures.is_empty()));
                if !failures.is_empty() {
                    Self::report_delete_result(parent_window, toast_overlay, total, failures, permanent, None);
                    return;
                }
                let message = if permanent {
                    tr!("Copy undone: {n} copy deleted" | "Copy undone: {n} copies deleted" % done)
                } else {
                    tr!(
                        "Copy undone: {n} copy moved to the wastebasket"
                        | "Copy undone: {n} copies moved to the wastebasket" % done
                    )
                };
                toast_overlay.add_toast(Toast::new(&message));
            }
        }
    }

    /// Notes in the journal what was deleted, and how. Returns its id.
    fn journal_deletion(
        kind: Kind,
        began: i64,
        file_paths: &[PathBuf],
        failures: &[(PathBuf, String)],
    ) -> u64 {
        use crate::journal::{Item, Operation, Outcome};
        // Titled now, while the panel's Drive titles still name them.
        let items = file_paths
            .iter()
            .filter(|path| !failures.iter().any(|(failed, _)| failed == *path))
            .map(|path| Item::new(Some(path), None, false))
            .collect();
        let outcome = match failures.first() {
            None => Outcome::Completed,
            Some((_, error)) => Outcome::Failed(error.clone()),
        };
        crate::journal::record(Operation::new(kind, began, items, file_paths.len(), outcome))
    }

    /// Tells the user how the deletion went.
    ///
    /// Errors used to go to the log and nowhere else: the user pressed F8 and got
    /// neither a result nor any explanation of why the file was still there.
    fn report_delete_result(
        parent_window: &ApplicationWindow,
        toast_overlay: &ToastOverlay,
        total: usize,
        failures: &[(PathBuf, String)],
        permanent: bool,
        undo: Option<u64>,
    ) {
        if failures.is_empty() {
            // Two whole sentences rather than one with a word swapped in: what happened is
            // different in each case, and Russian inflects the noun after the verb.
            let message = if permanent {
                tr!("{n} item deleted permanently" | "{n} items deleted permanently" % total)
            } else {
                tr!(
                    "{n} item moved to the wastebasket"
                    | "{n} items moved to the wastebasket" % total
                )
            };
            toast_overlay.add_toast(match undo {
                Some(id) => super::undo::undo_toast(&message, id),
                None => Toast::new(&message),
            });
            return;
        }

        let details = failures
            .iter()
            .map(|(path, error)| format!("  {} — {}", path.display(), error))
            .collect::<Vec<_>>()
            .join("\n");

        let message = if failures.len() == total {
            tr!("Could not delete:\n{}", details)
        } else {
            tr!(
                "Deleted {} of {}. Could not delete:\n{}",
                total - failures.len(),
                total,
                details
            )
        };

        Self::show_error_dialog(parent_window, &tr!("Deletion error"), &message);
    }
}
