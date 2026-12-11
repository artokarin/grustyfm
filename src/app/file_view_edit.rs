// SPDX-License-Identifier: GPL-3.0-or-later

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib, ApplicationWindow};
use std::path::Path;
use tr::tr;

use super::AppWindow;

impl AppWindow {
    /// Shows a file with F3: the external previewer when it is wanted and reachable,
    /// the built-in viewer otherwise.
    ///
    /// Nothing is filtered by type on the way to the previewer. Working out what it can
    /// render is its job, and it renders a great deal more than text — which is why
    /// `view_file`'s extension list stays behind on the built-in path.
    ///
    /// The fallback arrives asynchronously: a failed call is only known about after the
    /// round trip, so the built-in viewer can open a moment late. That beats the
    /// alternative of asking whether the service exists before every F3.
    pub(crate) fn preview_file(&self, file_path: &Path) {
        // Looked at is used, as opened is: the recent files show it on top.
        crate::open_with::remember(file_path);
        let wanted = self
            .imp()
            .settings
            .get()
            .is_some_and(|settings| settings.boolean("use-external-previewer"));

        // No session bus means nothing to ask — what a session started outside a
        // desktop sees, the GUI tests included.
        let connection = self.application().and_then(|app| app.dbus_connection());

        // Not in an administrator's place: Sushi is handed `admin:///…`, finds it not
        // mounted in its own process — the backend is `AutoMount=false`, and Sushi mounts
        // nothing — and its window, shown only once a file has loaded, never comes up. The
        // built-in viewer reads through this process's mount.
        let wanted = wanted && !crate::admin::is_admin(file_path);

        let (true, Some(connection)) = (wanted, connection) else {
            Self::view_file(self.upcast_ref::<ApplicationWindow>(), file_path);
            return;
        };

        let fallback_path = file_path.to_path_buf();
        crate::previewer::show_file(
            &connection,
            &WidgetExt::display(self),
            file_path,
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_error| {
                    window.show_toast(&tr!("Could not open the external previewer"));
                    Self::view_file(
                        window.upcast_ref::<ApplicationWindow>(),
                        &fallback_path,
                    );
                }
            ),
        );
    }

    pub(crate) fn view_file(parent_window: &ApplicationWindow, file_path: &Path) {
        // The extension is what tells us the type
        let extension = file_path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_lowercase();

        // Binary extensions that cannot be shown as text
        let binary_extensions = [
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
            "zip", "rar", "7z", "tar", "gz", "bz2",
            "jpg", "jpeg", "png", "gif", "bmp", "tiff", "webp",
            "mp3", "wav", "flac", "ogg", "mp4", "avi", "mkv", "mov",
            "exe", "dll", "so", "dmg", "deb", "rpm",
            "iso", "img", "bin", "db", "sqlite"
        ];

        // A known binary file: offer to open it in an external application
        if binary_extensions.contains(&extension.as_str()) {
            let content = tr!(
                "The file \"{}\" is a binary file of type \".{}\".\n\nThe built-in viewer cannot show its contents.\n\nPress F4 to open it in an external application, or double-click it to open it in the system's default application.",
                file_path.file_name().unwrap_or_default().to_string_lossy(),
                extension
            );

            Self::show_content_viewer(parent_window, file_path, &content);
            return;
        }

        // Everything else is tried as text, read off the main thread: on a server every
        // block is a round trip, and the window stood still until the last. The viewer comes
        // up at once and says it is reading; closing it calls the reading off.
        let (viewer, text) = Self::show_content_viewer(parent_window, file_path, &tr!("Reading…"));
        let cancellable = gio::Cancellable::new();
        viewer.connect_destroy(glib::clone!(
            #[strong]
            cancellable,
            move |_| cancellable.cancel()
        ));
        let path = file_path.to_path_buf();
        let text = text.downgrade();
        glib::spawn_future_local(async move {
            let read = gio::spawn_blocking(move || read_capped(&path, Some(&cancellable))).await;
            if let (Some(text), Ok(read)) = (text.upgrade(), read) {
                text.set_text(&shown(read));
            }
        });
    }

    /// Opens the file for editing, and says so when nothing could be started.
    ///
    /// A method rather than an associated function: the failure has to reach the user,
    /// and the toast overlay belongs to the window.
    pub(crate) fn edit_file(&self, file_path: &Path) {
        crate::open_with::in_editor(
            file_path,
            &crate::ui::launch_context(self),
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |message: String| window.show_toast(&message)
            ),
        );
    }
}

/// What the viewer shows of a file read for it.
fn shown(read: std::io::Result<Capped>) -> String {
    match read {
        Ok(Capped::TooLarge { size }) => {
            tr!("The file is too large to view (size: {n} byte)"
                | "The file is too large to view (size: {n} bytes)" % size)
        }
        Ok(Capped::Content(bytes)) => {
            if bytes.is_empty() {
                tr!("The file is empty")
            } else {
                // Null bytes in the first 1024 give a binary file away
                let sample_size = std::cmp::min(1024, bytes.len());
                let sample = &bytes[..sample_size];

                if sample.contains(&0) {
                    tr!("A binary file (size: {n} byte)\n\nPress F4 to open it in an external application."
                        | "A binary file (size: {n} bytes)\n\nPress F4 to open it in an external application."
                        % bytes.len())
                } else {
                    // Try to make UTF-8 of it
                    String::from_utf8_lossy(&bytes).to_string()
                }
            }
        }
        Err(err) => tr!("Error reading the file: {}", err),
    }
}

