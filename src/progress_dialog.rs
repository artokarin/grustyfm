use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, Button, Label, Orientation,
    ProgressBar, Window, ScrolledWindow, Frame
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::collections::HashMap;
use tr::tr;

pub struct ProgressDialog {
    window: Window,
    progress_bar: ProgressBar,
    status_label: Label,
    cancel_button: Button,
    cancelled: Arc<AtomicBool>,
    total_bytes: Arc<AtomicU64>,
    copied_bytes: Arc<AtomicU64>,
    /// The size of the operation has been worked out.
    ///
    /// Without this flag `total == 0` means both "not counted yet" and "nothing to
    /// copy" at once — on an empty file the dialog stayed in "Preparing..." forever
    /// and the button never turned into "Close".
    total_known: Arc<AtomicBool>,
}

impl ProgressDialog {
    pub fn new(parent_window: &ApplicationWindow, title: &str, file_name: &str) -> Self {
        let window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(title)
            .default_width(500)
            .default_height(150)
            .resizable(false)
            .build();

        // The main container
        let main_box = Box::new(Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Title
        let title_label = Label::new(Some(&tr!("Copying: {}", file_name)));
        title_label.add_css_class("heading");
        title_label.set_halign(gtk::Align::Start);
        main_box.append(&title_label);

        // Progress bar
        let progress_bar = ProgressBar::new();
        progress_bar.set_hexpand(true);
        progress_bar.set_show_text(true);
        main_box.append(&progress_bar);

        // Status
        let status_label = Label::new(Some(&tr!("Preparing...")));
        status_label.set_halign(gtk::Align::Start);
        status_label.add_css_class("caption");
        main_box.append(&status_label);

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
        let total_known = Arc::new(AtomicBool::new(false));

        // What the cancel button does
        let cancelled_for_button = cancelled.clone();
        cancel_button.connect_clicked(move |_| {
            cancelled_for_button.store(true, Ordering::Relaxed);
        });

        Self {
            window,
            progress_bar,
            status_label,
            cancel_button,
            cancelled,
            total_bytes,
            copied_bytes,
            total_known,
        }
    }

    pub fn show(&self) {
        self.window.present();
        self.start_progress_updates();
    }

    // Starts the periodic progress updates
    fn start_progress_updates(&self) {
        let progress_bar = self.progress_bar.clone();
        let status_label = self.status_label.clone();
        let total_bytes = self.total_bytes.clone();
        let copied_bytes = self.copied_bytes.clone();
        let total_known = self.total_known.clone();
        let cancel_button = self.cancel_button.clone();
        let window = self.window.clone();

        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            // The size is not known yet — that flag is the only thing telling
            // "nothing to copy" apart from "not started yet"
            if !total_known.load(Ordering::Relaxed) {
                status_label.set_text(&tr!("Preparing..."));
                return glib::ControlFlow::Continue;
            }

            let total = total_bytes.load(Ordering::Relaxed);
            let copied = copied_bytes.load(Ordering::Relaxed);

            // An empty file: there is nothing to divide by, but the work is done
            let fraction = if total > 0 { (copied as f64) / (total as f64) } else { 1.0 };
            progress_bar.set_fraction(fraction);
            progress_bar.set_text(Some(&format!("{}%", (fraction * 100.0) as u32)));

            let copied_formatted = crate::utils::format_file_size(copied);
            let total_formatted = crate::utils::format_file_size(total);
            status_label.set_text(&tr!("Copied: {} of {}", copied_formatted, total_formatted));

            if copied >= total {
                progress_bar.set_fraction(1.0);
                progress_bar.set_text(Some("100%"));
                status_label.set_text(&tr!("Copying finished"));
                cancel_button.set_label(&tr!("Close"));
                cancel_button.remove_css_class("destructive-action");
                cancel_button.add_css_class("suggested-action");

                // Close the dialog by itself after 1.5 seconds
                let window_to_close = window.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                    window_to_close.close();
                });

                return glib::ControlFlow::Break;
            }

            glib::ControlFlow::Continue
        });
    }

    // Builds a ProgressReporter tied to this dialog
    pub fn get_reporter(&self) -> ProgressReporter {
        ProgressReporter {
            cancelled: self.cancelled.clone(),
            total_bytes: self.total_bytes.clone(),
            copied_bytes: self.copied_bytes.clone(),
            total_known: self.total_known.clone(),
        }
    }
}

