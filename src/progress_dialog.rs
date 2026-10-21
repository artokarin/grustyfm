// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;
use gio::prelude::CancellableExt;
use gtk::{
    ApplicationWindow, Box, Button, Label, Orientation,
    ProgressBar, Window
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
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

/// How long a paused worker sleeps before it looks at the cancellation flag again.
///
/// Cancelling does not go through the gate — it is a plain flag, set from three places —
/// so a paused worker has to notice it by itself. A tenth of a second is below what a
/// person pressing Cancel can tell apart from "at once".
const PAUSE_POLL: Duration = Duration::from_millis(100);

/// Holds a worker still while the user has the operation paused.
///
/// The worker is parked on a condition variable rather than spinning, and it parks only
/// at the points where it already asks whether it has been cancelled: between blocks of a
/// file, between files, between checksums. So a pause lands within one 1 MB block, and
/// nothing is ever left half-written by it — the file in flight simply waits, still
/// written aside, for the rename that ends it.
///
/// A paused operation keeps its thread of the shared pool, as a running one does. That
/// is safe only because the progress window is modal: a second operation cannot be
/// started while one is paused, so at most one worker is ever held this way.
#[derive(Default)]
pub struct PauseGate {
    paused: Mutex<bool>,
    resumed: Condvar,
}

impl PauseGate {
    pub fn set_paused(&self, paused: bool) {
        if let Ok(mut state) = self.paused.lock() {
            *state = paused;
        }
        if !paused {
            self.resumed.notify_all();
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.lock().map(|state| *state).unwrap_or(false)
    }

    /// Returns once the gate is open, or as soon as `stop` says to give up waiting.
    fn wait(&self, stop: impl Fn() -> bool) {
        let Ok(mut state) = self.paused.lock() else { return };
        while *state && !stop() {
            state = match self.resumed.wait_timeout(state, PAUSE_POLL) {
                Ok((state, _)) => state,
                Err(_) => return,
            };
        }
    }
}

/// A blocking call the copy is sitting in.
///
/// The speed alone cannot tell "slow" from "stuck": a copy that waits thirty seconds in
/// one `fsync` shows the same falling number as one crawling along, and at the end of a
/// file it shows nothing at all — every byte is "written", the bar reads 100%, and the
/// window looks hung. So the engine says which call it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// Reading the source: a network mount waiting on its server, a disk spinning up.
    Reading,
    /// A `write` the kernel is holding back because its cache of unwritten pages is full
    /// — what "the disk cache ran out" looks like from here.
    Writing,
    /// The `fsync` at the end of every file, paying for everything the cache accepted.
    Flushing,
}

/// A call shorter than this is just a call. Longer, and the window says what it waits for.
///
/// A 1 MB `write` into a free cache takes a fraction of a millisecond, and one throttled
/// by the kernel sleeps up to 200 ms at a time; a second is past both, so the line appears
/// only when there is really something to explain.
const WAIT_SHOWN_AFTER: Duration = Duration::from_secs(1);

/// What the speed line says while the copy sits in one call, with how long it has been
/// sitting there — the clock running is what tells the user the window is not hung.
fn wait_line(wait: Wait, waited: Duration) -> Option<String> {
    if waited < WAIT_SHOWN_AFTER {
        return None;
    }
    let clock = format_duration(waited.as_secs());
    Some(match wait {
        Wait::Reading => tr!("Waiting for the source... {}", clock),
        Wait::Writing => tr!("Waiting for the disk... {}", clock),
        Wait::Flushing => tr!("Writing cached data to the disk... {}", clock),
    })
}

/// How far back the speed looks. Long enough to ride out the stalls of a network mount —
/// rclone and gvfs accept a burst into their cache and then stop to flush it — and short
/// enough that a change of pace shows within a few seconds.
const RATE_WINDOW: Duration = Duration::from_secs(3);

/// Nothing is shown before this much has been watched: a rate over the first tick or two
/// is mostly noise, and an ETA made from it jumps between seconds and hours.
const RATE_MIN_SPAN: Duration = Duration::from_secs(1);

/// The transfer speed, over a sliding window of samples of the byte counter.
///
/// Not the rate between two ticks: at 100 ms apart that swings with every buffer the
/// kernel flushes. Not an average since the start either: that never recovers from a slow
/// beginning, and says nothing when a copy stalls halfway.
///
/// Time is passed in as an offset rather than read from the clock, so the whole thing is
/// a plain function of its samples and the tests need no sleeping.
#[derive(Default)]
struct RateMeter {
    samples: VecDeque<(Duration, u64)>,
}

impl RateMeter {
    fn record(&mut self, at: Duration, bytes: u64) {
        self.samples.push_back((at, bytes));
        // Keep one sample at or past the window's far edge, so the span never falls short
        // of the window once there has been enough time to fill it.
        while self.samples.len() > 2 && at.saturating_sub(self.samples[1].0) >= RATE_WINDOW {
            self.samples.pop_front();
        }
    }

    /// Bytes per second, once there is enough to go on.
    fn bytes_per_second(&self) -> Option<f64> {
        let (first_at, first_bytes) = *self.samples.front()?;
        let (last_at, last_bytes) = *self.samples.back()?;
        let span = last_at.checked_sub(first_at)?;
        if span < RATE_MIN_SPAN {
            return None;
        }
        Some(last_bytes.saturating_sub(first_bytes) as f64 / span.as_secs_f64())
    }
}

/// Seconds until `remaining` bytes are through at `rate`; `None` while nothing moves.
fn eta_seconds(remaining: u64, rate: f64) -> Option<u64> {
    (rate >= 1.0).then(|| (remaining as f64 / rate).ceil() as u64)
}

/// "4:07", or "1:05:03" once it runs past an hour — the form a clock shows, which needs
/// no translation.
fn format_duration(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, minutes, seconds)
    } else {
        format!("{}:{:02}", minutes, seconds)
    }
}

