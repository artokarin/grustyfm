// SPDX-License-Identifier: GPL-3.0-or-later

//! The file operations going on in the background, as a window shows them: a button in
//! the header bar with a ring of how far they are together, and the list it opens — a row
//! per operation with its bar, what it is doing, and buttons to pause it, stop it, start
//! it out of turn, or open its detailed window. Nautilus's operations button, with a
//! queue and a pause it does not have.
//!
//! The operations themselves are [`crate::operations`]'s, one list for the application;
//! every window has a view of it. The button never opens by itself: the keyboard stays in
//! the panel that started the copy.
//!
//! **The list is a box of rows of flat buttons, not a `GtkListBox`**: a list box row
//! carries no action over AT-SPI (see the network menu in CLAUDE.md), and each button is
//! named after its operation, so neither a screen reader nor a test has to guess which row
//! it belongs to.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};
use tr::tr;

use crate::operations::{self, Event, Operation, State};
use crate::progress_dialog::OperationOutcome;

use super::AppWindow;

/// An operation still going after this long shows the button: nearly every rename is over
/// in a moment, and a button that flashes up for one is worse than none.
const SHOWN_AFTER: Duration = Duration::from_millis(500);

/// How long the button shows its tick once everything is done, before it goes.
const DONE_FOR: Duration = Duration::from_secs(3);

/// How long "Stop and Close" waits in silence for the operations to clean up before it
/// asks: what they clean up is a few renames and deletions, over in a moment.
const STOPPING_ASKS_AFTER: Duration = Duration::from_secs(5);

/// What the window does, a tick at a time, after "Stop and Close".
#[derive(Debug, PartialEq, Eq)]
enum Stopping {
    /// Something is still stopping.
    Wait,
    /// Still stopping after a while: whether to close anyway is asked.
    Ask,
    /// Everything has stopped and cleaned up.
    Close,
    /// Everything has stopped, but one failed on the way — a folder it could not put back:
    /// the window stays, its list open on why.
    Show,
}

/// What a tick after "Stop and Close" comes to: how many operations are `unfinished`,
/// whether an answer is `awaited` to what one of them left behind it, whether one `failed` since
/// the stop, how long it has `waited`, and whether it has `asked` already.
fn stopping(
    unfinished: usize,
    awaited: bool,
    failed: bool,
    waited: Duration,
    asked: bool,
) -> Stopping {
    match unfinished {
        _ if awaited => Stopping::Wait,
        0 if failed => Stopping::Show,
        0 => Stopping::Close,
        _ if !asked && waited >= STOPPING_ASKS_AFTER => Stopping::Ask,
        _ => Stopping::Wait,
    }
}

/// What the window does when it is asked to close, and a tick at a time after it, while
/// operations are begun and not over.
#[derive(Debug, PartialEq, Eq)]
enum Closing {
    /// All of them were begun a moment ago: they may be over in another.
    Wait,
    /// Whether to stop them is asked.
    Ask,
    /// None is left.
    Close,
    /// None is left, but one failed while the window waited: it stays, saying why.
    Stay,
}

/// What a request to close comes to: how many operations are `unfinished`, whether an answer is
/// `awaited` to what one of them asks or says at its end, whether one has been going long enough
/// to be `shown` in the header bar, whether one `failed` since the request, and how long the
/// window has `waited`.
fn closing(
    unfinished: usize,
    awaited: bool,
    shown: bool,
    failed: bool,
    waited: Duration,
) -> Closing {
    match unfinished {
        _ if awaited => Closing::Wait,
        0 if failed => Closing::Stay,
        0 => Closing::Close,
        _ if shown || waited >= SHOWN_AFTER => Closing::Ask,
        _ => Closing::Wait,
    }
}

/// Whether an operation has been running for long enough to be shown by the button.
fn long_going() -> bool {
    operations::all().iter().any(|operation| {
        matches!(operation.state(), State::Running { since } if since.elapsed() >= SHOWN_AFTER)
    })
}

