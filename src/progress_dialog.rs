use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, Button, Label, Orientation,
    ProgressBar, Window, ScrolledWindow
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::collections::HashMap;
use tr::tr;

/// How an operation ended.
///
/// The dialog used to work this out for itself, by watching for `copied >= total`. That
/// is a guess, and it is wrong in both directions: a cancelled or failed operation never
/// reaches the total, so the window stayed open for ever with a button that only ever
/// re-set an irrelevant cancellation flag, and the timer behind it kept running for the
/// life of the process. The operation now says outright how it ended.
#[derive(Debug, Clone)]
pub enum OperationOutcome {
    Completed,
    Cancelled,
    Failed(String),
}

/// Closes the progress window on the application's behalf.
///
/// The window's own close request is a *cancellation* — that is what makes the X button
/// mean what the Cancel button means. So the code paths that simply want the window gone
/// have to say that it is they who are asking, which is what the flag is for. Two of them
/// exist: a move that succeeded goes straight on to the next file, and the checksum pass
/// swaps the progress window for its own results window.
///
/// A handle rather than a method on the dialog because both callers reach this point from
/// a worker thread, through a `ThreadGuard`, and the dialog itself is not theirs to hold.
#[derive(Clone)]
pub struct ProgressCloser {
    window: Window,
    closing: Arc<AtomicBool>,
}

impl ProgressCloser {
    pub fn close(&self) {
        self.closing.store(true, Ordering::Relaxed);
        self.window.close();
    }
}

// The dialog for copying several files, with a progress bar for each
pub struct MultiFileProgressDialog {
    window: Window,
    title_label: Label,
    files_container: Box,
    overall_progress_bar: ProgressBar,
    overall_status_label: Label,
    cancel_button: Button,
    cancelled: Arc<AtomicBool>,
    total_bytes: Arc<AtomicU64>,
    copied_bytes: Arc<AtomicU64>,
    /// The per-file widgets and counters.
    ///
    /// Filled in by [`Self::set_files`] rather than at construction: the list of files
    /// is only known once the source tree has been walked, and that walk belongs on a
    /// worker thread.
    ///
    /// `Rc<RefCell<_>>` because the refresh timer has to see rows that appear after it
    /// started, and a mutex is out of the question — these are GTK widgets, which are
    /// not `Send`. Both ends live on the main thread; the timer closure is the only
    /// other holder, and it is dropped when the timer breaks.
    #[allow(clippy::type_complexity)]
    file_progress_bars: Rc<RefCell<HashMap<String, (ProgressBar, Label, Arc<AtomicU64>, Arc<AtomicU64>)>>>,
    current_file: Arc<Mutex<Option<String>>>,
    completed_files: Arc<Mutex<std::collections::HashSet<String>>>,
    // The checksum-phase state is kept here rather than created in get_reporter:
    // otherwise every reporter had its own, and what the verifying thread set never
    // reached the dialog at all.
    checksum_phase: Arc<AtomicBool>,
    checksum_current_file: Arc<Mutex<Option<String>>>,
    /// How the operation ended, once it has. `None` while it is still running.
    outcome: Arc<Mutex<Option<OperationOutcome>>>,
    /// The total size is known, so a zero total means "nothing to copy" rather than
    /// "not counted yet".
    total_known: Arc<AtomicBool>,
    /// Set by [`ProgressCloser`] so the close request can tell the application asking
    /// for the window to go from the user asking for the operation to stop.
    closing: Arc<AtomicBool>,
}

