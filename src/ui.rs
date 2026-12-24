// SPDX-License-Identifier: GPL-3.0-or-later

//! Widget-building helpers shared by every hand-built dialog in the application.
//!
//! Free functions over `&impl IsA<gtk::Window>` rather than `impl AppWindow`, and that is
//! the whole point of the module. `AppWindow::show_toast` is a private method and
//! `show_error_dialog` an associated function on the same type, while `app` already
//! depends on `file_panel` — so a panel could reach neither without inverting the
//! dependency. That is why [`crate::file_panel::volumes`] and
//! [`crate::file_panel::connect`] grew questions of their own. This module is the one
//! place both layers can reach.
//!
//! It is the first module in the interface layer that is not an `impl AppWindow` block.
//!
//! **`mod ui;` in `main.rs` is load-bearing**, and not only for compilation: `po/update.sh`
//! extracts the Rust strings with `xtr`, which walks the module graph from `main.rs`, so a
//! module nothing declares loses its translations silently.

use gtk::prelude::*;
use gtk::{Orientation, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::Cell;
use std::rc::Rc;
use tr::tr;

/// What a program started from `widget` is launched with: its display's launch context,
/// which hands the program an activation token. On Wayland the compositor brings a new
/// window up in front only with one, and without it may open it behind ours.
pub fn launch_context(widget: &impl IsA<gtk::Widget>) -> gio::AppLaunchContext {
    widget.display().app_launch_context().upcast()
}

/// Has `popover`, closed, give the keyboard back by `back`, not to `owner`, the button it
/// hangs from: the keys of a two-panel file manager are the list's, and GTK leaves them on
/// the button, where the arrows went from button to button.
///
/// Not when the keyboard went to a window or a dialog opened from the popover, or to
/// somewhere the user chose. Lost is also what is on a button no longer in the window, its row
/// gone while the popover was open: GTK 4.14 left it there for good, and no key did anything
/// after that.
pub fn keyboard_back(
    popover: &impl IsA<gtk::Popover>,
    owner: &impl IsA<gtk::Widget>,
    back: impl Fn() + 'static,
) {
    let owner = owner.upcast_ref::<gtk::Widget>().downgrade();
    let back = Rc::new(back);
    popover.connect_closed(move |_| {
        let owner = owner.clone();
        let back = Rc::clone(&back);
        // Not from inside the signal: an item that closed it is still being clicked, and GTK
        // gives the keyboard to the button after it.
        glib::idle_add_local_once(move || {
            let Some(owner) = owner.upgrade() else { return };
            let Some(root) = owner.root() else { return };
            let lost = root.focus().is_none_or(|focus| {
                focus == owner || focus.is_ancestor(&owner) || !focus.is_mapped()
            });
            if lost {
                back();
            }
        });
    });
}

/// The margin every dialog puts around its contents.
const CONTENT_MARGIN: i32 = 20;

/// The margin inside a framed group.
///
/// The dialogs used to carry two conventions — 8/12 in the copy options, 12/16 in the
/// conflict and progress windows — with nothing to choose between them. One constant
/// settles it at the more common pair, so every group is padded alike.
const FRAME_MARGIN_VERTICAL: i32 = 12;
const FRAME_MARGIN_HORIZONTAL: i32 = 16;

/// A question of libadwaita's, with the answers yet to be added, which **answers however it is
/// closed**.
///
/// Every question is made here, and `clippy.toml` refuses one made anywhere else. In a window of
/// its own — which is how it is shown over a window that is no `AdwWindow`, ours — libadwaita
/// said nothing of its being closed by Escape or by the window manager until 1.6.6: neither
/// `closed` nor `response`, where Ubuntu 24.04 has 1.5.0. Whatever waited for the answer waited
/// for good: Escape at "Undo the copy?" left the undo unfinished, and with it Ctrl+Z refused
/// until the application was started anew. So one gone with no answer gives its close response
/// here.
///
/// Looked at once the main loop is idle: a button closes the question first and answers then.
///
/// What is to have the keyboard is named **before** the question is shown, with `set_focus`:
/// named after, libadwaita 1.5.0 looks for a widget that a dialog in a window of its own does
/// not have, and a `Gtk-CRITICAL` goes to the log each time.
#[allow(clippy::disallowed_methods)]
pub fn question(heading: &str, body: &str) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body).filter(|body| !body.is_empty()));
    let answered = Rc::new(Cell::new(false));
    let noted = Rc::clone(&answered);
    dialog.connect_response(None, move |_, _| noted.set(true));
    dialog.connect_unmap(move |dialog| {
        let (dialog, answered) = (dialog.clone(), Rc::clone(&answered));
        glib::idle_add_local_once(move || {
            if !answered.get() && !dialog.is_mapped() {
                respond(&dialog, &dialog.close_response());
            }
        });
    });
    dialog
}

