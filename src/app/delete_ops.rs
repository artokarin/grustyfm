use gtk::prelude::*;
use gtk::{ApplicationWindow, AlertDialog, gio, glib};
use libadwaita::{Toast, ToastOverlay};
use std::path::PathBuf;
use tr::tr;
use tracing::{info, debug, error};
use crate::file_panel::FilePanel;

use super::AppWindow;

impl AppWindow {
    pub(crate) fn delete_files_multiple(
        parent_window: &ApplicationWindow,
        file_paths: &[PathBuf],
        source_panel: &FilePanel,
        toast_overlay: &ToastOverlay,
    ) {
        // A whole question per case, rather than one built from a verb and a noun
        // the translator cannot inflect.
        let count = file_paths.len();
        let question = if count == 1 {
            let file_name = file_paths[0].file_name().unwrap_or_default().to_string_lossy();
            if file_paths[0].is_dir() {
                tr!("Delete the folder \"{}\"?", file_name)
            } else {
                tr!("Delete the file \"{}\"?", file_name)
            }
        } else {
            tr!("Delete {n} item?" | "Delete {n} items?" % count)
        };

        // The confirmation dialog
        let dialog = AlertDialog::builder()
            .modal(true)
            .message(question)
            .detail(tr!("The files will be moved to the wastebasket."))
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

            // Deleting happens asynchronously: a `gio trash` subprocess used to be run
            // per file, synchronously on the UI thread, which froze the window for the
            // whole operation.
            glib::spawn_future_local(async move {
                let mut failures = Vec::new();

                for file_path in &file_paths {
                    match gio::File::for_path(file_path)
                        .trash_future(glib::Priority::DEFAULT)
                        .await
                    {
                        Ok(()) => info!(path = %file_path.display(), "File moved to trash"),
                        Err(error) => {
                            error!(path = %file_path.display(), %error, "Failed to move file to trash");
                            failures.push((file_path.clone(), error));
                        }
                    }
                }

                source_panel.refresh();
                Self::report_delete_result(
                    &window_for_report,
                    &toast_overlay,
                    file_paths.len(),
                    &failures,
                );
            });
        });
    }

    /// Tells the user how the deletion went.
    ///
    /// Errors used to go to the log and nowhere else: the user pressed F8 and got
    /// neither a result nor any explanation of why the file was still there.
    fn report_delete_result(
        parent_window: &ApplicationWindow,
        toast_overlay: &ToastOverlay,
        total: usize,
        failures: &[(PathBuf, glib::Error)],
    ) {
        if failures.is_empty() {
            let message = tr!(
                "{n} item moved to the wastebasket"
                | "{n} items moved to the wastebasket" % total
            );
            toast_overlay.add_toast(Toast::new(&message));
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
