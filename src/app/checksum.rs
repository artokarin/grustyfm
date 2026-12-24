// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;
use gtk::{ApplicationWindow, Window};
use gtk::{gio, glib};
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{debug, error, info, warn};

use super::AppWindow;

#[derive(Debug, Clone)]
pub(crate) struct ChecksumResult {
    pub source_path: std::path::PathBuf,
    pub source_checksum: Option<String>,
    pub target_checksum: Option<String>,
    pub checksums_match: bool,
    pub error_message: Option<String>,
    /// Stopped while it was read — the pass cancelled in the middle of it: neither a match
    /// nor a failure, and said so.
    pub interrupted: bool,
}

impl ChecksumResult {
    /// Nothing to say of it: it was read to the end, and is what the source is.
    fn fine(&self) -> bool {
        self.checksums_match && self.error_message.is_none()
    }

    fn interrupted(source_path: &Path) -> Self {
        ChecksumResult {
            source_path: source_path.to_path_buf(),
            source_checksum: None,
            target_checksum: None,
            checksums_match: false,
            error_message: None,
            interrupted: true,
        }
    }
}

/// Builds the ChecksumResult for one file: the MD5 of the source and of the target, as part
/// of the operation `progress` counts — its bytes into the pass's counter, the pause parked
/// and the cancellation taken after every block, and the cancellation handed to every read
/// as well, so that a server that stopped answering is interrupted too. A file stopped in
/// the middle is [`ChecksumResult::interrupted`]. `pace` holds the reads to the tests'
/// pace, as the copy is held ([`crate::copy_manager::test_pace`]).
pub(crate) fn verify_file_checksum(
    source_path: &Path,
    target_path: &Path,
    progress: &crate::progress_dialog::MultiFileProgressReporter,
    pace: &mut Option<crate::copy_manager::Pace>,
) -> ChecksumResult {
    let mut stop = |bytes: u64| {
        if let Some(pace) = pace.as_mut()
            && !pace.wait(bytes, &|| progress.checkpoint())
        {
            return true;
        }
        progress.checkpoint()
    };
    let (done, cancellable) = (&progress.checksum_done, &progress.cancellable);
    // Through GIO, so a copy on a phone or a server is read back by its backend. The copy
    // from the disk, past the page cache: through it the pass read back the pages the copy
    // had just written, and checked the copying, not the disk.
    let md5 = crate::checksum::Algorithm::Md5;
    let source_checksum =
        crate::checksum::of_file_stopping(source_path, md5, done, cancellable, &mut stop);
    if source_checksum.is_err() && progress.is_cancelled() {
        return ChecksumResult::interrupted(source_path);
    }
    let target_checksum =
        crate::checksum::of_file_from_disk(target_path, md5, done, cancellable, &mut stop).map(
            |(digest, reading)| {
                debug!(path = %target_path.display(), ?reading, "The copy read back");
                digest
            },
        );
    if target_checksum.is_err() && progress.is_cancelled() {
        return ChecksumResult::interrupted(source_path);
    }

    match (source_checksum, target_checksum) {
        (Ok(source), Ok(target)) => {
            let checksums_match = source == target;
            if checksums_match {
                info!(path = %source_path.display(), "Checksums match");
            } else {
                warn!(path = %source_path.display(), "Checksums do NOT match");
            }
            ChecksumResult {
                source_path: source_path.to_path_buf(),
                source_checksum: Some(source),
                target_checksum: Some(target),
                checksums_match,
                error_message: None,
                interrupted: false,
            }
        }
        (Err(e), _) | (_, Err(e)) => {
            error!(path = %source_path.display(), error = %e, "Checksum verification failed");
            ChecksumResult {
                source_path: source_path.to_path_buf(),
                source_checksum: None,
                target_checksum: None,
                checksums_match: false,
                error_message: Some(tr!("Checksum verification error: {}", e)),
                interrupted: false,
            }
        }
    }
}

