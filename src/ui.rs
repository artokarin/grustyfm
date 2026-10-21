// SPDX-License-Identifier: GPL-3.0-or-later

//! Widget-building helpers shared by every hand-built dialog in the application.
//!
//! Free functions over `&impl IsA<gtk::Window>` rather than `impl AppWindow`, and that is
//! the whole point of the module. `AppWindow::show_toast` is a private method and
//! `show_error_dialog` an associated function on the same type, while `app` already
//! depends on `file_panel` — so a panel could reach neither without inverting the
//! dependency. That is why [`crate::file_panel::volumes`] and
//! [`crate::file_panel::connect`] grew `AlertDialog`s of their own. This module is the
//! one place both layers can reach.
//!
//! It is the first module in the interface layer that is not an `impl AppWindow` block.
//!
//! **`mod ui;` in `main.rs` is load-bearing**, and not only for compilation: `po/update.sh`
//! extracts the Rust strings with `xtr`, which walks the module graph from `main.rs`, so a
//! module nothing declares loses its translations silently.

use gtk::prelude::*;
use gtk::{gio, AlertDialog, Orientation};
use std::cell::Cell;
use tr::tr;

/// The margin every dialog puts around its contents.
const CONTENT_MARGIN: i32 = 20;

/// The margin inside a framed group.
///
/// The dialogs used to carry two conventions — 8/12 in the copy options, 12/16 in the
/// conflict and progress windows — with nothing to choose between them. One constant
/// settles it at the more common pair, so every group is padded alike.
const FRAME_MARGIN_VERTICAL: i32 = 12;
const FRAME_MARGIN_HORIZONTAL: i32 = 16;

/// Tells the user that something went wrong, with one button to acknowledge it.
///
/// Generic over the parent so a dialog can parent another dialog: an error raised from
/// inside the rename window belongs to that window, not to the one behind it.
pub fn error_dialog(parent: &impl IsA<gtk::Window>, title: &str, message: &str) {
    let dialog = AlertDialog::builder()
        .modal(true)
        .message(title)
        .detail(message)
        .buttons(vec![tr!("OK")])
        .default_button(0)
        .build();

    dialog.choose(Some(parent), gio::Cancellable::NONE, |_result| {
        // The dialog closes by itself.
    });
}

/// A modal dialog window, transient for `parent`.
pub fn dialog_window(
    parent: &impl IsA<gtk::Window>,
    title: &str,
    width: i32,
    height: i32,
) -> gtk::Window {
    gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title(title)
        .default_width(width)
        .default_height(height)
        .resizable(false)
        .build()
}

/// The vertical box a dialog puts its contents in, margins already set.
pub fn content_box() -> gtk::Box {
    let content = gtk::Box::new(Orientation::Vertical, 12);
    content.set_margin_top(CONTENT_MARGIN);
    content.set_margin_bottom(CONTENT_MARGIN);
    content.set_margin_start(CONTENT_MARGIN);
    content.set_margin_end(CONTENT_MARGIN);
    content
}

/// The row a dialog puts its buttons in, pushed to the trailing edge.
pub fn button_row() -> gtk::Box {
    let buttons = gtk::Box::new(Orientation::Horizontal, 6);
    buttons.set_halign(gtk::Align::End);
    buttons
}

/// A titled group around `child`, with the inner margins the dialogs all use.
///
/// The child is wrapped rather than given the margins directly, so a caller can hand in
/// a widget it did not build.
pub fn framed(title: &str, child: &impl IsA<gtk::Widget>) -> gtk::Frame {
    child.set_margin_top(FRAME_MARGIN_VERTICAL);
    child.set_margin_bottom(FRAME_MARGIN_VERTICAL);
    child.set_margin_start(FRAME_MARGIN_HORIZONTAL);
    child.set_margin_end(FRAME_MARGIN_HORIZONTAL);

    let frame = gtk::Frame::new(Some(title));
    frame.set_child(Some(child));
    frame
}

/// Wraps a callback so that only the first answer reaches it.
///
/// What this is for: a dialog whose callback carries the state of an operation has to be
/// answered exactly once. Every button answers and then closes the window, and the window
/// closing is itself an answer — so without this, wiring `close_request` to send
/// `Cancel` would fire a second time on top of the button that had just been pressed, and
/// a double click on a button would start the operation twice.
///
/// `Fn` rather than `FnOnce` because that is what `connect_clicked` and
/// `connect_close_request` take; the `Cell` is what makes it answer once anyway. Main
/// thread only, which is where every GTK callback runs.
pub fn answer_once<T: 'static>(callback: impl Fn(T) + 'static) -> impl Fn(T) {
    let answered = Cell::new(false);
    move |value: T| {
        if answered.replace(true) {
            return;
        }
        callback(value);
    }
}

/// Whether the key being handled is `key` with exactly `modifiers` held, on any layout.
///
/// Comparing the keyval a controller hands over is not enough for a chord: it is the keyval
/// of the layout in use, so with a Russian one active Ctrl+L arrives as Ctrl+Д and matches
/// nothing. `gdk_key_event_matches` checks the physical key against every layout, which is
/// how GTK's own shortcuts work wherever the user has switched to.
pub fn is_chord(
    controller: &gtk::EventControllerKey,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    controller
        .current_event()
        .and_then(|event| event.downcast::<gtk::gdk::KeyEvent>().ok())
        .is_some_and(|event| event.matches(key, modifiers) == gtk::gdk::KeyMatch::Exact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    /// The property the conflict dialog depends on: the window closing behind a button
    /// that was already pressed must not answer a second time.
    #[test]
    fn answer_once_passes_the_first_answer_and_swallows_the_rest() {
        let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorder = Rc::clone(&seen);
        let answer = answer_once(move |value: u32| recorder.borrow_mut().push(value));

        answer(1);
        answer(2);
        answer(3);

        assert_eq!(*seen.borrow(), vec![1]);
    }

    #[test]
    fn answer_once_calls_nothing_until_it_is_answered() {
        let seen = Rc::new(Cell::new(0));
        let recorder = Rc::clone(&seen);
        let _answer = answer_once(move |_: ()| recorder.set(recorder.get() + 1));

        assert_eq!(seen.get(), 0);
    }
}