/// The speed line: "45.2 MB/s · About 1:23 left", or the speed alone while it is zero.
fn format_rate_line(rate: f64, remaining: u64) -> String {
    let speed = tr!("{}/s", crate::utils::format_file_size(rate as u64));
    match eta_seconds(remaining, rate) {
        Some(eta) => format!("{} · {}", speed, tr!("About {} left", format_duration(eta))),
        None => speed,
    }
}

/// The window that shows a copy or a move going on: overall progress, the file in flight,
/// and how many of them are done.
///
/// There used to be a row per file — a label, a bar and a status line — built into a plain
/// `GtkBox`, which virtualizes nothing, and walked in full by the 100 ms refresh. A copy of
/// ten thousand files therefore built thirty thousand widgets on the main thread and then
/// touched all of them ten times a second, freezing the window at exactly the moment the
/// tree walk had been moved off the main thread to keep it responsive. The list is gone:
/// the engine copies one file at a time, so one file is what the window shows.
pub struct MultiFileProgressDialog {
    window: Window,
    overall_progress_bar: ProgressBar,
    overall_status_label: Label,
    /// Speed and time left. Empty until there is a rate worth showing.
    rate_label: Label,
    /// The file being written — or, during verification, the one being read.
    current_file_label: Label,
    current_file_progress_bar: ProgressBar,
    /// "File 312 of 1240", all that is left of the per-file list.
    file_counter_label: Label,
    cancel_button: Button,
    /// "Pause" and "Resume" in turn. Gone once the operation has ended.
    pause_button: Button,

    cancelled: Arc<AtomicBool>,
    /// Cancelled together with the flag. The flag stops the loop at its next checkpoint;
    /// this interrupts the GIO call the worker is sitting in — an upload to a camera in
    /// `close`, a server that stopped answering — which no flag could reach.
    cancellable: gio::Cancellable,
    pause: Arc<PauseGate>,
    total_bytes: Arc<AtomicU64>,
    copied_bytes: Arc<AtomicU64>,
    /// The current file's name, its size and how much of it has been written. One slot
    /// rather than a map: the map only ever existed so a widget could be found by name.
    current_file: Arc<Mutex<Option<String>>>,
    current_file_total: Arc<AtomicU64>,
    current_file_copied: Arc<AtomicU64>,
    file_count: Arc<AtomicU64>,
    files_done: Arc<AtomicU64>,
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
    waiting: Arc<Mutex<Option<(Wait, Instant)>>>,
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
            // No default height: the window takes the height of what it holds. A fixed
            // 500 px was sized for the per-file list that used to live here, and once
            // that went it left half the window as empty space under the button.
            .resizable(false)
            .build();

        // The main container
        let main_box = crate::ui::content_box();
        main_box.set_spacing(16);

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