/// Has a question that holds `content` be wide enough for paths: libadwaita gives one the width
/// its answers take, and a path in that showed its end alone.
pub fn widen(content: &impl IsA<gtk::Widget>) {
    content.set_size_request(440, -1);
}

/// A question that **stays up while its answer is carried out** — a server being connected, a
/// folder made — so that what was typed is there still when that fails. `content` is what is
/// filled in. It goes by its close response, given for Escape and for the window manager's X as
/// well, or when told to: [`close_form`].
///
/// libadwaita has one property for this, `can-close`: with it off, a button gives its response
/// and the dialog stays. But Escape and the X then make a `close-attempt` and nothing more, and
/// a button makes one too, before its response. So an attempt that no response has followed by
/// the time the main loop is idle is answered here with the close response.
pub fn form(heading: &str, body: &str, content: &impl IsA<gtk::Widget>) -> adw::AlertDialog {
    let dialog = question(heading, body);
    widen(content);
    dialog.set_extra_child(Some(content));
    dialog.set_can_close(false);
    let answered = Rc::new(Cell::new(false));
    let noted = Rc::clone(&answered);
    dialog.connect_response(None, move |dialog, response| {
        noted.set(true);
        if response == dialog.close_response() {
            close_form(dialog);
        }
    });
    dialog.connect_close_attempt(move |dialog| {
        answered.set(false);
        let (dialog, answered) = (dialog.clone(), Rc::clone(&answered));
        glib::idle_add_local_once(move || {
            if !answered.get() && dialog.is_mapped() {
                respond(&dialog, &dialog.close_response());
            }
        });
    });
    dialog
}

/// Takes down a [`form`]. Only one still shown: libadwaita 1.5.0 keeps a pointer to the window it
/// had.
pub fn close_form(dialog: &adw::AlertDialog) {
    if dialog.is_mapped() {
        dialog.force_close();
    }
}

/// Has `dialog` give `response`, as if its button had been pressed.
fn respond(dialog: &adw::AlertDialog, response: &str) {
    let detail = glib::Quark::from_str(response);
    dialog.emit_by_name_with_details::<()>("response", detail, &[&response]);
}

/// Whether a modal window of ours other than `except` is up: a question or a message the user
/// has yet to answer, or a dialog they are busy with.
pub fn modal_up(except: Option<&gtk::Window>) -> bool {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
        .any(|window| window.is_visible() && window.is_modal() && Some(&window) != except)
}

/// Tells the user that something went wrong, with one button to acknowledge it.
///
/// libadwaita's question, as every question here is: GTK's `AlertDialog` was a third kind
/// beside it and the hand-built forms. Its parent may be any widget — a dialog's own, so
/// that an error raised from inside a window belongs to that window, not to the one behind.
pub fn error_dialog(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    message: &str,
) -> adw::AlertDialog {
    let dialog = question(title, message);
    dialog.add_response("ok", &tr!("OK"));
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("ok");
    dialog.present(Some(parent));
    dialog
}

/// A toast that says `message` as it is.
///
/// Every toast is made here, and `clippy.toml` refuses one made anywhere else: libadwaita
/// reads a toast's title as markup unless told not to, and a message with a file's name in it
/// is no markup. One about `R&D` came up empty, and `<b>.txt` lost its name.
#[allow(clippy::disallowed_methods)]
pub fn toast(message: &str) -> adw::Toast {
    adw::Toast::builder().title(message).use_markup(false).build()
}

/// Has Escape close `window`, as its X does. Every window here but the main one has it: a question
/// is closed by Escape by itself, and a window that was not looked as if it had hung.
///
/// Whatever has the keyboard sees the key first, so Escape takes down a menu open in the window
/// before the window. A search field keeps it for itself: its `stop-search` has to close too.
pub fn close_on_escape(window: &(impl IsA<gtk::Window> + IsA<gtk::Widget>)) {
    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);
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

