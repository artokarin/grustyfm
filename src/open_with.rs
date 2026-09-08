//! Opening a file in an external program.
//!
//! The editor list used to be duplicated between the panel and the F4 handler; now
//! there is only one. The difference in behaviour is deliberate: a double click on a
//! file tries the system application first, while F4 goes straight to an editor.

use std::path::Path;
use tracing::{debug, error};

/// Editors in priority order, for when there is no system application.
const EDITORS: [&str; 5] = ["code", "gedit", "nano", "vim", "emacs"];

/// Starts a command and reaps it on the thread pool so no zombies pile up.
fn spawn_detached(program: &str, file_path: &Path) -> bool {
    match std::process::Command::new(program).arg(file_path).spawn() {
        Ok(mut child) => {
            crate::thread_pool::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

/// Opens the file in the default system application.
///
/// Returns `false` when `xdg-open` could not be started.
pub fn in_default_app(file_path: &Path) -> bool {
    if spawn_detached("xdg-open", file_path) {
        debug!(path = %file_path.display(), "Opening file in system application");
        return true;
    }
    false
}

/// Opens the file in the first available text editor.
pub fn in_editor(file_path: &Path) {
    for editor in &EDITORS {
        if spawn_detached(editor, file_path) {
            debug!(path = %file_path.display(), editor, "Opening file in editor");
            return;
        }
    }

    error!(
        path = %file_path.display(),
        editors = %EDITORS.join(", "),
        "No suitable editor found, try installing one of the listed editors"
    );
}

/// Opens the file: the system application first, an editor on failure.
pub fn open_file(file_path: &Path) {
    if !in_default_app(file_path) {
        in_editor(file_path);
    }
}