        let rate_label = Label::new(None);
        rate_label.set_halign(gtk::Align::Start);
        rate_label.add_css_class("caption");
        rate_label.add_css_class("dim-label");
        // Figures that change ten times a second: digits of one width keep the line from
        // jittering sideways.
        rate_label.add_css_class("numeric");
        overall_box.append(&rate_label);

        main_box.append(&crate::ui::framed(&tr!("Overall progress"), &overall_box));

        // The file in flight. One set of widgets whatever the size of the operation.
        let current_box = Box::new(Orientation::Vertical, 8);

        let current_file_label = Label::new(None);
        current_file_label.set_halign(gtk::Align::Start);
        current_file_label.add_css_class("heading");
        // A path inside a deep tree is longer than the window: the middle is the part
        // that can go, because the two ends are what identify the file.
        current_file_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        current_box.append(&current_file_label);

        let current_file_progress_bar = ProgressBar::new();
        current_file_progress_bar.set_hexpand(true);
        current_file_progress_bar.set_show_text(true);
        current_box.append(&current_file_progress_bar);

        let file_counter_label = Label::new(None);
        file_counter_label.set_halign(gtk::Align::Start);
        file_counter_label.add_css_class("caption");
        current_box.append(&file_counter_label);

        main_box.append(&crate::ui::framed(&tr!("Current file"), &current_box));

        // The cancel button
        let button_box = Box::new(Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);

        // A context of its own: this button interrupts an operation already under way,
        // which many languages word differently from the "Cancel" that dismisses a dialog.
        let cancel_button = Button::with_label(&tr!("interrupts a running operation" => "Cancel"));
        cancel_button.add_css_class("destructive-action");
        cancel_button.set_size_request(120, -1);

        let pause_button = Button::with_label(&tr!("Pause"));
        pause_button.set_size_request(120, -1);
        button_box.append(&pause_button);
        button_box.set_spacing(12);
        button_box.append(&cancel_button);
        main_box.append(&button_box);

        window.set_child(Some(&main_box));

        let cancelled = Arc::new(AtomicBool::new(false));
        let cancellable = gio::Cancellable::new();
        let pause = Arc::new(PauseGate::default());
        let total_bytes = Arc::new(AtomicU64::new(0));
        let copied_bytes = Arc::new(AtomicU64::new(0));
        let current_file = Arc::new(Mutex::new(None));
        let current_file_total = Arc::new(AtomicU64::new(0));
        let current_file_copied = Arc::new(AtomicU64::new(0));
        let file_count = Arc::new(AtomicU64::new(0));
        let files_done = Arc::new(AtomicU64::new(0));

        let checksum_phase = Arc::new(AtomicBool::new(false));
        let checksum_current_file = Arc::new(Mutex::new(None));
        let outcome = Arc::new(Mutex::new(None));
        let total_known = Arc::new(AtomicBool::new(false));
        let closing = Arc::new(AtomicBool::new(false));
        let waiting = Arc::new(Mutex::new(None));

        // What the button does. Once the operation has been cancelled or has failed, the
        // very same button reads "Close" and closes the window. (A completed one closes
        // the window itself — see `finish`.)
        let cancelled_for_button = cancelled.clone();
        let cancellable_for_button = cancellable.clone();
        let outcome_for_button = outcome.clone();
        let window_for_button = window.clone();
        cancel_button.connect_clicked(move |_| {
            let ended = outcome_for_button.lock().is_ok_and(|o| o.is_some());
            if ended {
                window_for_button.close();
            } else {
                cancelled_for_button.store(true, Ordering::Relaxed);
                cancellable_for_button.cancel();
            }
        });

        // The label says what pressing it will do, as a media player's does. The timer
        // reads the gate and says "Paused" in the window, so the button is all this sets.
        let pause_for_button = pause.clone();
        pause_button.connect_clicked(move |button| {
            let pausing = !pause_for_button.is_paused();
            pause_for_button.set_paused(pausing);
            button.set_label(&if pausing { tr!("Resume") } else { tr!("Pause") });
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
        let cancellable_on_close = cancellable.clone();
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
            cancellable_on_close.cancel();
            gtk::glib::Propagation::Stop
        });