// Carries progress across threads
#[derive(Clone)]
pub struct ProgressReporter {
    pub cancelled: Arc<AtomicBool>,
    pub total_bytes: Arc<AtomicU64>,
    pub copied_bytes: Arc<AtomicU64>,
    pub total_known: Arc<AtomicBool>,
}

impl ProgressReporter {
    pub fn set_total(&self, total: u64) {
        self.total_bytes.store(total, Ordering::Relaxed);
        self.total_known.store(true, Ordering::Relaxed);
    }

    pub fn add_copied(&self, bytes: u64) {
        self.copied_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn get_copied(&self) -> u64 {
        self.copied_bytes.load(Ordering::Relaxed)
    }
}

// The dialog for copying several files, with a progress bar for each
pub struct MultiFileProgressDialog {
    window: Window,
    overall_progress_bar: ProgressBar,
    overall_status_label: Label,
    cancel_button: Button,
    cancelled: Arc<AtomicBool>,
    total_bytes: Arc<AtomicU64>,
    copied_bytes: Arc<AtomicU64>,
    file_progress_bars: HashMap<String, (ProgressBar, Label, Arc<AtomicU64>, Arc<AtomicU64>)>,
    current_file: Arc<std::sync::Mutex<Option<String>>>,
    completed_files: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    // The checksum-phase state is kept here rather than created in get_reporter:
    // otherwise every reporter had its own, and what the verifying thread set never
    // reached the dialog at all.
    checksum_phase: Arc<AtomicBool>,
    checksum_current_file: Arc<std::sync::Mutex<Option<String>>>,
    /// The operation is over — the "Cancel" button has become "Close".
    finished: Arc<AtomicBool>,
    /// The total size is known (see the field of the same name on ProgressDialog).
    total_known: Arc<AtomicBool>,
}

impl MultiFileProgressDialog {
    pub fn new(parent_window: &ApplicationWindow, title: &str, file_names: &[String]) -> Self {
        let window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(title)
            .default_width(600)
            .default_height(std::cmp::min(400 + file_names.len() * 60, 700) as i32)
            .resizable(false)
            .build();

        // The main container
        let main_box = Box::new(Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // Title
        let title_label = Label::new(Some(&tr!("Copying files ({n} file)" | "Copying files ({n} files)" % file_names.len())));
        title_label.add_css_class("heading");
        title_label.set_halign(gtk::Align::Start);
        main_box.append(&title_label);

        // The overall progress bar
        let overall_frame = Frame::new(Some(&tr!("Overall progress")));
        let overall_box = Box::new(Orientation::Vertical, 8);
        overall_box.set_margin_top(12);
        overall_box.set_margin_bottom(12);
        overall_box.set_margin_start(16);
        overall_box.set_margin_end(16);

        let overall_progress_bar = ProgressBar::new();
        overall_progress_bar.set_hexpand(true);
        overall_progress_bar.set_show_text(true);
        overall_box.append(&overall_progress_bar);

        let overall_status_label = Label::new(Some(&tr!("Preparing...")));
        overall_status_label.set_halign(gtk::Align::Start);
        overall_status_label.add_css_class("caption");
        overall_box.append(&overall_status_label);

        overall_frame.set_child(Some(&overall_box));
        main_box.append(&overall_frame);

        // The container for the individual files
        let files_frame = Frame::new(Some(&tr!("Per-file progress")));
        let scrolled = ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_max_content_height(200);
        scrolled.set_vexpand(true);

        let files_container = Box::new(Orientation::Vertical, 8);
        files_container.set_margin_top(12);
        files_container.set_margin_bottom(12);
        files_container.set_margin_start(16);
        files_container.set_margin_end(16);

        let mut file_progress_bars = HashMap::new();

        // A progress bar per file
        for file_name in file_names {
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

            files_container.append(&file_box);

            // Keep the progress bar and this file's atomics together
            let file_copied = Arc::new(AtomicU64::new(0));
            let file_total = Arc::new(AtomicU64::new(0));
            file_progress_bars.insert(
                file_name.clone(),
                (file_progress, file_status, file_copied, file_total),
            );
        }

        scrolled.set_child(Some(&files_container));
        files_frame.set_child(Some(&scrolled));
        main_box.append(&files_frame);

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
        let current_file = Arc::new(std::sync::Mutex::new(None));
        let completed_files = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));