impl AppWindow {
    /// Verifies every file the copy actually produced, as the last part of operation `id`:
    /// on its thread, with its counters, so the operations' list says "Verifying
    /// checksums..." and Cancel stops it. Ends the operation.
    ///
    /// The pairs come from the copy plan, so the contents of a selected folder are
    /// covered. Verification used to walk the user's original selection and test
    /// `is_file()` on each entry, which meant that picking a folder and turning MD5 on
    /// verified nothing whatsoever, silently.
    ///
    /// What it found: everything matching is a toast, whose button shows the results;
    /// anything else is the results window, at once — that is what the pass was for.
    pub(crate) fn verify_copied_files(
        plan: &crate::copy_plan::CopyPlan,
        progress: crate::progress_dialog::MultiFileProgressReporter,
        parent_window: &ApplicationWindow,
        id: crate::operations::Id,
    ) {
        let pairs: Vec<(PathBuf, PathBuf, String, u64)> = plan
            .items
            .iter()
            .filter_map(|item| match item {
                crate::copy_plan::CopyItem::File { source, target, display_name, size, .. } => {
                    Some((source.clone(), target.clone(), display_name.clone(), *size))
                }
                _ => None,
            })
            .collect();
        // Both copies of every file are read.
        let to_read: u64 = pairs.iter().map(|(_, _, _, size)| size.saturating_mul(2)).sum();

        let target_dir = plan
            .items
            .first()
            .and_then(|item| item.target().parent().map(Path::to_path_buf))
            .unwrap_or_default();

        let expected = pairs.len();
        let ui = glib::thread_guard::ThreadGuard::new(parent_window.clone());

        crate::thread_pool::spawn_own("operation", move || {
            progress.start_checksum_phase(to_read);
            let mut pace = crate::copy_manager::test_pace().map(crate::copy_manager::Pace::new);

            let mut checksum_results: Vec<ChecksumResult> = Vec::new();
            for (source_path, target_path, display_name, _) in &pairs {
                // Here between files, and after every block inside one: a file stopped in
                // the middle is said as stopped, its digest none. Between files alone, a
                // 60 GB image read twice over held the cancellation for tens of minutes.
                if progress.checkpoint() {
                    break;
                }
                progress.set_checksum_current_file(display_name);
                let result = verify_file_checksum(source_path, target_path, &progress, &mut pace);
                progress.complete_checksum_file();
                let stopped = result.interrupted;
                checksum_results.push(result);
                if stopped {
                    break;
                }
            }
            let verified = checksum_results.iter().filter(|r| !r.interrupted).count();
            if verified < expected {
                info!(verified, total = expected, "Checksum verification cancelled");
            }

            let successful = checksum_results.iter().filter(|r| r.checksums_match).count();
            let failed =
                checksum_results.iter().filter(|r| !r.checksums_match && !r.interrupted).count();
            info!(
                total = checksum_results.len(),
                successful, failed, "Checksum verification completed"
            );

            progress.finish_checksum_phase();

            // idle_add_once runs unconditionally, results or not: a ThreadGuard
            // must be dropped on the thread that created it, and here we are on a
            // worker thread.
            glib::idle_add_once(move || {
                let parent_window = ui.into_inner();
                let interrupted = verified < expected;
                crate::operations::end(
                    id,
                    if interrupted {
                        crate::progress_dialog::OperationOutcome::Cancelled
                    } else {
                        crate::progress_dialog::OperationOutcome::Completed
                    },
                );
                if checksum_results.is_empty() {
                    return;
                }

                let sources: Vec<PathBuf> =
                    checksum_results.iter().map(|r| r.source_path.clone()).collect();
                // A whole title per case rather than a word swapped into a frame.
                let title = if interrupted {
                    tr!("Checksum verification was interrupted")
                } else {
                    tr!("Checksum verification result")
                };
                let all_match =
                    checksum_results.iter().all(|r| r.checksums_match && r.error_message.is_none());
                let show = move |parent_window: &ApplicationWindow| {
                    Self::show_checksum_results_dialog_impl(
                        Some(parent_window),
                        &title,
                        &checksum_results,
                        Some((&sources, &target_dir)),
                        interrupted.then_some(expected),
                    );
                };
                let Some(window) = AppWindow::reporting_window(&parent_window) else { return };
                match &window {
                    window if all_match && !interrupted => {
                        let count = successful;
                        let window_for_button = window.downgrade();
                        window.show_toast_with_button(
                            &tr!("Checksums match: {n} file" | "Checksums match: {n} files" % count),
                            &tr!("Show"),
                            move || {
                                if let Some(window) = window_for_button.upgrade() {
                                    show(window.upcast_ref());
                                }
                            },
                        );
                    }
                    window => show(window.upcast_ref()),
                }
            });
        });
    }

