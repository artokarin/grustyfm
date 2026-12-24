// SPDX-License-Identifier: GPL-3.0-or-later

//! Being the desktop's file manager, once the user makes it so in the preferences: the
//! default application for folders, and `org.freedesktop.FileManager1` — what a browser's
//! "Show in folder" calls, and any other program that wants a file shown.
//!
//! The default for folders (`mimeapps.list`) is the one truth: the switch reads it, and
//! the rest follows it at every start, whoever changed it since. Two more things go with
//! it. The name `org.freedesktop.FileManager1` is held while the application runs. And
//! for when it does not, a service file in the user's own data directory has the session
//! bus start it: the bus looks there before the system's directories, where Nautilus's
//! file for the same name is (measured on a bus of its own). Being made the file manager
//! no longer, it gives all three back: the default to the system's choice, the file
//! removed — if it is ours — and the name released.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

use crate::APP_ID;

/// The bus name, and the object, of the freedesktop.org interface.
pub const NAME: &str = "org.freedesktop.FileManager1";
const PATH: &str = "/org/freedesktop/FileManager1";
const FOLDERS: &str = "inode/directory";

const INTERFACE: &str = r#"<node>
  <interface name="org.freedesktop.FileManager1">
    <method name="ShowFolders">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
    <method name="ShowItems">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
    <method name="ShowItemProperties">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
  </interface>
</node>"#;

/// What another program asks of the file manager.
pub enum Request {
    /// The folders themselves: `ShowFolders`.
    Folders(Vec<gio::File>),
    /// Files and folders, each in the folder it is in: `ShowItems`.
    Items(Vec<gio::File>),
    /// Their properties: `ShowItemProperties`.
    Properties(Vec<gio::File>),
}

thread_local! {
    /// The connection the interface is served on, and whether the name is asked for on it.
    static SERVED: RefCell<Option<(gio::DBusConnection, bool)>> = const { RefCell::new(None) };
}

fn desktop_id() -> String {
    format!("{APP_ID}.desktop")
}

/// This application as GIO finds it among the installed ones. Without its desktop file
/// installed it can be nobody's default.
pub fn installed() -> bool {
    gio_unix::DesktopAppInfo::new(&desktop_id()).is_some()
}

/// Whether it is the default application for folders now.
pub fn is_default() -> bool {
    gio::AppInfo::default_for_type(FOLDERS, false)
        .and_then(|app| app.id())
        .is_some_and(|id| id == desktop_id())
}

/// Serves the interface on `connection`, from the application's startup; `on_request`
/// takes the calls, on the main thread. The name is held only if this is the file manager
/// — and the service file is brought in step with that, the binary's path included.
pub fn serve(connection: &gio::DBusConnection, on_request: impl Fn(Request, &str) + 'static) {
    let info =
        gio::DBusNodeInfo::for_xml(INTERFACE).ok().and_then(|node| node.lookup_interface(NAME));
    let Some(info) = info else {
        return;
    };
    let registered = connection
        .register_object(PATH, &info)
        .method_call(move |_, _, _, _, method, parameters, invocation| {
            let Some((uris, startup_id)) = parameters.get::<(Vec<String>, String)>() else {
                invocation.return_dbus_error(
                    "org.freedesktop.DBus.Error.InvalidArgs",
                    "Expected (as, s)",
                );
                return;
            };
            let files = uris.iter().map(|uri| gio::File::for_uri(uri)).collect();
            let request = match method {
                "ShowFolders" => Request::Folders(files),
                "ShowItems" => Request::Items(files),
                "ShowItemProperties" => Request::Properties(files),
                _ => {
                    invocation
                        .return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", method);
                    return;
                }
            };
            on_request(request, &startup_id);
            invocation.return_value(None);
        })
        .build();
    if let Err(error) = registered {
        warn!(%error, "The file manager's interface could not be served");
        return;
    }
    SERVED.with_borrow_mut(|served| *served = Some((connection.clone(), false)));
    if is_default() {
        write_service();
        claim();
    } else {
        remove_service();
    }
}

/// Makes this the file manager, or gives that back to the system's choice — Nautilus's,
/// on GNOME.
pub fn set_default(on: bool) -> Result<(), glib::Error> {
    if on {
        let app = gio_unix::DesktopAppInfo::new(&desktop_id()).ok_or_else(|| {
            glib::Error::new(gio::IOErrorEnum::NotFound, "the desktop file is not installed")
        })?;
        app.set_as_default_for_type(FOLDERS)?;
        write_service();
        claim();
    } else {
        // Every choice the user made for folders, not only ours: there is no taking back
        // one default alone, and what is left is the system's.
        gio::AppInfo::reset_type_associations(FOLDERS);
        remove_service();
        release();
    }
    Ok(())
}

/// `RequestName`'s flags: let another file manager made the default take the name, and
/// take it from whoever holds it, if they let it be taken.
const ALLOW_REPLACEMENT: u32 = 1;
const REPLACE_EXISTING: u32 = 2;

