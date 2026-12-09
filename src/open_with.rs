// SPDX-License-Identifier: GPL-3.0-or-later

//! Opening a file in an external program.
//!
//! Nothing here occupies a thread. Both paths hand the work to GLib — an asynchronous
//! launch for the desktop's own handler, a `GSubprocess` for a named editor — and GLib's
//! child watch reaps whatever starts.
//!
//! That is the whole point of the module as it now stands. It used to run
//! `Command::spawn` and then park a worker of the shared thread pool on `child.wait()`
//! for as long as the program lived. The pool is sized to `available_parallelism()` and
//! is the same one that reads directories, copies, deletes and checksums, so a few files
//! left open in an editor exhausted it — and from then on every one of those operations
//! queued up behind the editors, in complete silence.
//!
//! The difference in behaviour between the two entry points is deliberate: a double click
//! on a file asks the desktop what opens it, while F4 goes straight to a text editor.

use gtk::gio;
use gtk::prelude::*;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use tr::tr;
use tracing::{debug, warn};

/// Graphical editors to try when the desktop names no handler for plain text.
///
/// Graphical on purpose, and that is why the list changed. `nano`, `vim` and `emacs`
/// used to be on it: they start perfectly well with no terminal attached, so launching
/// one counted as success while the user saw nothing happen at all.
const EDITORS: [&str; 5] = ["gnome-text-editor", "kate", "gedit", "mousepad", "code"];

/// The content type an editor is looked up by.
const TEXT: &str = "text/plain";

/// Starts `program` on the file.
///
/// The `GSubprocess` handle is dropped straight away and the child is still reaped:
/// GLib's child watch holds a reference of its own until the process exits.
fn spawn_detached(program: &str, file_path: &Path) -> bool {
    // An administrator's place has no path to hand on; its address is all there is, and
    // the editors on the list take one.
    let address = crate::admin::uri_of(file_path).map(OsString::from);
    let argument = address.as_deref().unwrap_or(file_path.as_os_str());
    match gio::Subprocess::newv(
        &[OsStr::new(program), argument],
        gio::SubprocessFlags::NONE,
    ) {
        Ok(_child) => {
            debug!(program, path = %file_path.display(), "Started an external program");
            remember(file_path);
            true
        }
        Err(error) => {
            debug!(program, %error, "Could not start the program");
            false
        }
    }
}

/// Puts what was opened on GTK's list of recently used files, as Nautilus does: the recent
/// files then show it. Only this machine's own files — the list shows no others — and not
/// what is in the wastebasket. On the main thread: the list is GTK's.
pub fn remember(file_path: &Path) {
    if crate::trash::is_inside(file_path) {
        return;
    }
    let file = crate::gfile::file(file_path);
    if file.uri_scheme().as_deref() == Some("file") {
        gtk::RecentManager::default().add_item(&file.uri());
    }
}

/// Launches `app_info` on the file. Synchronous, but it only asks the desktop to start
/// something — it does not wait for it.
fn launch(app_info: &gio::AppInfo, file_path: &Path) -> bool {
    let file = crate::gfile::file(file_path);
    match app_info.launch(&[file], None::<&gio::AppLaunchContext>) {
        Ok(()) => {
            debug!(path = %file_path.display(), app = %app_info.name(), "Opened in an application");
            remember(file_path);
            true
        }
        Err(error) => {
            debug!(path = %file_path.display(), %error, "The application would not start");
            false
        }
    }
}

/// Opens the file in whatever the desktop has registered for it, then reports.
///
/// `on_done` receives `true` when something was started. It runs on the main thread.
///
/// `g_app_info_launch_default_for_uri_async` rather than `xdg-open`: it is asynchronous,
/// needs no external binary on `PATH`, and actually answers whether it worked instead of
/// leaving that to a process nobody is watching.
fn in_default_app<F>(file_path: &Path, on_done: F)
where
    F: FnOnce(bool) + 'static,
{
    let uri = crate::gfile::file(file_path).uri();
    let opened = file_path.to_path_buf();

    gio::AppInfo::launch_default_for_uri_async(
        &uri,
        None::<&gio::AppLaunchContext>,
        gio::Cancellable::NONE,
        move |result| match result {
            Ok(()) => {
                remember(&opened);
                on_done(true)
            }
            Err(error) => {
                debug!(%error, "No default application would open the file");
                on_done(false)
            }
        },
    );
}

/// Opens the file in a text editor.
///
/// The desktop's own choice for plain text comes first — that is the editor the user has
/// actually picked — and the built-in list is only the fallback for a machine that names
/// none.
///
/// `on_error` runs on the main thread, and only when nothing could be started.
pub fn in_editor<F>(file_path: &Path, on_error: F)
where
    F: FnOnce(String) + 'static,
{
    if let Some(app_info) = gio::AppInfo::default_for_type(TEXT, false) {
        if launch(&app_info, file_path) {
            return;
        }
    }

    for editor in &EDITORS {
        if spawn_detached(editor, file_path) {
            return;
        }
    }

    warn!(
        path = %file_path.display(),
        editors = %EDITORS.join(", "),
        "No text editor could be started"
    );
    on_error(tr!("No text editor is installed"));
}

/// Opens the file: the desktop's application first, a text editor if there is none.
///
/// The fallback lives in the callback because the answer arrives asynchronously. That is
/// better than asking first: the question costs a round trip on every double click, and
/// the answer would still not say whether the application actually starts.
pub fn open_file<F>(file_path: &Path, on_error: F)
where
    F: FnOnce(String) + 'static,
{
    let fallback = file_path.to_path_buf();
    in_default_app(file_path, move |opened| {
        if !opened {
            in_editor(&fallback, on_error);
        }
    });
}