        Self {
            window,
            overall_progress_bar,
            overall_status_label,
            rate_label,
            current_file_label,
            current_file_progress_bar,
            file_counter_label,
            cancel_button,
            pause_button,
            cancelled,
            cancellable,
            pause,
            total_bytes,
            copied_bytes,
            current_file,
            current_file_total,
            current_file_copied,
            file_count,
            files_done,
            checksum_phase,
            checksum_current_file,
            outcome,
            total_known,
            waiting,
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

    /// Records how the operation ended.
    ///
    /// A completed operation takes the window with it: the panel already shows the
    /// result, and a "Close" button that has to be pressed after every copy only stands
    /// between the user and the next keystroke — the window is modal. A move that
    /// succeeded has always gone this way. A cancelled or failed one stays up, and the
    /// timer settles it: there is something to read there that is not on screen
    /// anywhere else.
    pub fn finish(&self, outcome: OperationOutcome) {
        let completed = matches!(outcome, OperationOutcome::Completed);
        if let Ok(mut slot) = self.outcome.lock() {
            *slot = Some(outcome);
        }
        if completed {
            self.closer().close();
        }
    }

    pub fn show(&self) {
        self.window.present();
        self.start_progress_updates();
    }

    fn start_progress_updates(&self) {
        let overall_progress_bar = self.overall_progress_bar.clone();
        let overall_status_label = self.overall_status_label.clone();
        let rate_label = self.rate_label.clone();
        let total_bytes = self.total_bytes.clone();
        let copied_bytes = self.copied_bytes.clone();
        let cancel_button = self.cancel_button.clone();
        let pause_button = self.pause_button.clone();
        let pause = self.pause.clone();
        let current_file = self.current_file.clone();
        let current_file_label = self.current_file_label.clone();
        let current_file_progress_bar = self.current_file_progress_bar.clone();
        let current_file_total = self.current_file_total.clone();
        let current_file_copied = self.current_file_copied.clone();
        let file_counter_label = self.file_counter_label.clone();
        let file_count = self.file_count.clone();
        let files_done = self.files_done.clone();
        let outcome = self.outcome.clone();

        let reporter = self.get_reporter();
        let total_known = self.total_known.clone();
        let window = self.window.clone();

        let started = Instant::now();
        let mut rate_meter = RateMeter::default();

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
                // What is left is not being copied any more.
                rate_label.set_visible(false);
                pause_button.set_visible(false);
                match ended {
                    // `finish` has already closed the window, so the check above stops
                    // the timer before it gets here.
                    OperationOutcome::Completed => return glib::ControlFlow::Break,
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
                    // The button stays live: verification reads every byte of both copies
                    // over again, so on a large operation it takes as long as the copy did
                    // — and it used to be greyed out for the whole of that.
                    overall_status_label.set_text(&tr!("Verifying checksums..."));
                    rate_label.set_visible(false);
                } else {
                    let copied_formatted = crate::utils::format_file_size(copied);
                    let total_formatted = crate::utils::format_file_size(total);
                    overall_status_label.set_text(&tr!("Copied: {} of {}", copied_formatted, total_formatted));

                    if pause.is_paused() {
                        // Begun afresh on resuming: samples spanning the pause would show a
                        // speed that falls for three seconds after the copy is back at pace.
                        rate_meter = RateMeter::default();
                        rate_label.set_text(&tr!("Paused"));
                        return glib::ControlFlow::Continue;
                    }
                    rate_meter.record(started.elapsed(), copied);

                    // A call that has been blocking for a while explains the pause better
                    // than any speed. It comes first because the flush at the end of a
                    // file happens with nothing left to count — exactly when the window
                    // used to look hung at 100%.
                    let waiting = reporter
                        .waiting
                        .lock()
                        .ok()
                        .and_then(|slot| *slot)
                        .and_then(|(wait, since)| wait_line(wait, since.elapsed()));

                    // Every byte written is not the operation over: the last file still has
                    // to be flushed and renamed into place. "0:00 left" next to a live
                    // Cancel button would be wrong for as long as that takes, so outside a
                    // wait the line goes.
                    let remaining = total.saturating_sub(copied);
                    let line = waiting.or_else(|| {
                        rate_meter
                            .bytes_per_second()
                            .filter(|_| remaining > 0)
                            .map(|rate| format_rate_line(rate, remaining))
                    });
                    rate_label.set_text(line.as_deref().unwrap_or(""));
                }
            }

            // One block, whatever the size of the operation. This used to be a walk over
            // every row of the list: ten thousand files meant ten thousand map entries
            // and thirty thousand widget calls, ten times a second, on the very thread
            // that also has to paint.
            let in_checksum_phase = reporter.is_in_checksum_phase();
            let shown = if in_checksum_phase {
                reporter.checksum_current_file.lock().ok().and_then(|f| f.clone())
            } else {
                current_file.lock().ok().and_then(|f| f.clone())
            };
            current_file_label.set_text(shown.as_deref().unwrap_or(""));

            // Verification has no bytes to count, so the bar belongs to the copy.
            current_file_progress_bar.set_visible(!in_checksum_phase);
            if !in_checksum_phase {
                let file_total = current_file_total.load(Ordering::Relaxed);
                let file_copied = current_file_copied.load(Ordering::Relaxed);
                let fraction = if file_total > 0 {
                    (file_copied as f64) / (file_total as f64)
                } else {
                    0.0
                };
                current_file_progress_bar.set_fraction(fraction);
                current_file_progress_bar.set_text(Some(&format!("{}%", (fraction * 100.0) as u32)));
            }

            let count = file_count.load(Ordering::Relaxed);
            if count > 0 {
                // The file in flight is the one after those finished, capped so the last
                // one does not read "File 1241 of 1240". During verification this rests
                // at "N of N", which is true: every file really has been copied, and the
                // status line above says what is happening now.
                let done = files_done.load(Ordering::Relaxed);
                file_counter_label.set_text(&tr!("File {} of {}", (done + 1).min(count), count));
            }

            glib::ControlFlow::Continue
        });
    }

    /// A view of this dialog's counters.
    ///
    /// Ten `Arc`s and nothing else, so it may be taken at any moment and as often as
    /// wanted. It used to snapshot a map of per-file counters, which meant it had to be
    /// taken *after* the file list had been built — an ordering constraint that shaped
    /// the whole of `copy_async` and is now gone.
    pub fn get_reporter(&self) -> MultiFileProgressReporter {
        MultiFileProgressReporter {
            cancelled: self.cancelled.clone(),
            cancellable: self.cancellable.clone(),
            pause: self.pause.clone(),
            total_bytes: self.total_bytes.clone(),
            copied_bytes: self.copied_bytes.clone(),
            current_file: self.current_file.clone(),
            current_file_total: self.current_file_total.clone(),
            current_file_copied: self.current_file_copied.clone(),
            file_count: self.file_count.clone(),
            files_done: self.files_done.clone(),
            checksum_phase: self.checksum_phase.clone(),
            checksum_current_file: self.checksum_current_file.clone(),
            total_known: self.total_known.clone(),
            waiting: self.waiting.clone(),
        }
    }
}

