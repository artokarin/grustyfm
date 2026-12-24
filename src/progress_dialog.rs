// SPDX-License-Identifier: GPL-3.0-or-later

use gio::prelude::CancellableExt;
use gtk::glib;
use gtk::prelude::*;
use gtk::{Box, Button, Label, Orientation, ProgressBar, Window};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tr::tr;

use crate::copy_manager::Pace;
use crate::errors::{FmError, FmResult};
use crate::operations::{Kind, Operation, State};
use crate::unreadable::{Asked, Question, Questions, Unread};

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
/// A paused operation keeps its thread, as a running one does — its own, not one of the
/// shared pool ([`crate::operations`]): several can be paused at once, and on the pool
/// they would leave no thread to read a folder with.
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
    /// The end of a file: its `close` — on a camera the whole upload, gphoto2 keeping the
    /// file until then — and, written past the cache, the `fsync` before it.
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
pub(crate) fn wait_line(wait: Wait, waited: Duration) -> Option<String> {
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
pub(crate) struct RateMeter {
    samples: VecDeque<(Duration, u64)>,
}

impl RateMeter {
    pub(crate) fn record(&mut self, at: Duration, bytes: u64) {
        self.samples.push_back((at, bytes));
        // Keep one sample at or past the window's far edge, so the span never falls short
        // of the window once there has been enough time to fill it.
        while self.samples.len() > 2 && at.saturating_sub(self.samples[1].0) >= RATE_WINDOW {
            self.samples.pop_front();
        }
    }

    /// Bytes per second, once there is enough to go on.
    pub(crate) fn bytes_per_second(&self) -> Option<f64> {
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
pub(crate) fn format_rate_line(rate: f64, remaining: u64) -> String {
    let speed = tr!("{}/s", crate::utils::format_file_size(rate as u64));
    match format_time_left(rate, remaining) {
        Some(left) => format!("{speed} · {left}"),
        None => speed,
    }
}

/// "About 1:23 left", for `remaining` of whatever `rate` counts a second — bytes, or a
/// deletion's entries; `None` while nothing moves.
pub(crate) fn format_time_left(rate: f64, remaining: u64) -> Option<String> {
    eta_seconds(remaining, rate).map(|eta| tr!("About {} left", format_duration(eta)))
}

/// An operation not in the background shows its window once it has been going this long:
/// a rename is over in a moment, and a modal window flashing up for it is worse than none.
const IN_FRONT_AFTER: Duration = Duration::from_millis(500);

/// Shows `operation`'s window in front of `parent` once it has been going for a moment —
/// what an operation not sent to the background gets. Not over a question one of the
/// operations waits with: that could not be answered under a modal window.
pub fn present_in_front(parent: &gtk::ApplicationWindow, operation: &Rc<Operation>) {
    let parent = parent.downgrade();
    let operation = Rc::downgrade(operation);
    glib::timeout_add_local(IN_FRONT_AFTER, move || {
        let (Some(parent), Some(operation)) = (parent.upgrade(), operation.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        if crate::operations::all().iter().any(|operation| operation.is_asking()) {
            return glib::ControlFlow::Continue;
        }
        if operation.is_unfinished() && parent.is_visible() {
            present_operation_window(&parent, &operation);
        }
        glib::ControlFlow::Break
    });
}

/// The window of an operation: overall progress, the file in flight, and how many of them
/// are done.
///
/// An operation is in the background, with no window, or in front, with this one — modal,
/// as the progress window always was, with a button that sends the operation to the
/// background, and an X that asks what is meant. The same whichever way it came up: for
/// an operation not sent to the background, or from "Details" in the operations' list,
/// which brings one back in front. Once it was two — the list's a view, not modal, with
/// neither the button nor the question — and the one operation's window behaved two ways.
/// Its counters are the operation's ([`crate::operations`]). One per operation: asked for
/// again, the open one comes forward.
///
/// There used to be a row per file — a label, a bar and a status line — built into a plain
/// `GtkBox`, which virtualizes nothing, and walked in full by the 100 ms refresh. A copy of
/// ten thousand files therefore built thirty thousand widgets on the main thread and then
/// touched all of them ten times a second. The engine copies one file at a time, so one
/// file is what the window shows.
pub fn present_operation_window(parent: &impl IsA<Window>, operation: &Rc<Operation>) {
    // The operation goes on, without the window. One that carries no data has no window at
    // all — its row in the list is all of it, there being no file in flight worth one — and
    // its row offers no "Details" ([`Kind::carries_data`]). Asked before anything is built: a window made and never shown
    // would be a hidden one, which GTK 4.14 crashes over under AT-SPI.
    let background_label = match operation.kind {
        Kind::Copy => tr!("Copy in the Background"),
        Kind::Move => tr!("Move in the Background"),
        _ => return,
    };
    if let Some(window) = operation.window.borrow().as_ref().and_then(|window| window.upgrade()) {
        window.present();
        return;
    }
    let window = Window::builder()
        .transient_for(parent)
        .modal(true)
        .title(&operation.title)
        .default_width(600)
        // No default height: the window takes the height of what it holds.
        .resizable(false)
        .build();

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
    overall_status_label.set_wrap(true);
    overall_status_label.set_xalign(0.0);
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
    // A path inside a deep tree is longer than the window: the middle is the part that can
    // go, because the two ends are what identify the file.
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

    let button_box = Box::new(Orientation::Horizontal, 12);
    button_box.set_halign(gtk::Align::Center);
    let pause_button = Button::with_label(&tr!("Pause"));
    pause_button.set_size_request(120, -1);
    // A context of its own: this button interrupts an operation already under way, which
    // many languages word differently from the "Cancel" that dismisses a dialog.
    let cancel_button = Button::with_label(&tr!("interrupts a running operation" => "Cancel"));
    cancel_button.add_css_class("destructive-action");
    cancel_button.set_size_request(120, -1);
    let background_button = Button::with_label(&background_label);
    background_button.set_visible(operation.is_unfinished());
    button_box.append(&background_button);
    button_box.append(&pause_button);
    button_box.append(&cancel_button);
    main_box.append(&button_box);

    window.set_child(Some(&main_box));

    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);

    // The label says what pressing it will do, as a media player's does; the timer keeps
    // it so, whoever paused the operation — the list has a button of its own. While the
    // operation waits for its disk the same button starts it out of turn.
    let for_pause = Rc::downgrade(operation);
    pause_button.connect_clicked(move |_| {
        if let Some(operation) = for_pause.upgrade() {
            if operation.is_waiting() {
                operation.start_now();
            } else {
                operation.set_paused(!operation.is_paused());
            }
        }
    });
    // Sent to the background: the window goes and asks nothing, the operation stays.
    let sent_back = Rc::new(std::cell::Cell::new(false));
    let window_for_background = window.downgrade();
    let sent_back_by_button = sent_back.clone();
    background_button.connect_clicked(move |_| {
        if let Some(window) = window_for_background.upgrade() {
            sent_back_by_button.set(true);
            window.close();
        }
    });
    // Once the operation has ended the very same button reads "Close".
    let for_cancel = Rc::downgrade(operation);
    let window_for_cancel = window.downgrade();
    cancel_button.connect_clicked(move |_| match for_cancel.upgrade() {
        Some(operation) if operation.is_unfinished() => operation.cancel(),
        _ => {
            if let Some(window) = window_for_cancel.upgrade() {
                window.close();
            }
        }
    });
    // Closing the window while the operation goes on asks what is meant: the
    // window used to be the operation, and its X stopped it.
    let for_close = Rc::downgrade(operation);
    window.connect_close_request(move |window| {
        let Some(operation) = for_close.upgrade() else { return glib::Propagation::Proceed };
        if operation.is_unfinished() && !sent_back.get() {
            ask_before_closing(window, &operation, &sent_back);
            return glib::Propagation::Stop;
        }
        operation.window.borrow_mut().take();
        glib::Propagation::Proceed
    });
    *operation.window.borrow_mut() = Some(window.downgrade());

    let operation = operation.clone();
    let window_for_timer = window.downgrade();
    let update = move || {
        let Some(window) = window_for_timer.upgrade().filter(|window| window.is_visible()) else {
            return glib::ControlFlow::Break;
        };
        let progress = &operation.progress;

        match operation.state() {
            // The panel already shows the result.
            State::Ended(OperationOutcome::Completed) => {
                window.close();
                return glib::ControlFlow::Break;
            }
            State::Ended(ended) => {
                rate_label.set_visible(false);
                pause_button.set_visible(false);
                background_button.set_visible(false);
                match ended {
                    OperationOutcome::Failed(message) => {
                        overall_status_label.set_text(&tr!("Error: {}", message));
                        overall_status_label.add_css_class("error");
                    }
                    // Said by what the operation did: a move cancelled used to say "copied".
                    _ => overall_status_label.set_text(&match operation.kind {
                        Kind::Move => tr!("Cancelled. Not everything was moved."),
                        _ => tr!("Cancelled. Not everything was copied."),
                    }),
                }
                cancel_button.set_label(&tr!("Close"));
                cancel_button.remove_css_class("destructive-action");
                cancel_button.add_css_class("suggested-action");
                return glib::ControlFlow::Break;
            }
            State::Waiting => {
                overall_status_label.set_text(&operation.waiting_line());
                rate_label.set_visible(false);
                pause_button.set_label(&tr!("Start now"));
                return glib::ControlFlow::Continue;
            }
            State::Running { .. } => {}
        }

        pause_button.set_label(&if operation.is_paused() { tr!("Resume") } else { tr!("Pause") });
        rate_label.set_visible(true);
        let in_checksum_phase = progress.is_in_checksum_phase();
        match operation.fraction() {
            // Until the size is known, zero means "unknown" rather than "nothing to copy".
            None => overall_status_label.set_text(&tr!("Preparing...")),
            Some(fraction) => {
                overall_progress_bar.set_fraction(fraction);
                overall_progress_bar.set_text(Some(&format!("{}%", (fraction * 100.0) as u32)));
                if in_checksum_phase {
                    // Verification reads every byte of both copies over again, so on a
                    // large operation it takes as long as the copy did: the bar goes again,
                    // and the line says how far, and how long is left.
                    overall_status_label.set_text(&operation.checksum_line());
                    rate_label.set_visible(false);
                } else {
                    let copied = crate::utils::format_file_size(progress.get_copied());
                    let total = crate::utils::format_file_size(
                        progress.total_bytes.load(Ordering::Relaxed),
                    );
                    overall_status_label.set_text(&tr!("Copied: {} of {}", copied, total));
                    let line = if operation.is_asking() {
                        tr!("Waiting for your answer")
                    } else if operation.is_paused() {
                        tr!("Paused")
                    } else {
                        operation.rate_line()
                    };
                    rate_label.set_text(&line);
                }
            }
        }

        // One block, whatever the size of the operation.
        let shown = if in_checksum_phase {
            progress.checksum_current_file.lock().ok().and_then(|file| file.clone())
        } else {
            progress.current_file.lock().ok().and_then(|file| file.clone())
        };
        current_file_label.set_text(shown.as_deref().unwrap_or(""));

        // Verification has no bytes to count, so the bar belongs to the copy.
        current_file_progress_bar.set_visible(!in_checksum_phase);
        if !in_checksum_phase {
            let file_total = progress.current_file_total.load(Ordering::Relaxed);
            let file_copied = progress.current_file_copied.load(Ordering::Relaxed);
            let fraction =
                if file_total > 0 { file_copied as f64 / file_total as f64 } else { 0.0 };
            current_file_progress_bar.set_fraction(fraction);
            current_file_progress_bar.set_text(Some(&format!("{}%", (fraction * 100.0) as u32)));
        }

        let count = progress.file_count.load(Ordering::Relaxed);
        if count > 0 {
            // The file in flight is the one after those finished, capped so the last one
            // does not read "File 1241 of 1240".
            let done = progress.files_done.load(Ordering::Relaxed);
            file_counter_label.set_text(&tr!("File {} of {}", (done + 1).min(count), count));
        }
        glib::ControlFlow::Continue
    };
    update();
    glib::timeout_add_local(Duration::from_millis(100), update);
    window.present();
}

/// The question an operation's window in front asks when it is closed while the operation
/// goes on: stop it, go on in the background, or neither. Escape is "neither".
fn ask_before_closing(
    window: &Window,
    operation: &Rc<Operation>,
    sent_back: &Rc<std::cell::Cell<bool>>,
) {
    use libadwaita as adw;
    use libadwaita::prelude::*;
    let (heading, stop) = match operation.kind {
        Kind::Copy => (tr!("Cancel the copy?"), tr!("Cancel the Copy")),
        Kind::Move => (tr!("Cancel the move?"), tr!("Cancel the Move")),
        // Never: the others have no window to close ([`present_operation_window`]).
        _ => return,
    };
    let dialog = crate::ui::question(
        &heading,
        &tr!("What is done stays done; the file being written is removed."),
    );
    dialog.add_responses(&[
        ("keep", &tr!("Do Not Cancel")),
        ("background", &tr!("Go On in the Background")),
        ("stop", &stop),
    ]);
    dialog.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("keep"));
    dialog.set_close_response("keep");
    let window_for_answer = window.downgrade();
    let operation = Rc::downgrade(operation);
    let sent_back = sent_back.clone();
    dialog.connect_response(None, move |_, response| {
        let (Some(window), Some(operation)) = (window_for_answer.upgrade(), operation.upgrade())
        else {
            return;
        };
        match response {
            "background" => {
                sent_back.set(true);
                window.close();
            }
            // The window stays and says how it ended, as its own Cancel button has it.
            "stop" => operation.cancel(),
            _ => {}
        }
    });
    dialog.present(Some(window));
}

/// An operation's counters, written by the engine on its thread and read by the views on
/// the main one; cancelling and pausing go through them too. Plain `Arc`s, cheap to clone:
/// every clone is the same counters.
#[derive(Clone)]
pub struct MultiFileProgressReporter {
    pub cancelled: Arc<AtomicBool>,
    /// What every GIO call of the operation is given, so a cancellation interrupts the
    /// call in progress as well as stopping the loop.
    pub cancellable: gio::Cancellable,
    /// Until when the operation, cancelled, goes on clearing up after itself.
    pub patience: crate::aside::Patience,
    pub pause: Arc<PauseGate>,
    /// Where it asks whether to go on without what it cannot read.
    pub questions: Arc<Questions>,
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
    /// What the MD5 pass after a copy has read, and what it will: both copies of every
    /// file, the source and the target — what the bar goes by while it runs.
    pub checksum_done: Arc<AtomicU64>,
    pub checksum_total: Arc<AtomicU64>,
    pub total_known: Arc<AtomicBool>, // the total size has been worked out
    /// The blocking call in progress and when it began; `None` between calls.
    pub waiting: Arc<Mutex<Option<(Wait, Instant)>>>,
}

fn take_from(counter: &AtomicU64, bytes: u64) {
    let less = |now: u64| Some(now.saturating_sub(bytes));
    let _ = counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, less);
}

impl Default for MultiFileProgressReporter {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiFileProgressReporter {
    /// Fresh counters: nothing copied, nothing known, neither paused nor cancelled.
    ///
    /// The copy engine talks to this type and nothing else, and every field here is
    /// plain `std` — no GTK — so the whole engine can be driven from an ordinary unit
    /// test. Progress simply goes into counters nobody reads.
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            cancellable: gio::Cancellable::new(),
            patience: crate::aside::Patience::default(),
            pause: Arc::new(PauseGate::default()),
            questions: Arc::new(Questions::default()),
            total_bytes: Arc::new(AtomicU64::new(0)),
            copied_bytes: Arc::new(AtomicU64::new(0)),
            current_file: Arc::new(Mutex::new(None)),
            current_file_total: Arc::new(AtomicU64::new(0)),
            current_file_copied: Arc::new(AtomicU64::new(0)),
            file_count: Arc::new(AtomicU64::new(0)),
            files_done: Arc::new(AtomicU64::new(0)),
            checksum_phase: Arc::new(AtomicBool::new(false)),
            checksum_current_file: Arc::new(Mutex::new(None)),
            checksum_done: Arc::new(AtomicU64::new(0)),
            checksum_total: Arc::new(AtomicU64::new(0)),
            total_known: Arc::new(AtomicBool::new(false)),
            waiting: Arc::new(Mutex::new(None)),
        }
    }

    #[cfg(test)]
    pub fn detached() -> Self {
        Self::new()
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

    /// Stops the operation: the flag stops its loop at the next checkpoint, and the
    /// `Cancellable` interrupts the GIO call it is sitting in — an upload to a camera in
    /// `close`, a server that stopped answering — which no flag could reach. What there is to
    /// clear away is cleared away after that, for as long as anything answers.
    pub fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::Relaxed) {
            self.patience.begin();
        }
        self.cancellable.cancel();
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

    /// Asks whether to go on without what `error` says could not be read, and waits for the
    /// answer. `Ok` with what to say of it at the end; otherwise what the operation ends with:
    /// `error` itself where there is nobody to ask.
    ///
    /// `replacing` as in [`Question`].
    pub fn go_on_without(
        &self,
        source: &std::path::Path,
        name: &str,
        folder: bool,
        replacing: Option<&str>,
        error: FmError,
    ) -> FmResult<Unread> {
        if !error.is_unreadable() {
            return Err(error);
        }
        let what = Unread {
            source: source.to_path_buf(),
            name: name.to_string(),
            folder,
            reason: error.reason(),
        };
        let question = Question { what: what.clone(), replacing: replacing.map(str::to_string) };
        match self.questions.ask(question, || self.is_cancelled()) {
            Asked::GoOn => {
                tracing::info!(path = %source.display(), %error, "Skipped: it could not be read");
                Ok(what)
            }
            Asked::Stopped => Err(FmError::Cancelled),
            Asked::Nobody => Err(error),
        }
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

    /// The file in flight is not to be copied after all: what was written of it is gone.
    pub fn take_back_current_file(&self) {
        let written = self.current_file_copied.swap(0, Ordering::Relaxed);
        take_from(&self.copied_bytes, written);
    }

    /// So many files, of so many bytes, will not be copied: the bar and the time left go by the
    /// others.
    pub fn pass_over(&self, bytes: u64, files: u64) {
        take_from(&self.total_bytes, bytes);
        self.files_done.fetch_add(files, Ordering::Relaxed);
    }

    // The checksum-phase methods

    /// The MD5 pass begins, with `total` bytes to read: both copies of every file.
    pub fn start_checksum_phase(&self, total: u64) {
        self.checksum_done.store(0, Ordering::Relaxed);
        self.checksum_total.store(total, Ordering::Relaxed);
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

/// The steps of an operation counted by the entry — a deletion, items put into the
/// wastebasket or back, links made, an undo — as its loop takes them.
pub struct Steps<'a> {
    progress: &'a MultiFileProgressReporter,
    pace: Option<Pace>,
    begun: bool,
}

impl<'a> Steps<'a> {
    /// `count` of them, known from now on.
    pub fn new(progress: &'a MultiFileProgressReporter, count: usize) -> Self {
        progress.set_total(0, count as u64);
        Self { progress, pace: test_pace().map(Pace::new), begun: false }
    }

    /// Whether to take the next step: waited for while the operation is paused, and `false`
    /// once it is cancelled.
    pub fn go_on(&mut self) -> bool {
        if std::mem::replace(&mut self.begun, true)
            && let Some(pace) = &mut self.pace
            && !pace.wait(1, &|| self.progress.checkpoint())
        {
            return false;
        }
        !self.progress.checkpoint()
    }

    /// The step has done what it was for.
    pub fn done(&self) {
        self.progress.complete_current_file();
    }
}

/// The environment variable that holds such an operation to so many entries a second — for
/// the GUI tests, and nothing else sets it: one paused in a test has to be still going when the
/// pause arrives, and a thousand files here go in hundredths of a second.
const TEST_PACE_VARIABLE: &str = "GRUSTYFM_TEST_ENTRIES_PER_SECOND";

/// The pace the tests ask for, in entries a second; `None` everywhere else.
fn test_pace() -> Option<u64> {
    static PACE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *PACE.get_or_init(|| {
        crate::utils::test_hook(TEST_PACE_VARIABLE)
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|per_second| *per_second > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(value: f64) -> Duration {
        Duration::from_secs_f64(value)
    }

    /// A file given up in the middle counts for nothing, whatever of it had been written.
    #[test]
    fn a_file_taken_back_leaves_the_counters_to_the_others() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.set_total(10, 2);
        reporter.begin_file("a", 4);
        reporter.add_copied(4);
        reporter.complete_current_file();
        reporter.begin_file("b", 6);
        reporter.add_copied(3);
        reporter.take_back_current_file();
        reporter.pass_over(6, 1);
        assert_eq!(reporter.get_copied(), 4);
        assert_eq!(reporter.total_bytes.load(Ordering::Relaxed), 4);
        assert_eq!(reporter.files_done.load(Ordering::Relaxed), 2);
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
        assert_eq!(format_rate_line(2000.0, 4000), "2.0\u{a0}kB/s · About 0:02 left");
        assert_eq!(format_rate_line(0.0, 4096), "0 bytes/s");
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

        assert_eq!(reporter.current_file.lock().unwrap().as_deref(), Some("tree/inner.txt"));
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

        reporter.start_checksum_phase(0);
        assert!(reporter.is_in_checksum_phase());

        reporter.finish_checksum_phase();
        assert!(!reporter.is_in_checksum_phase());
    }

    #[test]
    fn the_checksummed_file_is_cleared_when_it_is_done() {
        let reporter = MultiFileProgressReporter::detached();
        reporter.set_checksum_current_file("a.txt");
        assert_eq!(reporter.checksum_current_file.lock().unwrap().as_deref(), Some("a.txt"));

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