/// The list scrolls past this height.
const LIST_HEIGHT: i32 = 420;

/// What the button shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    Hidden,
    Ring,
    Done,
    Failed,
}

/// One row of the list.
struct Row {
    operation: Rc<Operation>,
    /// Which buttons it was built with (`row_kind`).
    kind: u8,
    bar: gtk::ProgressBar,
    status: gtk::Label,
    pause: gtk::Button,
}

/// Which buttons a row has for an operation in `state`: a waiting one starts now, a
/// running one pauses, a failed one is dismissed.
fn row_kind(state: &State) -> u8 {
    match state {
        State::Waiting => 0,
        State::Running { .. } => 1,
        State::Ended(OperationOutcome::Failed(_)) => 2,
        State::Ended(_) => 3,
    }
}

struct View {
    window: glib::WeakRef<AppWindow>,
    ring: gtk::DrawingArea,
    icon: gtk::Image,
    stack: gtk::Stack,
    list: gtk::Box,
    rows: RefCell<Vec<Row>>,
    fraction: Rc<Cell<Option<f64>>>,
    look: Cell<Look>,
    /// When the tick began to show, while it does.
    done_since: Cell<Option<Instant>>,
    /// Whether a look is due once the tick has been shown long enough.
    done_timer: Cell<bool>,
}

impl AppWindow {
    /// Builds the button's contents and its list, and follows the operations from now on.
    pub(super) fn install_operations_view(&self) {
        let button = self.imp().operations_button.get();

        let fraction: Rc<Cell<Option<f64>>> = Rc::new(Cell::new(None));
        let ring = gtk::DrawingArea::new();
        ring.set_content_width(16);
        ring.set_content_height(16);
        let shown = fraction.clone();
        ring.set_draw_func(move |area, cairo, width, height| {
            draw_ring(area, cairo, width, height, shown.get())
        });
        let icon = gtk::Image::new();
        let stack = gtk::Stack::new();
        stack.add_child(&ring);
        stack.add_child(&icon);
        button.set_child(Some(&stack));

        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(LIST_HEIGHT)
            .child(&list)
            .build();
        scroller.set_size_request(380, -1);
        let popover = gtk::Popover::new();
        popover.set_child(Some(&scroller));
        button.set_popover(Some(&popover));
        let give_back = glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || window.active_panel().focus_cursor()
        );
        crate::ui::keyboard_back(&popover, &button, give_back.clone());
        // The main menu beside it too, which F10 opens.
        let menu_button = self.imp().menu_button.get();
        if let Some(menu) = menu_button.popover() {
            crate::ui::keyboard_back(&menu, &menu_button, give_back);
        }