// The reporter for several files
#[derive(Clone)]
pub struct MultiFileProgressReporter {
    pub cancelled: Arc<AtomicBool>,
    /// What every GIO call of the operation is given, so a cancellation interrupts the
    /// call in progress as well as stopping the loop.
    pub cancellable: gio::Cancellable,
    pub pause: Arc<PauseGate>,
    pub total_bytes: Arc<AtomicU64>,
    pub copied_bytes: Arc<AtomicU64>,
    /// The file being copied.
    pub current_file: Arc<Mutex<Option<String>>>,
    pub current_file_total: Arc<AtomicU64>,
    pub current_file_copied: Arc<AtomicU64>,
    /// How many files the operation holds, and how many are behind it.
    pub file_count: Arc<AtomicU64>,
    pub files_done: Arc<AtomicU64>,
    pub checksum_phase: Arc<AtomicBool>, // are we in the checksum phase
    pub checksum_current_file: Arc<Mutex<Option<String>>>, // the file being checksummed
    pub total_known: Arc<AtomicBool>, // the total size has been worked out
    /// The blocking call in progress and when it began; `None` between calls.
    pub waiting: Arc<Mutex<Option<(Wait, Instant)>>>,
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
            cancellable: gio::Cancellable::new(),
            pause: Arc::new(PauseGate::default()),
            total_bytes: Arc::new(AtomicU64::new(0)),
            copied_bytes: Arc::new(AtomicU64::new(0)),
            current_file: Arc::new(Mutex::new(None)),
            current_file_total: Arc::new(AtomicU64::new(0)),
            current_file_copied: Arc::new(AtomicU64::new(0)),
            file_count: Arc::new(AtomicU64::new(0)),
            files_done: Arc::new(AtomicU64::new(0)),
            checksum_phase: Arc::new(AtomicBool::new(false)),
            checksum_current_file: Arc::new(Mutex::new(None)),
            total_known: Arc::new(AtomicBool::new(false)),
            waiting: Arc::new(Mutex::new(None)),
        }
    }

    /// A reporter that reports cancellation from the very first check.
    #[cfg(test)]
    pub fn detached_cancelled() -> Self {
        let reporter = Self::detached();
        reporter.cancelled.store(true, Ordering::Relaxed);
        reporter.cancellable.cancel();
        reporter
    }

    /// The size of the whole operation and how many files it holds.
    ///
    /// Both come from the plan, and both are wanted before the first tick paints, so the
    /// window says "File 1 of 1240" straight away rather than counting up to it.
    pub fn set_total(&self, total_bytes: u64, file_count: u64) {
        self.total_bytes.store(total_bytes, Ordering::Relaxed);
        self.file_count.store(file_count, Ordering::Relaxed);
        self.total_known.store(true, Ordering::Relaxed);
    }

    /// A file begins.
    ///
    /// Its size comes from the plan, which measured it during the one walk. There used to
    /// be a pass over every item before the loop purely to announce the sizes, into a
    /// counter per file held in a map.
    ///
    /// The size and the counter are published *before* the name, because the timer reads
    /// all three: the other order would show the new file's name against the previous
    /// file's size for a frame.
    pub fn begin_file(&self, display_name: &str, size: u64) {
        self.current_file_total.store(size, Ordering::Relaxed);
        self.current_file_copied.store(0, Ordering::Relaxed);
        if let Ok(mut current) = self.current_file.lock() {
            *current = Some(display_name.to_string());
        }
    }

    /// Bytes written. No name: there is one file in flight and `begin_file` named it.
    pub fn add_copied(&self, bytes: u64) {
        self.current_file_copied.fetch_add(bytes, Ordering::Relaxed);
        self.copied_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// A blocking call begins (`Some`) or has returned (`None`).
    ///
    /// Twice per megabyte copied, so it has to be cheap: one uncontended lock and a clock
    /// read, against a `read` and a `write` of a whole megabyte each.
    pub fn set_waiting(&self, wait: Option<Wait>) {
        if let Ok(mut slot) = self.waiting.lock() {
            *slot = wait.map(|wait| (wait, Instant::now()));
        }
    }

    /// Where a worker stops for a pause, and then asks whether to go on.
    ///
    /// Every place that asks `is_cancelled` in a loop asks this instead, so a pause needs
    /// no stopping points of its own. Returns whether the operation has been cancelled —
    /// which includes being cancelled while paused, the wait gives up at once for that.
    pub fn checkpoint(&self) -> bool {
        self.pause.wait(|| self.is_cancelled());
        self.is_cancelled()
    }

    pub fn get_copied(&self) -> u64 {
        self.copied_bytes.load(Ordering::Relaxed)
    }

    /// One file is dealt with, whatever the outcome.
    ///
    /// The name and the per-file counter are deliberately left alone: the next
    /// `begin_file` replaces them, and clearing them here would blank the label for a
    /// frame between every two files.
    pub fn complete_current_file(&self) {
        self.files_done.fetch_add(1, Ordering::Relaxed);
    }

    // The checksum-phase methods
    pub fn start_checksum_phase(&self) {
        self.checksum_phase.store(true, Ordering::Relaxed);
    }

    /// Checksumming is over.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(value: f64) -> Duration {
        Duration::from_secs_f64(value)
    }

    #[test]
    fn the_rate_waits_for_a_second_of_samples() {
        let mut meter = RateMeter::default();
        meter.record(secs(0.0), 0);
        meter.record(secs(0.5), 500);
        assert_eq!(meter.bytes_per_second(), None);

        meter.record(secs(1.0), 1000);
        assert_eq!(meter.bytes_per_second(), Some(1000.0));
    }

    /// A slow start must not drag the figure down for the rest of the copy.
    #[test]
    fn the_rate_forgets_what_is_older_than_the_window() {
        let mut meter = RateMeter::default();
        // Ten seconds at 100 B/s, then three at 1000 B/s.
        for tick in 0..=100 {
            meter.record(secs(tick as f64 / 10.0), tick * 10);
        }
        for tick in 1..=30 {
            meter.record(secs(10.0 + tick as f64 / 10.0), 1000 + tick * 100);
        }
        let rate = meter.bytes_per_second().unwrap();
        assert!((rate - 1000.0).abs() < 1.0, "rate {rate}");
    }

    /// A network mount stops to flush its cache; the speed has to say so.
    #[test]
    fn a_stall_brings_the_rate_down_to_zero() {
        let mut meter = RateMeter::default();
        for tick in 0..=20 {
            meter.record(secs(tick as f64 / 10.0), tick * 100);
        }
        for tick in 21..=60 {
            meter.record(secs(tick as f64 / 10.0), 2000);
        }
        assert_eq!(meter.bytes_per_second(), Some(0.0));
    }

    #[test]
    fn a_short_call_is_not_worth_a_line() {
        assert_eq!(wait_line(Wait::Flushing, Duration::from_millis(999)), None);
    }

    /// Unit tests see the msgids.
    #[test]
    fn a_long_call_is_named_with_its_clock_running() {
        assert_eq!(
            wait_line(Wait::Flushing, Duration::from_secs(12)).as_deref(),
            Some("Writing cached data to the disk... 0:12")
        );
        assert_eq!(
            wait_line(Wait::Writing, Duration::from_secs(1)).as_deref(),
            Some("Waiting for the disk... 0:01")
        );
        assert_eq!(
            wait_line(Wait::Reading, Duration::from_secs(75)).as_deref(),
            Some("Waiting for the source... 1:15")
        );
    }

    #[test]
    fn a_wait_is_recorded_and_cleared() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.set_waiting(Some(Wait::Flushing));
        assert_eq!(reporter.waiting.lock().unwrap().map(|(wait, _)| wait), Some(Wait::Flushing));

        reporter.set_waiting(None);
        assert!(reporter.waiting.lock().unwrap().is_none());
    }

    #[test]
    fn there_is_no_eta_while_nothing_moves() {
        assert_eq!(eta_seconds(1000, 0.0), None);
        assert_eq!(eta_seconds(1000, 100.0), Some(10));
        // Rounded up: "0:00 left" while bytes remain would be a lie.
        assert_eq!(eta_seconds(1, 1000.0), Some(1));
    }

    #[test]
    fn durations_read_like_a_clock() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(59), "0:59");
        assert_eq!(format_duration(247), "4:07");
        assert_eq!(format_duration(3600), "1:00:00");
        assert_eq!(format_duration(3903), "1:05:03");
    }

    /// Unit tests see the msgids — see "Measured, not assumed" in CLAUDE.md.
    #[test]
    fn the_rate_line_names_the_speed_and_the_time_left() {
        assert_eq!(format_rate_line(2048.0, 4096), "2.0 kB/s · About 0:02 left");
        assert_eq!(format_rate_line(0.0, 4096), "0 B/s");
    }

    /// Everything here runs on a detached reporter: plain `Arc`s of `std` types, no GTK,
    /// no window, no filesystem. That is what lets the copy engine be driven from an
    /// ordinary unit test, and it is why the reporter is worth testing on its own.

    #[test]
    fn a_new_reporter_knows_nothing_about_the_total() {
        let reporter = MultiFileProgressReporter::detached();

        assert!(!reporter.total_known.load(Ordering::Relaxed));
        assert_eq!(reporter.get_copied(), 0);
        assert_eq!(reporter.file_count.load(Ordering::Relaxed), 0);
        assert_eq!(reporter.files_done.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn set_total_publishes_the_byte_count_and_the_file_count() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.set_total(4096, 7);

        assert!(reporter.total_known.load(Ordering::Relaxed));
        assert_eq!(reporter.total_bytes.load(Ordering::Relaxed), 4096);
        assert_eq!(reporter.file_count.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn beginning_a_file_publishes_its_name_and_its_size() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.begin_file("tree/inner.txt", 128);

        assert_eq!(
            reporter.current_file.lock().unwrap().as_deref(),
            Some("tree/inner.txt")
        );
        assert_eq!(reporter.current_file_total.load(Ordering::Relaxed), 128);
    }

    /// Without the reset, one file's bytes would show up in the next file's bar.
    #[test]
    fn beginning_a_file_resets_the_previous_files_progress() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.begin_file("first", 100);
        reporter.add_copied(60);

        reporter.begin_file("second", 200);

        assert_eq!(reporter.current_file_copied.load(Ordering::Relaxed), 0);
        assert_eq!(reporter.current_file_total.load(Ordering::Relaxed), 200);
        // The operation's own total keeps everything written so far.
        assert_eq!(reporter.get_copied(), 60);
    }

    #[test]
    fn bytes_count_towards_the_current_file_and_the_whole_operation() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.begin_file("a.txt", 300);
        reporter.add_copied(100);
        reporter.add_copied(50);

        assert_eq!(reporter.current_file_copied.load(Ordering::Relaxed), 150);
        assert_eq!(reporter.get_copied(), 150);
    }

    /// The name is left standing on purpose: the next `begin_file` replaces it, and
    /// clearing it here would blank the label for a frame between every two files.
    #[test]
    fn completing_a_file_advances_the_counter_and_leaves_the_name_alone() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.begin_file("a.txt", 10);
        reporter.complete_current_file();

        assert_eq!(reporter.files_done.load(Ordering::Relaxed), 1);
        assert_eq!(reporter.current_file.lock().unwrap().as_deref(), Some("a.txt"));
    }

    #[test]
    fn a_checkpoint_waits_out_a_pause() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.pause.set_paused(true);

        // Taken before the thread starts, not inside it: the pause is lifted 300 ms after
        // *this* moment, and a clock started later by the thread's own start-up latency
        // came in under 300 ms about one run in eight.
        let started = Instant::now();
        let worker = {
            let reporter = reporter.clone();
            std::thread::spawn(move || {
                let cancelled = reporter.checkpoint();
                (cancelled, started.elapsed())
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        assert!(!worker.is_finished(), "the checkpoint let the worker through a pause");

        reporter.pause.set_paused(false);
        let (cancelled, waited) = worker.join().unwrap();
        assert!(!cancelled);
        assert!(waited >= Duration::from_millis(300));
    }

    /// Cancel is pressed on a paused copy; the worker must not stay parked.
    #[test]
    fn cancelling_releases_a_paused_checkpoint() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.pause.set_paused(true);

        let worker = {
            let reporter = reporter.clone();
            std::thread::spawn(move || reporter.checkpoint())
        };
        std::thread::sleep(Duration::from_millis(50));
        reporter.cancelled.store(true, Ordering::Relaxed);

        assert!(worker.join().unwrap());
        // Still paused: the release came from the cancellation, not from a resume.
        assert!(reporter.pause.is_paused());
    }

    #[test]
    fn a_checkpoint_without_a_pause_does_not_wait() {
        let reporter = MultiFileProgressReporter::detached();
        let started = Instant::now();
        assert!(!reporter.checkpoint());
        assert!(started.elapsed() < PAUSE_POLL);
    }

    #[test]
    fn a_cancelled_reporter_reports_cancellation() {
        assert!(!MultiFileProgressReporter::detached().is_cancelled());
        assert!(MultiFileProgressReporter::detached_cancelled().is_cancelled());
    }

    #[test]
    fn the_checksum_phase_is_off_before_it_starts_and_off_again_after_it_finishes() {
        let reporter = MultiFileProgressReporter::detached();
        assert!(!reporter.is_in_checksum_phase());

        reporter.start_checksum_phase();
        assert!(reporter.is_in_checksum_phase());

        reporter.finish_checksum_phase();
        assert!(!reporter.is_in_checksum_phase());
    }

    #[test]
    fn the_checksummed_file_is_cleared_when_it_is_done() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.set_checksum_current_file("a.txt");
        assert_eq!(
            reporter.checksum_current_file.lock().unwrap().as_deref(),
            Some("a.txt")
        );

        reporter.complete_checksum_file();
        assert!(reporter.checksum_current_file.lock().unwrap().is_none());
    }

    /// What both the refresh timer and the checksum pass rest on: two reporters taken
    /// from one dialog are two views of one set of counters, not two sets.
    #[test]
    fn every_clone_of_a_reporter_sees_the_same_progress() {
        let reporter = MultiFileProgressReporter::detached();
        let other = reporter.clone();

        reporter.set_total(1000, 2);
        reporter.begin_file("a.txt", 400);
        reporter.add_copied(400);
        reporter.complete_current_file();

        assert_eq!(other.get_copied(), 400);
        assert_eq!(other.file_count.load(Ordering::Relaxed), 2);
        assert_eq!(other.files_done.load(Ordering::Relaxed), 1);
    }
}
