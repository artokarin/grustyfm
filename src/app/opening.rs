// SPDX-License-Identifier: GPL-3.0-or-later

//! What other programs hand over: `grustyfm <path>`, "Open with" on a folder, the default
//! application for folders. It goes to the window there is — the active panel, and the
//! other panel for a second place — rather than to a window of its own, as a two-panel
//! file manager is used: one window, its panels pointed where the work is.

use gtk::gio;

use super::AppWindow;

impl AppWindow {
    /// Points the panels at `files`: the first in the active panel, which keeps the
    /// keyboard, the second in the other; any more are left. A folder is walked into, a
    /// file shown in its folder with the cursor on it.
    pub fn open_handed_over(&self, files: &[gio::File]) {
        let (active, other) = self.panels();
        let mut files = files.iter();
        if let Some(file) = files.next() {
            active.open_handed_over(file, true);
        }
        if let Some(file) = files.next() {
            other.open_handed_over(file, false);
        }
    }
}
