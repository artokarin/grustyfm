// SPDX-License-Identifier: GPL-3.0-or-later

//! The files this application keeps its state in: `$XDG_STATE_HOME/grustyfm/<name>` —
//! the history of visited folders and the journal of file operations.
//!
//! Each is written whole, aside and renamed into place, a moment after it last changed:
//! walking down a tree is a visit per step and one write covers them all. At exit there is
//! no moment left, so whatever is waiting is written then (`app.connect_shutdown`).

use gtk::glib;
use std::path::PathBuf;
use std::time::Duration;
use tracing::warn;

/// How long a write waits after a change.
const SAVE_DELAY: Duration = Duration::from_secs(2);

/// Where the file called `name` is kept.
pub fn path(name: &str) -> PathBuf {
    glib::user_state_dir().join("grustyfm").join(name)
}

/// The file's text, or `None` when there is none to be read — missing, which is the usual
/// way to start, or unreadable, which is said in the log.
pub fn read(name: &str) -> Option<String> {
    let file = path(name);
    match std::fs::read_to_string(&file) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            warn!(file = %file.display(), %error, "A state file could not be read");
            None
        }
    }
}

/// Writes the file, or removes it for `None`: nothing to keep is no file.
pub fn write(name: &str, text: Option<String>) {
    let Some(text) = text else {
        remove(name);
        return;
    };

    let file = path(name);
    if let Some(dir) = file.parent() {
        if let Err(error) = std::fs::create_dir_all(dir) {
            warn!(dir = %dir.display(), %error, "A state file could not be saved");
            return;
        }
    }
    // Written aside and renamed into place: a crash halfway leaves the old one.
    if let Err(error) = glib::file_set_contents(&file, text.as_bytes()) {
        warn!(file = %file.display(), %error, "A state file could not be saved");
    }
}

pub fn remove(name: &str) {
    let file = path(name);
    match std::fs::remove_file(&file) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => warn!(file = %file.display(), %error, "A state file could not be removed"),
    }
}

/// The write a store has waiting, if any.
#[derive(Default)]
pub struct Pending(Option<glib::SourceId>);

impl Pending {
    /// Has `save` run in a moment, unless it is arranged already. `save` calls
    /// [`Pending::fired`] first thing: by then the timer is spent.
    pub fn soon(&mut self, save: fn()) {
        if self.0.is_none() {
            self.0 = Some(glib::timeout_add_local_once(SAVE_DELAY, save));
        }
    }

    pub fn fired(&mut self) {
        self.0 = None;
    }

    /// Calls the write off. `true` if one was waiting.
    pub fn cancel(&mut self) -> bool {
        self.0.take().map(glib::SourceId::remove).is_some()
    }
}
