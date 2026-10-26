// SPDX-License-Identifier: GPL-3.0-or-later

//! Acting as the administrator from the window's side: the main menu's check item, the
//! context menu's two items, and the offer a folder makes when the user may not open it.
//!
//! The panel goes there itself — its lock button, `FilePanel::open_as_admin` — and what is
//! here reaches it from the places the window owns: a menu, a toast.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use libadwaita::Toast;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use tr::tr;

use super::{AppWindow, PanelSide};
use crate::file_panel::FilePanel;

/// The main menu's check item: the active panel in an administrator's place, or not.
const ACT_AS_ADMIN: &str = "act-as-admin";
/// A toast's button, with `(the left panel?, the path as bytes)`: the folder that would not
/// open, opened as the administrator.
const OPEN_AS_ADMIN_AT: &str = "open-as-admin-at";

impl AppWindow {
    /// From `AppWindow::new`, once the panels are there.
    pub(super) fn connect_admin(&self) {
        let imp = self.imp();
        for panel in [imp.left_panel.get(), imp.right_panel.get()] {
            panel.set_on_denied_callback(glib::clone!(
                #[weak(rename_to = window)]
                self,
                #[weak]
                panel,
                move |path: &Path, message: &str| window.offer_admin(&panel, path, message)
            ));
        }

        let act = gio::ActionEntry::builder(ACT_AS_ADMIN)
            .state(false.to_variant())
            .activate(|window: &AppWindow, _, _| window.active_panel().toggle_admin())
            .build();
        let open_at = gio::ActionEntry::builder(OPEN_AS_ADMIN_AT)
            .parameter_type(Some(&<(bool, Vec<u8>)>::static_variant_type()))
            .activate(|window: &AppWindow, _, target: Option<&glib::Variant>| {
                let Some((left, path)) = target.and_then(|target| target.get::<(bool, Vec<u8>)>())
                else {
                    return;
                };
                window.activate_panel(if left { PanelSide::Left } else { PanelSide::Right });
                window.active_panel().open_as_admin(Path::new(OsStr::from_bytes(&path)));
            })
            .build();
        self.add_action_entries([act, open_at]);

        // The check says where the active panel stands, which changes with every step it
        // takes and every switch of panel: read when the menu opens, which is when it shows.
        imp.menu_button.connect_active_notify(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |button| {
                if button.is_active() {
                    window.sync_admin_action();
                }
            }
        ));
    }

    fn sync_admin_action(&self) {
        let Some(action) = self.lookup_action(ACT_AS_ADMIN).and_downcast::<gio::SimpleAction>()
        else {
            return;
        };
        let panel = self.active_panel();
        action.set_state(&panel.is_as_admin().to_variant());
        action.set_enabled(panel.can_toggle_admin());
    }

    /// A folder this user may not open: the reason, and a button that opens it as the
    /// administrator. Only for one on this computer, and only with the backend there.
    fn offer_admin(&self, panel: &FilePanel, path: &Path, message: &str) {
        if !crate::admin::available() || crate::admin::path_of(path).is_none() {
            self.show_toast(message);
            return;
        }
        let left = *panel == self.imp().left_panel.get();
        let toast = Toast::builder()
            .title(message)
            .button_label(tr!("Open as the administrator"))
            .action_name(format!("win.{OPEN_AS_ADMIN_AT}"))
            .action_target(&(left, path.as_os_str().as_bytes().to_vec()).to_variant())
            .build();
        self.imp().toast_overlay.add_toast(toast);
    }

    /// The context menu's "Open as the administrator", for the one selected folder.
    pub(super) fn open_selection_as_admin(&self) {
        let panel = self.active_panel();
        if let [folder] = panel.get_selected_entries().as_slice() {
            if folder.is_dir() {
                panel.open_as_admin(&folder.path());
            }
        }
    }

    /// "Edit as the administrator", for the one selected file: F4's editor, handed the
    /// file's `admin://` address. The editor mounts it and asks for the password itself, as
    /// from Nautilus — polkit's answer is kept per process.
    pub(super) fn edit_selection_as_admin(&self) {
        if let [file] = self.active_panel().get_selected_entries().as_slice() {
            if let Some(place) = crate::admin::path_of(&file.path()) {
                self.edit_file(&place);
            }
        }
    }
}