impl MultiFileProgressDialog {
    pub fn new(parent_window: &ApplicationWindow, title: &str) -> Self {
        let window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(title)
            .default_width(600)
            .default_height(500)
            .resizable(false)
            .build();

        // The main container
        let main_box = crate::ui::content_box();
        main_box.set_spacing(16);

        // Title. The count is unknown until the tree has been walked, so it starts as
        // the preparation notice and is rewritten by set_files.
        let title_label = Label::new(Some(&tr!("Preparing...")));
        title_label.add_css_class("heading");
        title_label.set_halign(gtk::Align::Start);
        main_box.append(&title_label);

        // The overall progress bar
        let overall_box = Box::new(Orientation::Vertical, 8);

        let overall_progress_bar = ProgressBar::new();
        overall_progress_bar.set_hexpand(true);
        overall_progress_bar.set_show_text(true);
        overall_box.append(&overall_progress_bar);

        let overall_status_label = Label::new(Some(&tr!("Preparing...")));
        overall_status_label.set_halign(gtk::Align::Start);
        overall_status_label.add_css_class("caption");
        overall_box.append(&overall_status_label);

        main_box.append(&crate::ui::framed(&tr!("Overall progress"), &overall_box));

        // The container for the individual files
        let scrolled = ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_max_content_height(200);
        scrolled.set_vexpand(true);

        let files_container = Box::new(Orientation::Vertical, 8);

        scrolled.set_child(Some(&files_container));
        main_box.append(&crate::ui::framed(&tr!("Per-file progress"), &scrolled));

        // The cancel button
        let button_box = Box::new(Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);

        // A context of its own: this button interrupts an operation already under way,
        // which many languages word differently from the "Cancel" that dismisses a dialog.
        let cancel_button = Button::with_label(&tr!("interrupts a running operation" => "Cancel"));
        cancel_button.add_css_class("destructive-action");
        cancel_button.set_size_request(120, -1);
        button_box.append(&cancel_button);
        main_box.append(&button_box);

        window.set_child(Some(&main_box));

        let cancelled = Arc::new(AtomicBool::new(false));
        let total_bytes = Arc::new(AtomicU64::new(0));
        let copied_bytes = Arc::new(AtomicU64::new(0));
        let current_file = Arc::new(Mutex::new(None));
        let completed_files = Arc::new(Mutex::new(std::collections::HashSet::new()));

        let checksum_phase = Arc::new(AtomicBool::new(false));
        let checksum_current_file = Arc::new(Mutex::new(None));
        let outcome = Arc::new(Mutex::new(None));
        let total_known = Arc::new(AtomicBool::new(false));
        let closing = Arc::new(AtomicBool::new(false));

        // What the button does. Once the operation has ended — however it ended — the
        // very same button reads "Close" and closes the window.
        let cancelled_for_button = cancelled.clone();
        let outcome_for_button = outcome.clone();
        let window_for_button = window.clone();
        cancel_button.connect_clicked(move |_| {
            let ended = outcome_for_button.lock().is_ok_and(|o| o.is_some());
            if ended {
                window_for_button.close();
            } else {
                cancelled_for_button.store(true, Ordering::Relaxed);
            }
        });

        // Closing the window means exactly what pressing Cancel means, and it has to.
        // The flag used to be set by the button and by nothing else, so the X left the
        // copy running invisibly: no progress, no way to stop it, and a `finish()` at the
        // end against a window nobody could see any more.
        //
        // While the operation is still going the window stays up and refuses to close, so
        // the cancellation is something the user can watch happen: the timer writes
        // "Cancelled" and turns the button into "Close", which is what finally lets the
        // window go.
        let cancelled_on_close = cancelled.clone();
        let outcome_on_close = outcome.clone();
        let closing_on_close = closing.clone();
        window.connect_close_request(move |_| {
            // The application closing its own window, rather than the user closing it.
            if closing_on_close.load(Ordering::Relaxed)
                || outcome_on_close.lock().is_ok_and(|o| o.is_some())
            {
                return gtk::glib::Propagation::Proceed;
            }
            cancelled_on_close.store(true, Ordering::Relaxed);
            gtk::glib::Propagation::Stop
        });

        Self {
            window,
            title_label,
            files_container,
            overall_progress_bar,
            overall_status_label,
            cancel_button,
            cancelled,
            total_bytes,
            copied_bytes,
            file_progress_bars: Rc::new(RefCell::new(HashMap::new())),
            current_file,
            completed_files,
            checksum_phase,
            checksum_current_file,
            outcome,
            total_known,
            closing,
        }
    }

    /// The dialog's window, so the caller can close it when the work is done.
    /// A handle that closes this window on the application's behalf.
    ///
    /// Not the window itself: closing that directly now reads as the user cancelling.
    pub fn closer(&self) -> ProgressCloser {
        ProgressCloser {
            window: self.window.clone(),
            closing: self.closing.clone(),
        }
    }

