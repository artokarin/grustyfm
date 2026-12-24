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
//!
//! **Each is launched with the display's launch context** ([`crate::ui::launch_context`]),
//! which hands the program an activation token: on Wayland a window that comes without one
//! may open behind ours. GIO asks for it where it launches from a desktop file, as
//! Nautilus's launches do; a program started by its name is given one by [`InFront`].

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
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

/// What a program started through a `GSubprocess` is given to come up in front, as GIO
/// gives an application it launches from its desktop file: the launch context's
/// environment, with an activation token in `XDG_ACTIVATION_TOKEN` — what Wayland's
/// applications read — and in `DESKTOP_STARTUP_ID`, X11's.
///
/// Asked for with no application named, as the previewer asks: on Wayland that is a token,
/// and on X11 GDK gives none, which is as well — there it would begin a startup sequence
/// that a program not answering it leaves as a busy cursor for half a minute, and GIO
/// begins one only for a desktop file that says `StartupNotify=true`. Asked for at once,
/// while the key press or the click that led here is still the latest event: the compositor
/// honours a token for a recent one only.
pub(crate) struct InFront {
    context: gio::AppLaunchContext,
    environ: Vec<OsString>,
    token: Option<glib::GString>,
}

impl InFront {
    pub(crate) fn new(context: &gio::AppLaunchContext) -> Self {
        Self {
            context: context.clone(),
            environ: context.environment(),
            token: activation_token(context),
        }
    }

    /// A launcher whose child is given the environment and the token — and no one else's
    /// token: this process may have been started with one.
    pub(crate) fn launcher(&self) -> gio::SubprocessLauncher {
        let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
        launcher.set_environ(&self.environ);
        for variable in ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"] {
            match &self.token {
                Some(token) => launcher.setenv(variable, token.as_str(), true),
                None => launcher.unsetenv(variable),
            }
        }
        launcher
    }

    /// Nothing was started: the token is given back, and nothing waits for a window.
    pub(crate) fn failed(&self) {
        if let Some(token) = &self.token {
            self.context.launch_failed(token);
        }
    }
}

/// An activation token from `context`, for what is started without its desktop file.
///
/// GLib before 2.82 — Ubuntu 24.04 has 2.80 — refuses the question with no application named,
/// and no token ever came there: on Wayland the terminal, the editor and the previewer were
/// left to open behind our window. So one is named to it, any: GDK looks at none of it on
/// Wayland, and on X11, where it would, there is to be no token (see [`InFront`]).
pub(crate) fn activation_token(context: &gio::AppLaunchContext) -> Option<glib::GString> {
    if glib::check_version(2, 82, 0).is_none() {
        return context.startup_notify_id(None::<&gio::AppInfo>, &[]);
    }
    let context = context.downcast_ref::<gdk::AppLaunchContext>()?;
    if !GdkAppLaunchContextExt::display(context).backend().is_wayland() {
        return None;
    }
    let ours = gio::AppInfo::create_from_commandline(
        env!("CARGO_PKG_NAME"),
        None,
        gio::AppInfoCreateFlags::NONE,
    );
    context.startup_notify_id(Some(&ours.ok()?), &[])
}

/// Starts `program` on the file.
///
/// The `GSubprocess` handle is dropped straight away and the child is still reaped:
/// GLib's child watch holds a reference of its own until the process exits.
fn spawn_detached(program: &str, file_path: &Path, in_front: &InFront) -> bool {
    // An administrator's place has no path to hand on; its address is all there is, and
    // the editors on the list take one.
    let address = crate::admin::uri_of(file_path).map(OsString::from);
    let argument = address.as_deref().unwrap_or(file_path.as_os_str());
    match in_front.launcher().spawn(&[OsStr::new(program), argument]) {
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
fn launch(app_info: &gio::AppInfo, file_path: &Path, context: &gio::AppLaunchContext) -> bool {
    let file = crate::gfile::file(file_path);
    match app_info.launch(&[file], Some(context)) {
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
fn in_default_app<F>(file_path: &Path, context: &gio::AppLaunchContext, on_done: F)
where
    F: FnOnce(bool) + 'static,
{
    let uri = crate::gfile::file(file_path).uri();
    let opened = file_path.to_path_buf();

    gio::AppInfo::launch_default_for_uri_async(
        &uri,
        Some(context),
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
pub fn in_editor<F>(file_path: &Path, context: &gio::AppLaunchContext, on_error: F)
where
    F: FnOnce(String) + 'static,
{
    if let Some(app_info) = gio::AppInfo::default_for_type(TEXT, false)
        && launch(&app_info, file_path, context)
    {
        return;
    }

    let in_front = InFront::new(context);
    for editor in &EDITORS {
        if spawn_detached(editor, file_path, &in_front) {
            return;
        }
    }
    in_front.failed();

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
pub fn open_file<F>(file_path: &Path, context: &gio::AppLaunchContext, on_error: F)
where
    F: FnOnce(String) + 'static,
{
    let fallback = file_path.to_path_buf();
    let for_editor = context.clone();
    in_default_app(file_path, context, move |opened| {
        if !opened {
            in_editor(&fallback, &for_editor, on_error);
        }
    });
}