/// Asks the bus for the name, which it keeps for this connection until it is released or
/// the process goes. Through the bus's own method rather than `g_bus_own_name`: gio-rs's
/// handler for a name lost takes the connection as never missing, and GLib hands it over
/// missing when the bus goes away — the application aborted when its session ended
/// (measured on a bus of its own).
fn claim() {
    let connection = SERVED.with_borrow_mut(|served| match served {
        Some((connection, asked)) if !*asked => {
            *asked = true;
            Some(connection.clone())
        }
        _ => None,
    });
    if let Some(connection) = connection {
        let flags = ALLOW_REPLACEMENT | REPLACE_EXISTING;
        call_the_bus(&connection, "RequestName", (NAME, flags).to_variant());
    }
}

fn release() {
    let connection = SERVED.with_borrow_mut(|served| match served {
        Some((connection, asked)) if *asked => {
            *asked = false;
            Some(connection.clone())
        }
        _ => None,
    });
    if let Some(connection) = connection {
        call_the_bus(&connection, "ReleaseName", (NAME,).to_variant());
    }
}

fn call_the_bus(connection: &gio::DBusConnection, method: &'static str, arguments: glib::Variant) {
    connection.call(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        method,
        Some(&arguments),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
        move |result| {
            if let Err(error) = result {
                warn!(%error, method, "The bus did not do as the file manager asked");
            }
        },
    );
}

/// Where the session bus looks for this user's services: before the system's.
fn service_path() -> PathBuf {
    glib::user_data_dir().join("dbus-1").join("services").join(format!("{NAME}.service"))
}

/// The first line of a service file of ours: what makes it ours to remove.
const MARK: &str = "# GrustyFM's";

/// The service file that has the bus start `exe` for the interface. Started so, the
/// application opens no window until a call asks for one.
fn service_text(exe: &Path) -> String {
    format!(
        "{MARK}: written when it was made the file manager in its preferences, removed when \
         it no longer is.\n[D-BUS Service]\nName={NAME}\nExec={} --gapplication-service\n",
        glib::shell_quote(exe).to_string_lossy()
    )
}

fn is_ours(text: &[u8]) -> bool {
    text.starts_with(MARK.as_bytes())
}

/// The service file in the place of ours that is not ours, if there is one: the user's own, or
/// another file manager's. It stays, and the bus starts for the interface what it says.
pub fn others_service() -> Option<PathBuf> {
    let path = service_path();
    is_others(&path).then_some(path)
}

fn is_others(path: &Path) -> bool {
    path.symlink_metadata().is_ok() && !std::fs::read(path).is_ok_and(|text| is_ours(&text))
}

/// Writes the service file for the binary running now: the one last made, or found, the
/// file manager — an installed build or one in `target/`.
fn write_service() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let path = service_path();
    match write_service_at(&path, &service_text(&exe)) {
        Ok(true) => {}
        Ok(false) => info!(file = %path.display(), "Another's service file stays as it is"),
        Err(error) => {
            warn!(file = %path.display(), %error, "The file manager's service could not be written");
        }
    }
}

/// Writes `text` at `path`, unless what is there is not ours: whether it is there now.
fn write_service_at(path: &Path, text: &str) -> std::io::Result<bool> {
    if is_others(path) {
        return Ok(false);
    }
    if !std::fs::read(path).is_ok_and(|now| now == text.as_bytes()) {
        path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
        std::fs::write(path, text)?;
    }
    Ok(true)
}

/// Removes the service file, if it is ours: another file manager's is its own business.
fn remove_service() {
    let path = service_path();
    if std::fs::read(&path).is_ok_and(|text| is_ours(&text))
        && let Err(error) = std::fs::remove_file(&path)
    {
        warn!(file = %path.display(), %error, "The file manager's service could not be removed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_file_starts_the_binary_as_a_service_and_says_it_is_ours() {
        let text = service_text(Path::new("/home/u/my apps/grustyfm"));
        assert!(is_ours(text.as_bytes()));
        assert!(text.contains("\n[D-BUS Service]\nName=org.freedesktop.FileManager1\n"));
        assert!(text.ends_with("\nExec='/home/u/my apps/grustyfm' --gapplication-service\n"));
    }

    #[test]
    fn another_programs_service_file_is_not_ours() {
        let nautilus = "[D-BUS Service]\nName=org.freedesktop.FileManager1\n\
                        Exec=/usr/bin/nautilus --gapplication-service\n";
        assert!(!is_ours(nautilus.as_bytes()));
    }

    /// Made the file manager, this wrote its service over one the user had written, and took it
    /// away with its own when it was the file manager no more.
    #[test]
    fn a_service_file_that_is_not_ours_stays_as_it_is() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("dbus-1/services/test.service");
        let (first, second) = (service_text(Path::new("/a")), service_text(Path::new("/b")));

        for text in [&first, &second, &second] {
            assert!(write_service_at(&path, text).unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), *text);
        }

        // In no encoding there is, too: read as text, it was nobody's.
        for theirs in [&b"[D-BUS Service]\nExec=/home/u/my-files\n"[..], b"# \xff\n", b""] {
            std::fs::write(&path, theirs).unwrap();
            assert!(!write_service_at(&path, &first).unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), theirs);
        }

        // Nor is a file made where a link leads.
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("nowhere"), &path).unwrap();
        assert!(!write_service_at(&path, &first).unwrap());
        assert!(!tmp.path().join("nowhere").exists());
    }
}