    /// Builds a row per file, once the operation knows what it is going to copy.
    ///
    /// Must run on the main thread and before [`Self::get_reporter`]: the reporter takes
    /// a snapshot of these counters.
    pub fn set_files(&self, file_names: &[String]) {
        let mut bars = self.file_progress_bars.borrow_mut();

        self.title_label.set_text(
            &tr!("Copying files ({n} file)" | "Copying files ({n} files)" % file_names.len()),
        );

        for file_name in file_names {
            if bars.contains_key(file_name) {
                continue;
            }

            let file_box = Box::new(Orientation::Vertical, 4);

            let file_label = Label::new(Some(file_name));
            file_label.add_css_class("heading");
            file_label.set_halign(gtk::Align::Start);
            file_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            file_box.append(&file_label);

            let file_progress = ProgressBar::new();
            file_progress.set_hexpand(true);
            file_progress.set_show_text(true);
            file_progress.set_fraction(0.0);
            file_progress.set_text(Some("0%"));
            file_box.append(&file_progress);

            let file_status = Label::new(Some(&tr!("Waiting...")));
            file_status.set_halign(gtk::Align::Start);
            file_status.add_css_class("caption");
            file_box.append(&file_status);

            self.files_container.append(&file_box);

            bars.insert(
                file_name.clone(),
                (
                    file_progress,
                    file_status,
                    Arc::new(AtomicU64::new(0)),
                    Arc::new(AtomicU64::new(0)),
                ),
            );
        }
    }

    /// Records how the operation ended. The timer picks this up and settles the window.
    pub fn finish(&self, outcome: OperationOutcome) {
        if let Ok(mut slot) = self.outcome.lock() {
            *slot = Some(outcome);
        }
    }

    pub fn show(&self) {
        self.window.present();
        self.start_progress_updates();
    }

