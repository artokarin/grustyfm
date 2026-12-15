// SPDX-License-Identifier: GPL-3.0-or-later

//! The files this application keeps its state in: `$XDG_STATE_HOME/grustyfm/<name>` —
//! the history of visited folders, the journal of file operations and the searches.
//!
//! They are the user's alone, `0600` in a folder of `0700`: where someone has been and what
//! they did with their files is nobody else's business. A file an earlier build wrote
//! readable by all is made the user's at its next write — GLib keeps the mode of a file it
//! replaces.
//!
//! Each is written whole, aside and renamed into place, a moment after it last changed:
//! walking down a tree is a visit per step and one write covers them all. At exit there is
//! no moment left, so whatever is waiting is written then (`app.connect_shutdown`).

use gtk::glib;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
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

    write_to(&path(name), &text);
}

/// Writes `text` to `file`, the user's alone, making the folders it is in as needed.
fn write_to(file: &Path, text: &str) {
    if let Some(dir) = file.parent()
        && let Err(error) = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    {
        warn!(dir = %dir.display(), %error, "A state file could not be saved");
        return;
    }
    // Written aside and renamed into place, as `g_file_set_contents` does it — a crash
    // halfway leaves the old one — but made `0600` rather than readable by all.
    let flags = glib::FileSetContentsFlags::CONSISTENT | glib::FileSetContentsFlags::ONLY_EXISTING;
    if let Err(error) = glib::file_set_contents_full(file, text.as_bytes(), flags, 0o600) {
        warn!(file = %file.display(), %error, "A state file could not be saved");
        return;
    }
    let mode = std::fs::metadata(file).map(|metadata| metadata.permissions().mode() & 0o777);
    if mode.is_ok_and(|mode| mode != 0o600)
        && let Err(error) = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))
    {
        warn!(file = %file.display(), %error, "A state file stayed readable by others");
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mode_of(path: &Path) -> u32 {
        std::fs::metadata(path).expect("there").permissions().mode() & 0o777
    }

    #[test]
    fn a_state_file_is_the_users_alone_in_a_folder_of_their_own() {
        let home = tempfile::tempdir().expect("a temporary folder");
        let file = home.path().join("state").join("grustyfm").join("history");
        write_to(&file, "one");
        assert_eq!(std::fs::read_to_string(&file).expect("written"), "one");
        assert_eq!(mode_of(&file), 0o600);
        assert_eq!(mode_of(file.parent().expect("a folder")), 0o700);
        assert_eq!(mode_of(&home.path().join("state")), 0o700);
    }

    #[test]
    fn a_file_readable_by_all_becomes_the_users_at_its_next_write() {
        let home = tempfile::tempdir().expect("a temporary folder");
        let file = home.path().join("history");
        std::fs::write(&file, "old").expect("written");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("set");
        write_to(&file, "new");
        assert_eq!(std::fs::read_to_string(&file).expect("written"), "new");
        assert_eq!(mode_of(&file), 0o600);
    }
}