/// What the viewer is prepared to hold in memory at once.
const VIEW_LIMIT: u64 = 1024 * 1024;

/// The outcome of reading a file for the built-in viewer.
enum Capped {
    /// The file is within the limit; here is all of it.
    Content(Vec<u8>),
    /// The file is over the limit and was not read.
    TooLarge { size: u64 },
}

/// Reads at most [`VIEW_LIMIT`] bytes, and decides by what came back.
///
/// The limit used to be applied *after* `read_to_string` had pulled the whole file into
/// memory — and again after a second full read through `fs::read` when the first failed
/// to decode. Opening a multi-gigabyte log with F3 therefore asked for that much memory
/// and blocked the GTK thread while it did. One byte over the limit is read on purpose:
/// it is what tells "exactly at the limit" apart from "larger than it".
///
/// Only regular files are opened. A fifo or a device node reports no useful size and
/// would block the read for as long as nothing writes to it.
///
/// Blocking, and on a server for as long as it takes: run off the main thread, with a
/// `cancellable` the viewer's closing cancels.
fn read_capped(file_path: &Path, cancellable: Option<&gio::Cancellable>) -> std::io::Result<Capped> {
    use std::io::Read;

    // Through GIO like every other file operation, so a file on a server or a phone is
    // read by its backend. Followed, as opening the file follows a link.
    let info = crate::gfile::query(file_path, true, cancellable)?;
    if info.kind != crate::gfile::Kind::File {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if info.size > VIEW_LIMIT {
        return Ok(Capped::TooLarge { size: info.size });
    }

    let mut buffer = Vec::new();
    crate::gfile::read(file_path, cancellable)?
        .take(VIEW_LIMIT + 1)
        .read_to_end(&mut buffer)?;

    // The file grew between the stat and the read.
    if buffer.len() as u64 > VIEW_LIMIT {
        return Ok(Capped::TooLarge { size: buffer.len() as u64 });
    }

    Ok(Capped::Content(buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_small_file_whole() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"hello").unwrap();

        match read_capped(&file, None).unwrap() {
            Capped::Content(bytes) => assert_eq!(bytes, b"hello"),
            Capped::TooLarge { .. } => panic!("a five-byte file was called too large"),
        }
    }

    #[test]
    fn reads_an_empty_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("empty.txt");
        std::fs::write(&file, b"").unwrap();

        match read_capped(&file, None).unwrap() {
            Capped::Content(bytes) => assert!(bytes.is_empty()),
            Capped::TooLarge { .. } => panic!("an empty file was called too large"),
        }
    }

    #[test]
    fn a_file_exactly_at_the_limit_is_still_shown() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("exact.bin");
        std::fs::write(&file, vec![b'x'; VIEW_LIMIT as usize]).unwrap();

        match read_capped(&file, None).unwrap() {
            Capped::Content(bytes) => assert_eq!(bytes.len() as u64, VIEW_LIMIT),
            Capped::TooLarge { .. } => panic!("a file exactly at the limit was refused"),
        }
    }

    /// The point of the whole function: an oversized file must be refused without ever
    /// being read into memory.
    #[test]
    fn an_oversized_file_is_refused_without_being_read() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("big.bin");
        std::fs::write(&file, vec![b'x'; VIEW_LIMIT as usize + 1]).unwrap();

        match read_capped(&file, None).unwrap() {
            Capped::TooLarge { size } => assert_eq!(size, VIEW_LIMIT + 1),
            Capped::Content(_) => panic!("an oversized file was read whole"),
        }
    }

    #[test]
    fn a_directory_is_not_read() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(read_capped(tmp.path(), None).is_err());
    }

    /// The viewer closed while the file is still being read calls the reading off: on a
    /// server it would hold a thread for as long as the backend took.
    #[test]
    fn a_reading_called_off_reads_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"hello").unwrap();
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();

        let error = read_capped(&file, Some(&cancellable)).err().expect("read all the same");
        assert!(shown(Err(error)).starts_with("Error reading the file"));
    }

    #[test]
    fn what_is_read_is_shown_as_text_or_said_to_be_something_else() {
        assert_eq!(shown(Ok(Capped::Content(b"hello".to_vec()))), "hello");
        assert_eq!(shown(Ok(Capped::Content(Vec::new()))), "The file is empty");
        assert!(shown(Ok(Capped::Content(b"a\0b".to_vec()))).starts_with("A binary file (size: 3 bytes)"));
        assert!(shown(Ok(Capped::TooLarge { size: 2 << 20 })).starts_with("The file is too large to view"));
    }
}