    // === The one implementation of the checksum results dialog ===

    /// `stopped`: the pass was stopped before the end, and how many files it had to verify.
    fn show_checksum_results_dialog_impl(
        parent_window: Option<&ApplicationWindow>,
        title: &str,
        checksum_results: &[ChecksumResult],
        copy_info: Option<(&[std::path::PathBuf], &Path)>,
        stopped: Option<usize>,
    ) {
        let mut builder =
            Window::builder().title(title).default_width(800).default_height(600).resizable(true);

        // Not modal: the operations go on behind it, and so may the user.
        if let Some(parent) = parent_window {
            builder = builder.transient_for(parent);
        }

        let dialog_window = builder.build();

        let main_box = crate::ui::content_box();
        main_box.set_spacing(16);

        let total_files = checksum_results.len();
        let successful_matches = checksum_results.iter().filter(|r| r.checksums_match).count();
        let failed_matches =
            checksum_results.iter().filter(|r| !r.checksums_match && !r.interrupted).count();
        let errors = checksum_results.iter().filter(|r| r.error_message.is_some()).count();
        let interrupted = checksum_results.iter().filter(|r| r.interrupted).count();
        let all_ok = failed_matches == 0 && errors == 0;

        // Heading
        let heading = match stopped {
            Some(expected) => {
                let checked = total_files - interrupted;
                tr!(
                    "Verification was interrupted: {n} file of {} checked"
                        | "Verification was interrupted: {n} files of {} checked" % checked,
                    expected
                )
            }
            None => tr!("Verification finished: {n} file copied"
                | "Verification finished: {n} files copied" % total_files),
        };
        Self::build_status_header(&main_box, all_ok, &heading);

        // Statistics
        Self::build_stats_frame(
            &main_box,
            total_files,
            successful_matches,
            failed_matches,
            errors,
            interrupted,
        );

        // What was copied
        if let Some((source_paths, target_dir)) = copy_info {
            let info_box = gtk::Box::new(gtk::Orientation::Vertical, 8);

            let target_label = gtk::Label::new(Some(&tr!(
                "Target directory: {}",
                crate::utils::format_path_for_display(target_dir)
            )));
            target_label.add_css_class("monospace");
            target_label.set_halign(gtk::Align::Start);
            target_label.set_wrap(true);
            target_label.set_selectable(true);

            let source_count_label =
                gtk::Label::new(Some(&tr!("Items copied: {}", source_paths.len())));
            source_count_label.set_halign(gtk::Align::Start);

            info_box.append(&target_label);
            info_box.append(&source_count_label);
            main_box.append(&crate::ui::framed(&tr!("Copy details"), &info_box));
        }

        // The per-file results (shown when something went wrong, or on a detailed view)
        if !checksum_results.is_empty() && (failed_matches > 0 || errors > 0 || copy_info.is_some())
        {
            Self::build_file_results_list(
                &main_box,
                checksum_results,
                failed_matches > 0 || errors > 0,
            );
        }

        Self::build_close_button(&main_box, &dialog_window, all_ok);

        dialog_window.set_child(Some(&main_box));
        crate::ui::close_on_escape(&dialog_window);
        dialog_window.present();
    }

    // === Helpers that build the dialog's UI ===

    fn build_status_header(main_box: &gtk::Box, success: bool, text: &str) {
        let result_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);

        let status_icon = gtk::Image::new();
        if success {
            status_icon.set_icon_name(Some("object-select-symbolic"));
            status_icon.add_css_class("success");
        } else {
            status_icon.set_icon_name(Some("dialog-error-symbolic"));
            status_icon.add_css_class("error");
        }
        status_icon.set_pixel_size(32);