        let view = Rc::new(View {
            window: self.downgrade(),
            ring,
            icon,
            stack,
            list,
            rows: RefCell::new(Vec::new()),
            fraction,
            look: Cell::new(Look::Hidden),
            done_since: Cell::new(None),
            done_timer: Cell::new(false),
        });
        view.rebuild();
        operations::subscribe(move |event| {
            if view.window.upgrade().is_none() {
                return false;
            }
            match event {
                Event::Changed => view.rebuild(),
                Event::Tick => view.refresh(),
            }
            super::skip_question::keep_up();
            true
        });
    }

    /// Opens the list: a failure's toast and a notification lead here.
    pub(crate) fn show_operations(&self) {
        let button = self.imp().operations_button.get();
        // Nor under the question one of them waits with, which is over the window.
        if operations::all().is_empty() || super::skip_question::is_up() {
            return;
        }
        button.set_visible(true);
        button.popup();
    }

    /// The window an operation's end is reported in: the one it began in while that is
    /// still there, else another of the application's — `activate` may have built a second,
    /// and the first closed meanwhile. `None` when there is none.
    pub(crate) fn reporting_window(began_in: &gtk::ApplicationWindow) -> Option<AppWindow> {
        began_in
            .downcast_ref::<AppWindow>()
            .filter(|window| !window.imp().disposed.get())
            .cloned()
            .or_else(Self::any_window)
    }

    /// The window of the application's used last. `None` when there is none.
    pub(crate) fn any_window() -> Option<AppWindow> {
        gio::Application::default()
            .and_downcast::<gtk::Application>()?
            .windows()
            .into_iter()
            .filter_map(|window| window.downcast::<AppWindow>().ok())
            .find(|window| !window.imp().disposed.get())
    }

    /// The last window closing while operations are unfinished asks first: closed, it
    /// takes them with it. Another window keeps them going, and asks nothing.
    ///
    /// Nor is it asked about one begun a moment ago, which nothing shows yet: the window waits
    /// for it, and closes. Closed right after F8, it asked about a deletion that was over
    /// before the question was up — and stayed, waiting for an answer about nothing.
    pub(super) fn close_requested(&self) -> glib::Propagation {
        let others =
            self.application().map(|application| application.windows().len() > 1).unwrap_or(false);
        if self.imp().closing_anyway.get() || others {
            return glib::Propagation::Proceed;
        }
        match closing(operations::unfinished(), false, long_going(), false, Duration::ZERO) {
            Closing::Close | Closing::Stay => return glib::Propagation::Proceed,
            Closing::Wait => self.close_once_over(),
            Closing::Ask => self.ask_before_closing(),
        }
        glib::Propagation::Stop
    }

    /// Closes the window once the operations, all begun a moment ago, are over; asks when they
    /// turn out to take longer.
    ///
    /// What one of them ends in may be a question or a message — there is no wastebasket here,
    /// not everything was copied — and the window waits for the answer too: it used to close
    /// together with the question, the file still there and nobody told.
    fn close_once_over(&self) {
        if self.imp().closing_soon.replace(true) {
            return;
        }
        let failed_before = operations::failed();
        let mut began = Instant::now();
        let window = self.downgrade();
        glib::timeout_add_local(Duration::from_millis(20), move || {
            let Some(window) = window.upgrade() else { return glib::ControlFlow::Break };
            let failed = operations::failed().iter().any(|id| !failed_before.contains(id));
            let awaited = crate::ui::modal_up(None);
            if awaited {
                // The answer may begin another operation, with a moment of its own.
                began = Instant::now();
            }
            let next =
                closing(operations::unfinished(), awaited, long_going(), failed, began.elapsed());
            if next == Closing::Wait {
                return glib::ControlFlow::Continue;
            }
            window.imp().closing_soon.set(false);
            match next {
                Closing::Close => window.close(),
                Closing::Ask => window.ask_before_closing(),
                Closing::Wait | Closing::Stay => {}
            }
            glib::ControlFlow::Break
        });
    }

    fn ask_before_closing(&self) {
        let dialog = crate::ui::question(
            &tr!("File operations are still going on"),
            &tr!("If the window is closed, they are stopped, and what is half written is removed."),
        );
        dialog.add_responses(&[("keep", &tr!("Do Not Close")), ("stop", &tr!("Stop and Close"))]);
        dialog.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("keep"));
        dialog.set_close_response("keep");
        let window = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            if response != "stop" {
                return;
            }
            if let Some(window) = window.upgrade() {
                window.stop_operations_and_close();
            }
        });
        dialog.present(Some(self));
    }

    /// Stops every operation, and closes the window once each has cleaned up what it was
    /// writing — put back the folder it was replacing, deleted what it had half written.
    ///
    /// The process ending first leaves that behind, the folder hidden under a name of ours,
    /// and it used to end after five seconds whatever was still going: a copy waiting on a
    /// flush to a stick, or on a server, cannot be interrupted. So it waits, and after a
    /// while asks whether to close all the same. One that could not clean up — a folder it
    /// could not put back — keeps the window open on the list, which says where it is.
    fn stop_operations_and_close(&self) {
        let failed_before = operations::failed();
        operations::cancel_all();
        let window = self.downgrade();
        let began = Instant::now();
        let mut asked = false;
        // The question while it is up: answered, it closes itself.
        let open: Rc<RefCell<Option<adw::AlertDialog>>> = Rc::default();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(window) = window.upgrade() else { return glib::ControlFlow::Break };
            // "Close Anyway" closes it itself.
            if window.imp().closing_anyway.get() {
                return glib::ControlFlow::Break;
            }
            let failed = operations::failed().iter().any(|id| !failed_before.contains(id));
            // Any question but the one asked here.
            let awaited = open.borrow().is_none() && crate::ui::modal_up(None);
            let next = stopping(operations::unfinished(), awaited, failed, began.elapsed(), asked);
            if matches!(next, Stopping::Close | Stopping::Show)
                && let Some(question) = open.take()
                && question.is_mapped()
            {
                question.force_close();
            }
            match next {
                Stopping::Wait => glib::ControlFlow::Continue,
                Stopping::Ask => {
                    asked = true;
                    let question = window.ask_while_stopping();
                    let gone = open.clone();
                    // Not `closed`, which is not to be relied on: see `ui::question`.
                    question.connect_response(None, move |_, _| {
                        gone.take();
                    });
                    open.replace(Some(question));
                    glib::ControlFlow::Continue
                }
                Stopping::Close => {
                    window.imp().closing_anyway.set(true);
                    window.close();
                    glib::ControlFlow::Break
                }
                Stopping::Show => {
                    window.show_operations();
                    glib::ControlFlow::Break
                }
            }
        });
    }

    /// What "Stop and Close" asks when the operations take a while to stop: wait on — the
    /// default, and what closing the question means — or close all the same.
    fn ask_while_stopping(&self) -> adw::AlertDialog {
        let dialog = crate::ui::question(
            &tr!("Not everything has stopped yet"),
            &tr!(
                "{n} operation has not stopped yet: it is waiting for the disk or the server. If the window is closed now, what it was writing may stay half-written, and a folder it was replacing may stay under a temporary name."
                    | "{n} operations have not stopped yet: they are waiting for the disk or the server. If the window is closed now, what they were writing may stay half-written, and a folder they were replacing may stay under a temporary name."
                        % operations::unfinished()
            ),
        );
        dialog.add_responses(&[("wait", &tr!("Wait")), ("close", &tr!("Close Anyway"))]);
        dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("wait"));
        dialog.set_close_response("wait");
        let window = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            if response != "close" {
                return;
            }
            if let Some(window) = window.upgrade() {
                window.imp().closing_anyway.set(true);
                window.close();
            }
        });
        dialog.present(Some(self));
        dialog
    }

    /// Says an operation failed: a toast whose button opens the list, where the failure
    /// stays with its reason until it is dismissed.
    pub(crate) fn report_failed_operation(&self, message: &str) {
        let window = self.downgrade();
        self.show_toast_with_button(message, &tr!("Details"), move || {
            if let Some(window) = window.upgrade() {
                window.show_operations();
            }
        });
    }
}