        let checksum_phase = Arc::new(AtomicBool::new(false));
        let checksum_current_file = Arc::new(std::sync::Mutex::new(None));
        let finished = Arc::new(AtomicBool::new(false));
        let total_known = Arc::new(AtomicBool::new(false));

        // What the button does. Once the work is over the very same button reads
        // "Close" — it used to only ever set the cancellation flag, which is why the
        // window never closed.
        let cancelled_for_button = cancelled.clone();
        let finished_for_button = finished.clone();
        let window_for_button = window.clone();
        cancel_button.connect_clicked(move |_| {
            if finished_for_button.load(Ordering::Relaxed) {
                window_for_button.close();
            } else {
                cancelled_for_button.store(true, Ordering::Relaxed);
            }
        });

        Self {
            window,
            overall_progress_bar,
            overall_status_label,
            cancel_button,
            cancelled,
            total_bytes,
            copied_bytes,
            file_progress_bars,
            current_file,
            completed_files,
            checksum_phase,
            checksum_current_file,
            finished,
            total_known,
        }
    }

    /// The dialog's window, so the caller can close it when the work is done.
    pub fn window(&self) -> Window {
        self.window.clone()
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
        
        // Clone the HashMap for the closure
        let mut file_progress_data = HashMap::new();
        for (file_name, (progress_bar, status_label, file_copied, file_total)) in &self.file_progress_bars {
            file_progress_data.insert(
                file_name.clone(),
                (progress_bar.clone(), status_label.clone(), file_copied.clone(), file_total.clone()),
            );
        }
        
        let reporter = self.get_reporter();
        let finished = self.finished.clone();
        let total_known = self.total_known.clone();
        let window = self.window.clone();

        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            // The window is gone — nothing left to update, and the timer would live forever
            if !window.is_visible() {
                return glib::ControlFlow::Break;
            }

            let total = total_bytes.load(Ordering::Relaxed);
            let copied = copied_bytes.load(Ordering::Relaxed);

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

                let copied_formatted = crate::utils::format_file_size(copied);
                let total_formatted = crate::utils::format_file_size(total);
                overall_status_label.set_text(&tr!("Copied: {} of {}", copied_formatted, total_formatted));

                // Copying has finished
                if copied >= total {
                    overall_progress_bar.set_fraction(1.0);
                    overall_progress_bar.set_text(Some("100%"));
                    
                    // Are we in the checksum-verification phase?
                    if reporter.is_in_checksum_phase() {
                        // Checksumming cannot be interrupted, and it is too early to close
                        overall_status_label.set_text(&tr!("Verifying checksums..."));
                        finished.store(false, Ordering::Relaxed);
                        cancel_button.set_sensitive(false);
                    } else {
                        overall_status_label.set_text(&tr!("Copying finished"));
                        finished.store(true, Ordering::Relaxed);
                        cancel_button.set_sensitive(true);
                        cancel_button.set_label(&tr!("Close"));
                        cancel_button.remove_css_class("destructive-action");
                        cancel_button.add_css_class("suggested-action");
                    }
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
            for (file_name, (progress_bar, status_label, file_copied, file_total)) in &file_progress_data {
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
            file_progress: self.file_progress_bars.iter().map(|(name, (_, _, copied, total))| {
                (name.clone(), (copied.clone(), total.clone()))
            }).collect(),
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
    pub current_file: Arc<std::sync::Mutex<Option<String>>>, // the file being copied
    pub completed_files: Arc<std::sync::Mutex<std::collections::HashSet<String>>>, // the files already done
    pub checksum_phase: Arc<AtomicBool>, // are we in the checksum phase
    pub checksum_current_file: Arc<std::sync::Mutex<Option<String>>>, // the file being checksummed
    pub total_known: Arc<AtomicBool>, // the total size has been worked out
}

impl MultiFileProgressReporter {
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