    fn start_progress_updates(&self) {
        let overall_progress_bar = self.overall_progress_bar.clone();
        let overall_status_label = self.overall_status_label.clone();
        let total_bytes = self.total_bytes.clone();
        let copied_bytes = self.copied_bytes.clone();
        let cancel_button = self.cancel_button.clone();
        let current_file = self.current_file.clone();
        let completed_files = self.completed_files.clone();
        let outcome = self.outcome.clone();

        // Shared with the dialog itself, so rows added by set_files after the timer
        // started are picked up on the next tick.
        let file_progress_bars = Rc::clone(&self.file_progress_bars);

        let reporter = self.get_reporter();
        let total_known = self.total_known.clone();
        let window = self.window.clone();

        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            // The window is gone — nothing left to update, and the timer would live forever
            if !window.is_visible() {
                return glib::ControlFlow::Break;
            }

            let total = total_bytes.load(Ordering::Relaxed);
            let copied = copied_bytes.load(Ordering::Relaxed);

            // The operation has ended and said how. This is the only thing that stops
            // the timer while the window is still up.
            let ended = outcome.lock().ok().and_then(|o| o.clone());
            if let Some(ended) = ended {
                match ended {
                    OperationOutcome::Completed => {
                        overall_progress_bar.set_fraction(1.0);
                        overall_progress_bar.set_text(Some("100%"));
                        overall_status_label.set_text(&tr!("Copying finished"));
                        overall_status_label.remove_css_class("error");
                    }
                    OperationOutcome::Cancelled => {
                        overall_status_label.set_text(&tr!("Cancelled. Not everything was copied."));
                        overall_status_label.remove_css_class("error");
                    }
                    OperationOutcome::Failed(message) => {
                        overall_status_label.set_text(&tr!("Error: {}", message));
                        overall_status_label.add_css_class("error");
                    }
                }

                cancel_button.set_sensitive(true);
                cancel_button.set_label(&tr!("Close"));
                cancel_button.remove_css_class("destructive-action");
                cancel_button.add_css_class("suggested-action");
                return glib::ControlFlow::Break;
            }

            // The overall progress. Until the size is known, zero means "unknown"
            // rather than "nothing to copy"
            if !total_known.load(Ordering::Relaxed) {
                overall_status_label.set_text(&tr!("Preparing..."));
            } else {
                // An empty set: nothing to divide by, but the work is done
                let fraction = if total > 0 { (copied as f64) / (total as f64) } else { 1.0 };
                overall_progress_bar.set_fraction(fraction);

                let percentage = (fraction * 100.0) as u32;
                overall_progress_bar.set_text(Some(&format!("{}%", percentage)));

                if reporter.is_in_checksum_phase() {
                    // Checksumming cannot be interrupted, and it is too early to close
                    overall_status_label.set_text(&tr!("Verifying checksums..."));
                    cancel_button.set_sensitive(false);
                } else {
                    let copied_formatted = crate::utils::format_file_size(copied);
                    let total_formatted = crate::utils::format_file_size(total);
                    overall_status_label.set_text(&tr!("Copied: {} of {}", copied_formatted, total_formatted));
                }
            }

            // The current file and the finished ones, as the dialog sees them
            let current_file = if let Ok(current) = current_file.lock() {
                current.clone()
            } else {
                None
            };

            let completed_files = if let Ok(completed) = completed_files.lock() {
                completed.clone()
            } else {
                std::collections::HashSet::new()
            };

            // The file currently being checksummed
            let checksum_current_file = if let Ok(current) = reporter.checksum_current_file.lock() {
                current.clone()
            } else {
                None
            };

            // Update the individual progress bars
            for (file_name, (progress_bar, status_label, file_copied, file_total)) in
                file_progress_bars.borrow().iter()
            {
                let file_total_bytes = file_total.load(Ordering::Relaxed);
                let file_copied_bytes = file_copied.load(Ordering::Relaxed);

                let is_completed = completed_files.contains(file_name);
                let is_current = current_file.as_ref() == Some(file_name);
                let is_checksum_current = checksum_current_file.as_ref() == Some(file_name);

                if is_checksum_current && reporter.is_in_checksum_phase() {
                    // The file being checksummed right now
                    progress_bar.set_visible(false);
                    status_label.set_text(&tr!("\u{1F50D} Verifying the checksum..."));
                } else if is_completed {
                    // Finished file: hide its progress bar
                    progress_bar.set_visible(false);
                    status_label.set_text(&tr!("\u{2713} Done"));
                } else if is_current {
                    // The file being copied right now: show its progress bar
                    progress_bar.set_visible(true);

                    if file_total_bytes > 0 {
                        let fraction = (file_copied_bytes as f64) / (file_total_bytes as f64);
                        progress_bar.set_fraction(fraction);

                        let percentage = (fraction * 100.0) as u32;
                        progress_bar.set_text(Some(&format!("{}%", percentage)));

                        if file_copied_bytes > 0 {
                            let copied_formatted = crate::utils::format_file_size(file_copied_bytes);
                            let total_formatted = crate::utils::format_file_size(file_total_bytes);
                            status_label.set_text(&tr!("Copying... {} of {}", copied_formatted, total_formatted));
                        } else {
                            status_label.set_text(&tr!("Copying is starting..."));
                        }
                    } else {
                        status_label.set_text(&tr!("Copying..."));
                    }
                } else {
                    // Not started yet: hide its progress bar
                    progress_bar.set_visible(false);
                    status_label.set_text(&tr!("Waiting..."));
                }
            }

            glib::ControlFlow::Continue
        });
    }

    pub fn get_reporter(&self) -> MultiFileProgressReporter {
        MultiFileProgressReporter {
            cancelled: self.cancelled.clone(),
            total_bytes: self.total_bytes.clone(),
            copied_bytes: self.copied_bytes.clone(),
            file_progress: self
                .file_progress_bars
                .borrow()
                .iter()
                .map(|(name, (_, _, copied, total))| {
                    (name.clone(), (copied.clone(), total.clone()))
                })
                .collect(),
            current_file: self.current_file.clone(),
            completed_files: self.completed_files.clone(),
            checksum_phase: self.checksum_phase.clone(),
            checksum_current_file: self.checksum_current_file.clone(),
            total_known: self.total_known.clone(),
        }
    }
}