impl View {
    /// The rows built again: an operation came, went, or changed state.
    fn rebuild(self: &Rc<Self>) {
        // Only where the rows would come out otherwise: the operations, and which buttons
        // each row has. An operation that merely starts changes neither, and rows built
        // again under an open list took the keyboard out of it — and, read between the
        // two, the list held nothing.
        let shape: Vec<(operations::Id, u8)> = operations::all()
            .iter()
            .map(|operation| (operation.id, row_kind(&operation.state())))
            .collect();
        let built: Vec<(operations::Id, u8)> =
            self.rows.borrow().iter().map(|row| (row.operation.id, row.kind)).collect();
        if shape == built && !shape.is_empty() {
            self.refresh();
            return;
        }
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let mut rows = Vec::new();
        for (index, operation) in operations::all().into_iter().enumerate() {
            if index > 0 {
                self.list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
            rows.push(self.row(&operation));
        }
        // With nothing left in it, the open list closes. There is nothing to read there, and the
        // keyboard was dead under it: GTK leaves the focus on a row's button that is gone when
        // there is no other to move it to, and then even Escape goes nowhere.
        if rows.is_empty()
            && let Some(window) = self.window.upgrade()
        {
            window.imp().operations_button.popdown();
        }
        *self.rows.borrow_mut() = rows;
        self.refresh();
    }

    fn row(&self, operation: &Rc<Operation>) -> Row {
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 6);
        outer.set_margin_top(10);
        outer.set_margin_bottom(10);
        outer.set_margin_start(12);
        outer.set_margin_end(12);

        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let title = gtk::Label::new(Some(&operation.title));
        title.set_halign(gtk::Align::Start);
        title.set_hexpand(true);
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        top.append(&title);

        let state = operation.state();
        let waiting = matches!(state, State::Waiting);
        let failed = matches!(state, State::Ended(OperationOutcome::Failed(_)));

        // A deletion has no window to bring back, nor a putting back from the wastebasket:
        // this row is all of it.
        let details = operation.kind.carries_data().then(|| {
            let window = self.window.clone();
            self.action_button(
                operation,
                "view-more-horizontal-symbolic",
                &tr!("Details"),
                move |operation| {
                    if let Some(window) = window.upgrade() {
                        // Back in front: the window it had before it was sent to the background.
                        window.imp().operations_button.popdown();
                        crate::progress_dialog::present_operation_window(&window, operation);
                    }
                },
            )
        });
        let pause = self.action_button(
            operation,
            "media-playback-pause-symbolic",
            &tr!("Pause"),
            |operation| {
                operation.set_paused(!operation.is_paused());
            },
        );
        let start_now = self.action_button(
            operation,
            "media-skip-forward-symbolic",
            &tr!("Start now"),
            |operation| {
                operation.start_now();
            },
        );
        let cancel = self.action_button(
            operation,
            "process-stop-symbolic",
            &tr!("Cancel the operation"),
            |operation| {
                operation.cancel();
            },
        );
        let dismiss = self.action_button(
            operation,
            "window-close-symbolic",
            &tr!("Remove from the list"),
            |operation| {
                operations::dismiss(operation.id);
            },
        );
        if failed {
            if let Some(details) = &details {
                top.append(details);
            }
            top.append(&dismiss);
        } else if waiting {
            top.append(&start_now);
            top.append(&cancel);
        } else {
            if let Some(details) = &details {
                top.append(details);
            }
            top.append(&pause);
            top.append(&cancel);
        }
        outer.append(&top);

        let bar = gtk::ProgressBar::new();
        bar.set_visible(!failed);
        outer.append(&bar);

        let status = gtk::Label::new(None);
        status.set_halign(gtk::Align::Start);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        status.add_css_class("caption");
        status.add_css_class("numeric");
        outer.append(&status);

        self.list.append(&outer);
        Row { operation: operation.clone(), kind: row_kind(&state), bar, status, pause }
    }

