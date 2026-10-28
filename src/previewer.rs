// SPDX-License-Identifier: GPL-3.0-or-later

//! The external file previewer: GNOME Sushi, reached over D-Bus.
//!
//! Sushi is a D-Bus service, not a library and not a plugin: it is asked to show a file
//! and it puts up its own window. That is the GNOME way of extending a file manager, and
//! it is why this module needs nothing but a bus connection.
//!
//! **The interface is `org.gnome.NautilusPreviewer2`, not the one the shipped `sushi`
//! command-line tool uses.** Sushi exports both on the same object path, and its README
//! says outright that applications are to call the second. The first takes an X11 window
//! id as an `i` and formats `"x11:%d"` out of it internally, which is meaningless under
//! Wayland.
//!
//! **`ShowFile` has two signatures, and the call tries the newer one first.** Sushi 50
//! (Ubuntu 26.04) added an activation token, `(ssbs)`, and dropped the three-argument
//! form — GDBus checks the arguments against the introspection data and refuses `(ssb)`
//! with `InvalidArgs`, which is how F3 fell back to the built-in viewer on every file
//! after the upgrade. Sushi 46 (24.04) refuses `(ssbs)` the same way, so that error, and
//! only that one, gets the call again in the older form.
//!
//! Unlike every other kind of I/O in this application, these calls do not go to the
//! thread pool: `g_dbus_connection_call` is already asynchronous and drives itself from
//! the main loop, so its callback arrives on the main thread and does not have to be
//! `Send`. That is what lets the error path below touch widgets directly.

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::path::Path;
use tracing::{debug, warn};

const BUS_NAME: &str = "org.gnome.NautilusPreviewer";
const OBJECT_PATH: &str = "/org/gnome/NautilusPreviewer";
const INTERFACE: &str = "org.gnome.NautilusPreviewer2";

/// The bus's own name, path and interface all happen to be spelled the same.
const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

/// Long enough for the service to be activated from cold, short enough that a broken
/// installation does not leave F3 without an answer. The D-Bus default of 25 seconds is
/// too long to keep the user waiting for a fallback that is already decided.
const CALL_TIMEOUT_MS: i32 = 10_000;

/// The window the preview should attach itself to.
///
/// Empty means "none": the preview comes up as an independent window. The format Sushi
/// wants is `"x11:<xid>"` or `"wayland:<token>"`, and GTK4 hands out neither from safe
/// Rust — the first needs `gdk4-x11`, the second an asynchronous handle export. Sushi's
/// own launcher passes a window id of 0, i.e. an equally meaningless handle, so this is
/// the behaviour its authors already live with.
const WINDOW_HANDLE: &str = "";

/// Pressing F3 twice on the same file closes the preview, the way the space bar behaves
/// in Nautilus.
const CLOSE_IF_ALREADY_SHOWN: bool = true;

/// Asks the previewer to show `path`.
///
/// `on_error` runs on the main thread, and only when the call fails — the service being
/// absent, failing to start, or refusing the file. It is the caller's cue to fall back
/// to the built-in viewer.
pub fn show_file<F>(
    connection: &gio::DBusConnection,
    display: &gdk::Display,
    path: &Path,
    on_error: F,
) where
    F: FnOnce(glib::Error) + 'static,
{
    let uri = crate::gfile::file(path).uri().to_string();
    debug!(%uri, "Handing the file to the external previewer");

    // Asked for now, while the key press that brought us here is still the latest
    // event: on Wayland the compositor grants focus to a token only for a recent one.
    // Sushi puts it on its window (`set_startup_id`), so the preview comes up in front
    // rather than behind with a "ready" notification. It is what Nautilus 50 passes too:
    // no application, no files.
    let token = display
        .app_launch_context()
        .startup_notify_id(None::<&gio::AppInfo>, &[])
        .map(String::from)
        .unwrap_or_default();

    call_show_file(connection.clone(), uri, Some(token), on_error);
}

/// `ShowFile`, with the activation token when `token` is given (Sushi 50 and later) or
/// in the older three-argument form without it.
fn call_show_file<F>(
    connection: gio::DBusConnection,
    uri: String,
    token: Option<String>,
    on_error: F,
) where
    F: FnOnce(glib::Error) + 'static,
{
    let parameters = show_file_parameters(&uri, token.as_deref());

    connection.clone().call(
        Some(BUS_NAME),
        OBJECT_PATH,
        INTERFACE,
        "ShowFile",
        Some(&parameters),
        Some(glib::VariantTy::UNIT),
        // Not DO_NOT_AUTO_START: activating the service is the whole point, the user
        // will usually not have a preview window open already.
        gio::DBusCallFlags::NONE,
        CALL_TIMEOUT_MS,
        gio::Cancellable::NONE,
        move |result| match result {
            Ok(_) => {}
            // A Sushi older than 50: the first call has started it, so the second one
            // costs a round trip and no activation.
            Err(error) if token.is_some() && error.matches(gio::DBusError::InvalidArgs) => {
                debug!(%error, "The previewer predates the activation token, asking again without it");
                call_show_file(connection, uri, None, on_error);
            }
            Err(error) => {
                warn!(%error, "The external previewer refused the file");
                on_error(error);
            }
        },
    );
}

fn show_file_parameters(uri: &str, token: Option<&str>) -> glib::Variant {
    match token {
        Some(token) => (uri, WINDOW_HANDLE, CLOSE_IF_ALREADY_SHOWN, token).to_variant(),
        None => (uri, WINDOW_HANDLE, CLOSE_IF_ALREADY_SHOWN).to_variant(),
    }
}

/// Whether the previewer is installed, answered on the main thread.
///
/// Asks the bus for the names it *could* activate rather than the ones already running:
/// Sushi is started on demand and is normally not running, but it ships a D-Bus service
/// file, and so does the Flatpak build. Listing does not start it — which matters,
/// because this runs merely from opening the preferences dialog.
pub fn is_available<F>(connection: &gio::DBusConnection, callback: F)
where
    F: FnOnce(bool) + 'static,
{
    connection.call(
        Some(DBUS_NAME),
        DBUS_PATH,
        DBUS_NAME,
        "ListActivatableNames",
        None,
        Some(glib::VariantTy::new("(as)").expect("a literal type string")),
        gio::DBusCallFlags::NONE,
        CALL_TIMEOUT_MS,
        gio::Cancellable::NONE,
        move |result| {
            let available = match result {
                Ok(reply) => reply
                    .child_value(0)
                    .iter()
                    .any(|name| name.str() == Some(BUS_NAME)),
                Err(error) => {
                    // Not being able to ask is not the same as the service being absent,
                    // but it leads to the same place: the built-in viewer.
                    warn!(%error, "Could not ask the bus for activatable names");
                    false
                }
            };

            debug!(available, previewer = BUS_NAME, "External previewer looked up");
            callback(available);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_file_takes_the_token_as_a_fourth_argument_or_none_at_all() {
        let uri = "file:///home/u/a.pdf";
        assert_eq!(show_file_parameters(uri, Some("")).type_().as_str(), "(ssbs)");
        assert_eq!(show_file_parameters(uri, None).type_().as_str(), "(ssb)");
    }
}