        let result_label = gtk::Label::new(Some(text));
        result_label.add_css_class("heading");
        if !success {
            result_label.add_css_class("error");
        }

        result_box.append(&status_icon);
        result_box.append(&result_label);
        main_box.append(&result_box);
    }

    fn build_stats_frame(
        main_box: &gtk::Box,
        total_files: usize,
        successful: usize,
        failed: usize,
        errors: usize,
        interrupted: usize,
    ) {
        let stats_box = gtk::Box::new(gtk::Orientation::Vertical, 8);

        let mut stats_labels = vec![
            (tr!("Files in total: {}", total_files), false),
            (tr!("Verified successfully: {}", successful), false),
            (
                if failed > 0 {
                    tr!("Verification failures: {}", failed)
                } else {
                    tr!("Verification failures: none")
                },
                failed > 0,
            ),
            (
                if errors > 0 {
                    tr!("Technical errors: {}", errors)
                } else {
                    tr!("Technical errors: none")
                },
                errors > 0,
            ),
        ];
        // The file the pass was stopped in, read neither to the end nor wrongly.
        if interrupted > 0 {
            stats_labels.push((tr!("Stopped in the middle: {}", interrupted), false));
        }

        for (text, is_error) in &stats_labels {
            let label = gtk::Label::new(Some(text));
            label.set_halign(gtk::Align::Start);
            if *is_error {
                label.add_css_class("error");
            }
            stats_box.append(&label);
        }

        main_box.append(&crate::ui::framed(&tr!("Statistics"), &stats_box));
    }

    /// The files, a row each, the troublesome ones first — and alone, with `only_errors`.
    ///
    /// A `GtkListView`, so that a copy of thousands of files builds the rows on the screen
    /// and not thousands.
    fn build_file_results_list(main_box: &gtk::Box, results: &[ChecksumResult], only_errors: bool) {
        let mut shown: Vec<&ChecksumResult> =
            results.iter().filter(|result| !(only_errors && result.fine())).collect();
        shown.sort_by_key(|result| result.fine());
        let objects: Vec<glib::BoxedAnyObject> =
            shown.into_iter().cloned().map(glib::BoxedAnyObject::new).collect();
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        store.splice(0, 0, &objects);

        let factory = gtk::SignalListItemFactory::new();
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            item.set_activatable(false);
            item.set_selectable(false);
            let Some(object) = item.item().and_downcast::<glib::BoxedAnyObject>() else { return };
            item.set_child(Some(&Self::file_row(&object.borrow::<ChecksumResult>())));
        });
        factory.connect_unbind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            item.set_child(None::<&gtk::Widget>);
        });

        let view = gtk::ListView::builder()
            .model(&gtk::NoSelection::new(Some(store)))
            .factory(&factory)
            .show_separators(true)
            // Tab goes over one file's sums, and on to "Close": the arrows to the other files.
            .tab_behavior(gtk::ListTabBehavior::Item)
            .build();
        let scrolled = gtk::ScrolledWindow::builder()
            .child(&view)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .min_content_height(200)
            .build();

        let files_frame = gtk::Frame::new(Some(&tr!("Per-file verification details")));
        // The list is drawn to the frame's edges, its round corners with it.
        files_frame.set_overflow(gtk::Overflow::Hidden);
        files_frame.set_child(Some(&scrolled));
        main_box.append(&files_frame);
    }

    fn file_row(result: &ChecksumResult) -> gtk::Box {
        let file_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        file_box.set_margin_top(8);
        file_box.set_margin_bottom(8);
        file_box.set_margin_start(14);
        file_box.set_margin_end(14);

        let file_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);

        let file_status_icon = gtk::Image::new();
        if result.interrupted {
            file_status_icon.set_icon_name(Some("media-playback-pause-symbolic"));
        } else if result.fine() {
            file_status_icon.set_icon_name(Some("object-select-symbolic"));
        } else {
            file_status_icon.set_icon_name(Some("dialog-error-symbolic"));
        }
        file_status_icon.set_pixel_size(16);

        let file_name = result.source_path.file_name().unwrap_or_default().to_string_lossy();
        let file_name_label = gtk::Label::new(Some(&file_name));
        file_name_label.add_css_class("heading");
        file_name_label.set_halign(gtk::Align::Start);
        file_name_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);

        file_header.append(&file_status_icon);
        file_header.append(&file_name_label);
        file_box.append(&file_header);

        if result.interrupted {
            let stopped_label = gtk::Label::new(Some(&tr!("The verification was stopped")));
            stopped_label.add_css_class("dim-label");
            stopped_label.add_css_class("caption");
            stopped_label.set_halign(gtk::Align::Start);
            file_box.append(&stopped_label);
        } else if let Some(error_message) = &result.error_message {
            let error_label = gtk::Label::new(Some(error_message));
            error_label.add_css_class("error");
            error_label.set_halign(gtk::Align::Start);
            error_label.set_xalign(0.0);
            error_label.set_wrap(true);
            error_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            file_box.append(&error_label);
        } else if result.checksums_match {
            let success_label = gtk::Label::new(Some(&tr!("\u{2713} The checksums match")));
            success_label.add_css_class("success");
            success_label.add_css_class("caption");
            success_label.set_halign(gtk::Align::Start);
            file_box.append(&success_label);
        }

        if let (Some(source_cs), Some(target_cs)) =
            (&result.source_checksum, &result.target_checksum)
        {
            let checksum_box = gtk::Box::new(gtk::Orientation::Vertical, 4);

            Self::build_checksum_label(&checksum_box, &tr!("Source:"), source_cs, None);
            Self::build_checksum_label(
                &checksum_box,
                &tr!("Target:"),
                target_cs,
                Some(result.checksums_match),
            );

            file_box.append(&checksum_box);
        }

        file_box
    }

    fn build_checksum_label(
        container: &gtk::Box,
        title: &str,
        checksum: &str,
        match_status: Option<bool>,
    ) {
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let title_label = gtk::Label::new(Some(title));
        title_label.set_halign(gtk::Align::Start);

        let checksum_label = gtk::Label::new(Some(checksum));
        checksum_label.add_css_class("monospace");
        checksum_label.add_css_class("caption");
        checksum_label.set_halign(gtk::Align::Start);
        checksum_label.set_selectable(true);

        if let Some(matches) = match_status {
            if matches {
                checksum_label.add_css_class("success");
            } else {
                checksum_label.add_css_class("error");
            }
        }

        vbox.append(&title_label);
        vbox.append(&checksum_label);
        container.append(&vbox);
    }

    fn build_close_button(main_box: &gtk::Box, dialog_window: &Window, success: bool) {
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);

        let close_button = gtk::Button::with_label(&tr!("Close"));
        if success {
            close_button.add_css_class("suggested-action");
        } else {
            close_button.add_css_class("destructive-action");
        }
        close_button.set_size_request(120, -1);

        let dialog_window_clone = dialog_window.clone();
        close_button.connect_clicked(move |_| {
            dialog_window_clone.close();
        });

        button_box.append(&close_button);
        main_box.append(&button_box);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::prelude::CancellableExt;

    /// Both copies read whole, counted into the pass's counter; called off, the file in
    /// flight is said as stopped, not as a failure.
    #[test]
    fn a_file_is_verified_unless_the_pass_is_called_off() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, target) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::write(&source, b"the same").unwrap();
        std::fs::write(&target, b"the same").unwrap();

        let progress = crate::progress_dialog::MultiFileProgressReporter::new();
        let result = verify_file_checksum(&source, &target, &progress, &mut None);
        assert!(result.checksums_match && !result.interrupted, "{result:?}");
        assert_eq!(progress.checksum_done.load(std::sync::atomic::Ordering::Relaxed), 16);

        let progress = crate::progress_dialog::MultiFileProgressReporter::new();
        progress.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        progress.cancellable.cancel();
        let result = verify_file_checksum(&source, &target, &progress, &mut None);
        assert!(result.interrupted && !result.checksums_match, "{result:?}");
        assert!(result.error_message.is_none());
    }
}
