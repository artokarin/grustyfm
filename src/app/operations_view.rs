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
        ring.set_draw_func(move |area, cairo, width, height| draw_ring(area, cairo, width, height, shown.get()));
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
        // Closed, the list gives the keyboard back to the panel, not to its button: the
        // keys of a two-panel file manager are the list's. Not when it went to a window
        // the list opened — the details — or to somewhere the user chose.
        popover.connect_closed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                glib::idle_add_local_once(glib::clone!(
                    #[weak]
                    window,
                    move || {
                        let button = window.imp().operations_button.get();
                        let lost = GtkWindowExt::focus(&window)
                            .is_none_or(|focus| focus == *button.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&button));
                        if lost {
                            window.active_panel().focus_cursor();
                        }
                    }
                ));
            }
        ));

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
            true
        });
    }

    /// Opens the list: a failure's toast and a notification lead here.
    pub(crate) fn show_operations(&self) {
        let button = self.imp().operations_button.get();
        if operations::all().is_empty() {
            return;
        }
        button.set_visible(true);
        button.popup();
    }

    /// The window an operation's end is reported in: the one it began in while that is
    /// still there, else another of the application's — `activate` may have built a second,
    /// and the first closed meanwhile. `None` when there is none.
    pub(crate) fn reporting_window(began_in: &gtk::ApplicationWindow) -> Option<AppWindow> {
        let alive = |window: &AppWindow| !window.imp().disposed.get();
        began_in.downcast_ref::<AppWindow>().filter(|window| alive(window)).cloned().or_else(|| {
            gio::Application::default()
                .and_downcast::<gtk::Application>()?
                .windows()
                .into_iter()
                .filter_map(|window| window.downcast::<AppWindow>().ok())
                .find(alive)
        })
    }

    /// The last window closing while operations are unfinished asks first: closed, it
    /// takes them with it. Another window keeps them going, and asks nothing.
    pub(super) fn close_requested(&self) -> glib::Propagation {
        let others = self
            .application()
            .map(|application| application.windows().len() > 1)
            .unwrap_or(false);
        if self.imp().closing_anyway.get() || others || operations::unfinished() == 0 {
            return glib::Propagation::Proceed;
        }
        let dialog = adw::AlertDialog::new(
            Some(&tr!("File operations are still going on")),
            Some(&tr!("If the window is closed, they are stopped, and what is half written is removed.")),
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
        glib::Propagation::Stop
    }

    /// Stops every operation, and closes the window once they have stopped — each cleans
    /// up what it was writing as it goes, and the process ending first would leave that
    /// behind — or after five seconds, whatever is still going.
    fn stop_operations_and_close(&self) {
        operations::cancel_all();
        let window = self.downgrade();
        let deadline = Instant::now() + Duration::from_secs(5);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(window) = window.upgrade() else { return glib::ControlFlow::Break };
            if operations::unfinished() > 0 && Instant::now() < deadline {
                return glib::ControlFlow::Continue;
            }
            window.imp().closing_anyway.set(true);
            window.close();
            glib::ControlFlow::Break
        });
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
        let built: Vec<(operations::Id, u8)> = self
            .rows
            .borrow()
            .iter()
            .map(|row| (row.operation.id, row.kind))
            .collect();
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

        let window = self.window.clone();
        let details = self.action_button(operation, "view-more-horizontal-symbolic", &tr!("Details"), move |operation| {
            if let Some(window) = window.upgrade() {
                window.imp().operations_button.popdown();
                crate::progress_dialog::present_operation_window(
                    &window,
                    operation,
                    crate::progress_dialog::Shown::Details,
                );
            }
        });
        let pause = self.action_button(operation, "media-playback-pause-symbolic", &tr!("Pause"), |operation| {
            operation.set_paused(!operation.is_paused());
        });
        let start_now = self.action_button(operation, "media-skip-forward-symbolic", &tr!("Start now"), |operation| {
            operation.start_now();
        });
        let cancel = self.action_button(operation, "process-stop-symbolic", &tr!("Cancel the operation"), |operation| {
            operation.cancel();
        });
        let dismiss = self.action_button(operation, "window-close-symbolic", &tr!("Remove from the list"), |operation| {
            operations::dismiss(operation.id);
        });
        if failed {
            top.append(&details);
            top.append(&dismiss);
        } else if waiting {
            top.append(&start_now);
            top.append(&cancel);
        } else {
            top.append(&details);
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
                Some(fraction) if !matches!(operation.state(), State::Waiting) => row.bar.set_fraction(fraction),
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
            row.pause.set_icon_name(if paused { "media-playback-start-symbolic" } else { "media-playback-pause-symbolic" });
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
        let failed = all
            .iter()
            .any(|operation| matches!(operation.state(), State::Ended(OperationOutcome::Failed(_))));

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
        button.set_tooltip_text(Some(&said).filter(|said| !said.is_empty()).map(|said| said.as_str()));
    }
}

/// The ring: a faint circle, and over it the part done as a slice from the top, clockwise —
/// in the colour of the text, so it reads on a light header bar and a dark one alike.
fn draw_ring(area: &gtk::DrawingArea, cairo: &gtk::cairo::Context, width: i32, height: i32, fraction: Option<f64>) {
    let color = area.color();
    let (red, green, blue) = (f64::from(color.red()), f64::from(color.green()), f64::from(color.blue()));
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