    /// A flat button with an icon, named after what it does and to which operation — its
    /// tooltip says the first, a screen reader hears both.
    fn action_button(
        &self,
        operation: &Rc<Operation>,
        icon: &str,
        what: &str,
        act: impl Fn(&Rc<Operation>) + 'static,
    ) -> gtk::Button {
        let button = gtk::Button::from_icon_name(icon);
        button.add_css_class("flat");
        button.add_css_class("circular");
        button.set_valign(gtk::Align::Center);
        button.set_tooltip_text(Some(what));
        button.update_property(&[gtk::accessible::Property::Label(&tr!(
            "a button and the operation it acts on" => "{}: {}",
            what,
            &operation.title
        ))]);
        let operation = Rc::downgrade(operation);
        button.connect_clicked(move |_| {
            if let Some(operation) = operation.upgrade() {
                act(&operation);
            }
        });
        button
    }

    /// The figures, and the button.
    fn refresh(self: &Rc<Self>) {
        for row in self.rows.borrow().iter() {
            let operation = &row.operation;
            match operation.fraction() {
                Some(fraction) if !matches!(operation.state(), State::Waiting) => {
                    row.bar.set_fraction(fraction)
                }
                _ => row.bar.set_fraction(0.0),
            }
            let (text, wrong) = operation.status_line();
            row.status.set_text(&text);
            if wrong {
                row.status.remove_css_class("dim-label");
                row.status.add_css_class("error");
            } else {
                row.status.remove_css_class("error");
                row.status.add_css_class("dim-label");
            }
            let paused = operation.is_paused();
            row.pause.set_icon_name(if paused {
                "media-playback-start-symbolic"
            } else {
                "media-playback-pause-symbolic"
            });
            let what = if paused { tr!("Resume") } else { tr!("Pause") };
            row.pause.set_tooltip_text(Some(&what));
            row.pause.update_property(&[gtk::accessible::Property::Label(&tr!(
                "a button and the operation it acts on" => "{}: {}",
                what,
                &operation.title
            ))]);
        }
        self.sync_button();
    }

