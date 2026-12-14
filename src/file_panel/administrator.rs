// SPDX-License-Identifier: GPL-3.0-or-later

//! The lock button: going to the administrator's place for the folder the panel is in, and
//! back to the user's.
//!
//! An administrator's place is an address (see [`crate::admin`]), not a mode the panel
//! keeps, so the button says where the panel stands rather than holding a state of its
//! own: it is put right on every navigation (`sync_admin_button`), and a click only asks
//! for the other place. Locked, `changes-prevent-symbolic`, and unlocked,
//! `changes-allow-symbolic`, are GTK's lock button's — GNOME's sign for "privileges".

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::path::{Path, PathBuf};
use tr::tr;

use crate::admin;
use crate::remote::Landing;

use super::FilePanel;

/// The button while the panel is the user's.
const LOCKED: &str = "changes-prevent-symbolic";

impl FilePanel {
    /// Wires the lock button: from `setup`. It is not there at all without the backend.
    pub(super) fn connect_admin(&self) {
        let imp = self.imp();
        imp.admin_button.set_visible(admin::available() && crate::remote::gvfs_root().is_some());
        imp.admin_button.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.toggle_admin()
        ));
    }

    /// Puts the button right for `path`: pressed and unlocked in an administrator's place,
    /// greyed where there is none to go to — a server, a phone, an archive.
    pub(super) fn sync_admin_button(&self, path: &Path) {
        let button = &self.imp().admin_button;
        let as_admin = admin::is_admin(path);
        button.set_active(as_admin);
        button.set_icon_name(if as_admin { admin::ICON } else { LOCKED });
        let reachable = as_admin || admin::path_of(path).is_some();
        button.set_sensitive(reachable);
        button.set_tooltip_text(Some(&if as_admin {
            tr!("Back to your own rights")
        } else if reachable {
            tr!("Open this folder as the administrator")
        } else {
            tr!("Only this computer's folders open as the administrator")
        }));
    }

    /// Whether the panel stands in an administrator's place.
    pub fn is_as_admin(&self) -> bool {
        admin::is_admin(&self.current_path())
    }

    /// Whether the lock button would do anything: it is there, and the panel stands either
    /// in an administrator's place or in one of this computer's.
    pub fn can_toggle_admin(&self) -> bool {
        let path = self.current_path();
        self.imp().admin_button.is_visible()
            && (admin::is_admin(&path) || admin::path_of(&path).is_some())
    }

    /// The lock button, and the main menu's item: to the other place for the same folder.
    pub fn toggle_admin(&self) {
        let current = self.current_path();
        // Pressed by the click; it says where the panel is until it is somewhere else.
        self.sync_admin_button(&current);
        match admin::local_of(&current) {
            Some(local) => self.leave_admin(local),
            None => self.open_as_admin(&current),
        }
    }

    /// Goes to the administrator's place for `local`, a folder on this computer: through
    /// its address, as if it had been typed, so that `admin:///` is mounted and both of
    /// polkit's questions are asked first (see `remote::open`).
    pub fn open_as_admin(&self, local: &Path) {
        if admin::path_of(local).is_none() {
            return;
        }
        self.open_location(&admin::uri(local), Landing::Exactly);
    }

    /// Goes back to the user's own place for `local` — or, where they may not go in, the
    /// nearest folder above it they may, the cursor on the way back down.
    fn leave_admin(&self, local: PathBuf) {
        let left = self.current_path();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            async move {
                let wanted = local.clone();
                let open = gio::spawn_blocking(move || first_open_above(&wanted))
                    .await
                    .unwrap_or_else(|_| PathBuf::from("/"));
                // Gone elsewhere meanwhile: that answers the question.
                if panel.current_path() != left {
                    return;
                }
                panel.navigate_to(&open);
                if open != local {
                    let on_the_way =
                        local.ancestors().find(|place| place.parent() == Some(open.as_path()));
                    // After the navigation, which clears it; the read picks it up.
                    *panel.imp().pending_focus.borrow_mut() = on_the_way.map(Path::to_path_buf);
                }
                panel.grab_focus();
            }
        ));
    }
}

/// The folder at `local` or above it that this process may list and enter. Blocking.
fn first_open_above(local: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;

    local
        .ancestors()
        .find(|place| {
            std::ffi::CString::new(place.as_os_str().as_bytes()).is_ok_and(|place| {
                // SAFETY: a NUL-terminated path; `access` only reads it.
                unsafe { libc::access(place.as_ptr(), libc::R_OK | libc::X_OK) == 0 }
            })
        })
        .unwrap_or(Path::new("/"))
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_way_back_stops_at_the_first_folder_the_user_may_enter() {
        let tmp = tempfile::TempDir::new().unwrap();
        let open = tmp.path().join("open");
        let closed = open.join("closed");
        std::fs::create_dir_all(closed.join("inside")).unwrap();
        assert_eq!(first_open_above(&closed.join("inside")), closed.join("inside"));

        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root may enter anything, and then there is nothing to tell.
        let root = unsafe { libc::geteuid() } == 0;
        let found = first_open_above(&closed.join("inside"));
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !root {
            assert_eq!(found, open);
        }
    }
}