/// One row of [`short_list`]: an icon, a name, and something dim said after it.
#[derive(Clone, Debug)]
pub struct ListRow {
    pub icon: &'static str,
    pub text: String,
    pub detail: Option<String>,
}

/// How many rows a short list is made tall enough for; more scroll.
const ROWS_SHOWN: usize = 6;

/// What a row of a `GtkListView` adds to what it holds: Adwaita's 2 px of padding above
/// and below, and the separator's 1 px.
const ROW_FRAME: i32 = 5;

/// A list of what a question is about — the files a permanent deletion takes, the files a
/// merge finds already there — as many rows as [`ROWS_SHOWN`] before it scrolls.
///
/// A `GtkListView`, so that Ctrl+A over thousands of files builds a screenful of rows and
/// not thousands. Its height is a row measured beforehand: a list view's natural height is
/// a guess made before any row exists (the checksum window's lesson).
pub fn short_list(rows: Vec<ListRow>) -> gtk::ScrolledWindow {
    let count = rows.len();
    let store = gio::ListStore::new::<gtk::glib::BoxedAnyObject>();
    let objects: Vec<gtk::glib::BoxedAnyObject> =
        rows.into_iter().map(gtk::glib::BoxedAnyObject::new).collect();
    store.splice(0, 0, &objects);

    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        item.set_child(Some(&list_row()));
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let (Some(row), Some(object)) = (
            item.child().and_downcast::<gtk::Box>(),
            item.item().and_downcast::<gtk::glib::BoxedAnyObject>(),
        ) else {
            return;
        };
        bind_list_row(&row, &object.borrow::<ListRow>());
    });

    let view = gtk::ListView::builder()
        .model(&gtk::NoSelection::new(Some(store)))
        .factory(&factory)
        .show_separators(true)
        // One stop of Tab, the arrows going over the rows: by default Tab went from row to
        // row, and the buttons after four hundred files were four hundred presses away.
        .tab_behavior(gtk::ListTabBehavior::Item)
        .build();
    view.set_focusable(false);

    let sample = list_row();
    bind_list_row(
        &sample,
        &ListRow { icon: "folder-symbolic", text: "Xg".into(), detail: Some("Xg".into()) },
    );
    let (_, height, _, _) = sample.measure(Orientation::Vertical, -1);
    let shown = count.min(ROWS_SHOWN) as i32;

    let scroller = gtk::ScrolledWindow::builder()
        .child(&view)
        .hscrollbar_policy(gtk::PolicyType::Never)
        // With nothing to scroll there is no bar: hidden, it still has the list at least as
        // tall as itself, and under a single row there was room for another.
        .vscrollbar_policy(if count > ROWS_SHOWN {
            gtk::PolicyType::Automatic
        } else {
            gtk::PolicyType::External
        })
        .min_content_height(shown * (height + ROW_FRAME))
        .build();
    scroller.add_css_class("card");
    scroller.set_overflow(gtk::Overflow::Hidden);
    scroller.set_focusable(false);
    scroller
}

fn list_row() -> gtk::Box {
    let row = gtk::Box::builder()
        .spacing(8)
        .margin_start(10)
        .margin_end(10)
        .margin_top(4)
        .margin_bottom(4)
        .build();
    row.append(&gtk::Image::new());
    let name = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .hexpand(true)
        .build();
    row.append(&name);
    // Cut short rather than let widen the dialog: an error's own words may be a long sentence.
    let detail = gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::End).build();
    detail.add_css_class("dim-label");
    row.append(&detail);
    row
}

fn bind_list_row(row: &gtk::Box, list_row: &ListRow) {
    let mut child = row.first_child();
    if let Some(icon) = child.as_ref().and_then(|widget| widget.downcast_ref::<gtk::Image>()) {
        icon.set_icon_name(Some(list_row.icon));
    }
    child = child.and_then(|widget| widget.next_sibling());
    if let Some(name) = child.as_ref().and_then(|widget| widget.downcast_ref::<gtk::Label>()) {
        name.set_text(&list_row.text);
    }
    child = child.and_then(|widget| widget.next_sibling());
    if let Some(detail) = child.as_ref().and_then(|widget| widget.downcast_ref::<gtk::Label>()) {
        detail.set_text(list_row.detail.as_deref().unwrap_or(""));
        detail.set_visible(list_row.detail.is_some());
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