    /// Whether the button shows, and what: the ring while something has been going on
    /// for a moment, a tick for a while once all is done, a warning while a failure is in
    /// the list.
    fn sync_button(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else { return };
        let button = window.imp().operations_button.get();
        let all = operations::all();
        let now = Instant::now();
        let going = all.iter().any(|operation| match operation.state() {
            State::Waiting => true,
            State::Running { since } => now.duration_since(since) >= SHOWN_AFTER,
            State::Ended(_) => false,
        });
        let unfinished = all.iter().any(|operation| operation.is_unfinished());
        let failed = all.iter().any(|operation| {
            matches!(operation.state(), State::Ended(OperationOutcome::Failed(_)))
        });

        let look = if going || (unfinished && self.look.get() == Look::Ring) {
            Look::Ring
        } else if unfinished {
            // Not shown yet, and nothing to show: a moment more.
            Look::Hidden
        } else if failed {
            Look::Failed
        } else if self.look.get() == Look::Ring || self.look.get() == Look::Done {
            let since = self.done_since.get().unwrap_or(now);
            self.done_since.set(Some(since));
            if now.duration_since(since) < DONE_FOR {
                if !self.done_timer.replace(true) {
                    let view = Rc::downgrade(self);
                    let left = DONE_FOR - now.duration_since(since);
                    glib::timeout_add_local_once(left + Duration::from_millis(20), move || {
                        if let Some(view) = view.upgrade() {
                            view.done_timer.set(false);
                            view.sync_button();
                        }
                    });
                }
                Look::Done
            } else {
                Look::Hidden
            }
        } else {
            Look::Hidden
        };
        if look != Look::Done {
            self.done_since.set(None);
        }
        self.look.set(look);

        match look {
            Look::Hidden => {
                button.popdown();
                button.set_visible(false);
            }
            Look::Ring => {
                self.fraction.set(operations::overall_fraction());
                self.stack.set_visible_child(&self.ring);
                self.ring.queue_draw();
                button.set_visible(true);
            }
            Look::Done => {
                self.icon.set_icon_name(Some("object-select-symbolic"));
                self.stack.set_visible_child(&self.icon);
                button.set_visible(true);
            }
            Look::Failed => {
                self.icon.set_icon_name(Some("dialog-warning-symbolic"));
                self.stack.set_visible_child(&self.icon);
                button.set_visible(true);
            }
        }
        // What a screen reader says of the button, and what the tests read.
        let said = match look {
            Look::Ring => match self.fraction.get() {
                Some(fraction) => tr!("{}% done", (fraction * 100.0).round() as u32),
                None => tr!("Preparing..."),
            },
            Look::Done => tr!("All operations are done"),
            Look::Failed => tr!("An operation failed"),
            Look::Hidden => String::new(),
        };
        button.update_property(&[gtk::accessible::Property::Description(&said)]);
        button.set_tooltip_text(
            Some(&said).filter(|said| !said.is_empty()).map(|said| said.as_str()),
        );
    }
}