// The reporter for several files
#[derive(Clone)]
pub struct MultiFileProgressReporter {
    pub cancelled: Arc<AtomicBool>,
    pub total_bytes: Arc<AtomicU64>,
    pub copied_bytes: Arc<AtomicU64>,
    pub file_progress: HashMap<String, (Arc<AtomicU64>, Arc<AtomicU64>)>, // (copied, total) per file
    pub current_file: Arc<Mutex<Option<String>>>, // the file being copied
    pub completed_files: Arc<Mutex<std::collections::HashSet<String>>>, // the files already done
    pub checksum_phase: Arc<AtomicBool>, // are we in the checksum phase
    pub checksum_current_file: Arc<Mutex<Option<String>>>, // the file being checksummed
    pub total_known: Arc<AtomicBool>, // the total size has been worked out
}

impl MultiFileProgressReporter {
    /// A reporter with no dialog behind it.
    ///
    /// The copy engine talks to this type and nothing else, and every field here is
    /// plain `std` — no GTK — so the whole engine can be driven from an ordinary unit
    /// test. Progress simply goes into counters nobody reads.
    #[cfg(test)]
    pub fn detached() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            total_bytes: Arc::new(AtomicU64::new(0)),
            copied_bytes: Arc::new(AtomicU64::new(0)),
            file_progress: HashMap::new(),
            current_file: Arc::new(Mutex::new(None)),
            completed_files: Arc::new(Mutex::new(std::collections::HashSet::new())),
            checksum_phase: Arc::new(AtomicBool::new(false)),
            checksum_current_file: Arc::new(Mutex::new(None)),
            total_known: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A reporter that reports cancellation from the very first check.
    #[cfg(test)]
    pub fn detached_cancelled() -> Self {
        let reporter = Self::detached();
        reporter.cancelled.store(true, Ordering::Relaxed);
        reporter
    }

    pub fn set_total(&self, total: u64) {
        self.total_bytes.store(total, Ordering::Relaxed);
        self.total_known.store(true, Ordering::Relaxed);
    }

    pub fn set_file_total(&self, file_name: &str, total: u64) {
        if let Some((_, file_total)) = self.file_progress.get(file_name) {
            file_total.store(total, Ordering::Relaxed);
        }
    }

    pub fn add_file_copied(&self, file_name: &str, bytes: u64) {
        if let Some((file_copied, _)) = self.file_progress.get(file_name) {
            file_copied.fetch_add(bytes, Ordering::Relaxed);
        }
        self.copied_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn get_copied(&self) -> u64 {
        self.copied_bytes.load(Ordering::Relaxed)
    }

    pub fn set_current_file(&self, file_name: &str) {
        if let Ok(mut current) = self.current_file.lock() {
            *current = Some(file_name.to_string());
        }
        // Reset this file's progress as its copy begins
        if let Some((file_copied, _)) = self.file_progress.get(file_name) {
            file_copied.store(0, Ordering::Relaxed);
        }
    }

    pub fn complete_current_file(&self) {
        if let Ok(mut current) = self.current_file.lock() {
            if let Some(file_name) = current.take() {
                if let Ok(mut completed) = self.completed_files.lock() {
                    completed.insert(file_name);
                }
            }
        }
    }

    // The checksum-phase methods
    pub fn start_checksum_phase(&self) {
        self.checksum_phase.store(true, Ordering::Relaxed);
    }

    /// Checksumming is over — the dialog goes back to showing "Copying finished".
    pub fn finish_checksum_phase(&self) {
        self.checksum_phase.store(false, Ordering::Relaxed);
    }

    pub fn set_checksum_current_file(&self, file_name: &str) {
        if let Ok(mut current) = self.checksum_current_file.lock() {
            *current = Some(file_name.to_string());
        }
    }

    pub fn complete_checksum_file(&self) {
        if let Ok(mut current) = self.checksum_current_file.lock() {
            *current = None;
        }
    }

    pub fn is_in_checksum_phase(&self) -> bool {
        self.checksum_phase.load(Ordering::Relaxed)
    }
}