/// The ring: a faint circle, and over it the part done as a slice from the top, clockwise —
/// in the colour of the text, so it reads on a light header bar and a dark one alike.
fn draw_ring(
    area: &gtk::DrawingArea,
    cairo: &gtk::cairo::Context,
    width: i32,
    height: i32,
    fraction: Option<f64>,
) {
    let color = area.color();
    let (red, green, blue) =
        (f64::from(color.red()), f64::from(color.green()), f64::from(color.blue()));
    let (x, y) = (f64::from(width) / 2.0, f64::from(height) / 2.0);
    let radius = x.min(y) - 1.0;
    cairo.set_source_rgba(red, green, blue, 0.25 * f64::from(color.alpha()));
    cairo.arc(x, y, radius, 0.0, std::f64::consts::TAU);
    let _ = cairo.fill();
    if let Some(fraction) = fraction.filter(|fraction| *fraction > 0.0) {
        let start = -std::f64::consts::FRAC_PI_2;
        cairo.set_source_rgba(red, green, blue, f64::from(color.alpha()));
        cairo.move_to(x, y);
        cairo.arc(x, y, radius, start, start + fraction.min(1.0) * std::f64::consts::TAU);
        cairo.close_path();
        let _ = cairo.fill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Stop and Close" closes once everything has stopped, stays where something failed
    /// on the way, and asks — once — only after a while.
    #[test]
    fn stopping_closes_when_all_have_stopped_and_asks_once_after_a_while() {
        let soon = Duration::from_secs(1);
        let late = STOPPING_ASKS_AFTER;
        assert_eq!(stopping(0, false, false, soon, false), Stopping::Close);
        assert_eq!(stopping(0, false, true, soon, false), Stopping::Show);
        assert_eq!(stopping(0, false, true, late, true), Stopping::Show);
        assert_eq!(stopping(1, false, false, soon, false), Stopping::Wait);
        assert_eq!(stopping(1, false, false, late, false), Stopping::Ask);
        assert_eq!(stopping(1, false, false, late, true), Stopping::Wait);
        assert_eq!(stopping(2, false, true, late * 10, true), Stopping::Wait);
        // One of them ended with something to say.
        assert_eq!(stopping(0, true, false, late, false), Stopping::Wait);
        assert_eq!(stopping(1, true, false, late, false), Stopping::Wait);
    }

    /// What is begun a moment ago is waited for, and what takes longer is asked about: at once
    /// where the button shows it already.
    #[test]
    fn closing_asks_only_about_what_has_been_going_for_a_moment() {
        let now = Duration::ZERO;
        assert_eq!(closing(0, false, false, false, now), Closing::Close);
        assert_eq!(closing(1, false, true, false, now), Closing::Ask);
        assert_eq!(closing(1, false, false, false, now), Closing::Wait);
        assert_eq!(closing(1, false, false, true, now), Closing::Wait);
        assert_eq!(closing(1, false, false, false, SHOWN_AFTER), Closing::Ask);
        assert_eq!(closing(0, false, false, true, SHOWN_AFTER / 2), Closing::Stay);
    }

    /// An operation over but for the question it ends in is waited for too, and nothing else is
    /// asked over that question.
    #[test]
    fn closing_waits_for_the_answer_to_what_an_operation_ends_in() {
        assert_eq!(closing(0, true, false, false, SHOWN_AFTER), Closing::Wait);
        assert_eq!(closing(0, true, false, true, SHOWN_AFTER), Closing::Wait);
        assert_eq!(closing(1, true, true, false, SHOWN_AFTER), Closing::Wait);
    }
}
