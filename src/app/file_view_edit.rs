// SPDX-License-Identifier: GPL-3.0-or-later

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{ApplicationWindow, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::path::Path;
use tr::tr;

use super::AppWindow;

impl AppWindow {
    /// Shows a file with F3: the external previewer when it is wanted and reachable,
    /// the built-in viewer otherwise.
    ///
    /// Nothing is filtered by type on the way to the previewer. Working out what it can
    /// render is its job, and it renders a great deal more than text — which is why
    /// `view_file`'s test of the bytes stays behind on the built-in path.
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
                    Self::view_file(window.upcast_ref::<ApplicationWindow>(), &fallback_path);
                }
            ),
        );
    }

    /// The built-in viewer: the window at once, saying it is reading, and what the file
    /// holds once it is read — off the main thread: on a server every block is a round
    /// trip, and the window stood still until the last. Closing it calls the reading off.
    ///
    /// Nothing is decided by the name any more: what the bytes are decides
    /// ([`crate::decoding`]). A list of extensions took a PDF named otherwise for text.
    pub(crate) fn view_file(parent_window: &ApplicationWindow, file_path: &Path) {
        let viewer = Viewer::show(parent_window, file_path);
        let cancellable = gio::Cancellable::new();
        viewer.window.connect_destroy(glib::clone!(
            #[strong]
            cancellable,
            move |_| cancellable.cancel()
        ));
        let path = file_path.to_path_buf();
        let legacy = crate::decoding::legacy_encoding_here();
        glib::spawn_future_local(async move {
            let read =
                gio::spawn_blocking(move || read_beginning(&path, legacy, &cancellable)).await;
            if let Ok(read) = read {
                viewer.fill(read);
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

/// The viewer's window, and what is filled in once the file is read: the text, a banner
/// over it for a file shown in part, the encoding under the title for one not in UTF-8.
struct Viewer {
    window: adw::Window,
    title: adw::WindowTitle,
    banner: adw::Banner,
    text: glib::WeakRef<gtk::TextBuffer>,
}

impl Viewer {
    fn show(parent: &ApplicationWindow, file_path: &Path) -> Self {
        // Through the same formatter the panel uses, so a file inside an archive is named by
        // the archive rather than by its gvfs mount point.
        let title_text = tr!("View - {}", crate::utils::format_path_for_display(file_path));
        let window = adw::Window::builder()
            .title(&title_text)
            .default_width(800)
            .default_height(600)
            .transient_for(parent)
            .modal(false)
            .build();
        let title = adw::WindowTitle::new(&title_text, "");
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&title));
        let banner = adw::Banner::new("");

        let text_view = gtk::TextView::new();
        text_view.set_editable(false);
        text_view.set_cursor_visible(false);
        text_view.set_monospace(true);
        text_view.set_left_margin(8);
        text_view.set_right_margin(8);
        text_view.set_top_margin(6);
        text_view.set_bottom_margin(6);
        let text = text_view.buffer();
        text.set_text(&tr!("Reading…"));
        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        scrolled.set_vexpand(true);
        scrolled.set_child(Some(&text_view));

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&banner);
        toolbar.set_content(Some(&scrolled));
        window.set_content(Some(&toolbar));
        crate::ui::close_on_escape(&window);
        window.present();
        Self { window, title, banner, text: text.downgrade() }
    }

    /// Shows what was read; nothing, if the window has gone meanwhile.
    fn fill(&self, read: std::io::Result<Viewed>) {
        let Some(text) = self.text.upgrade() else { return };
        match read {
            Ok(Viewed::Text { text: shown, cut }) => {
                text.set_text(&shown.text);
                if let Some(encoding) = shown.encoding {
                    self.title.set_subtitle(&tr!("Encoding: {}", encoding));
                } else if shown.mended {
                    self.title.set_subtitle(&tr!("Encoding: UTF-8, invalid bytes replaced with �"));
                }
                if let Some(Cut { shown, size }) = cut {
                    self.banner.set_title(&tr!(
                        "The file is large, only its beginning is shown: {} of {}",
                        crate::utils::format_file_size(shown),
                        crate::utils::format_file_size(size)
                    ));
                    self.banner.set_revealed(true);
                }
            }
            Ok(Viewed::Empty) => text.set_text(&tr!("The file is empty")),
            Ok(Viewed::Binary { name, kind, size }) => text.set_text(&tr!(
                "\"{}\" is not text: {}, {}.\n\nThe built-in viewer shows text only. Press F4 to open the file in another application, or Enter to open it in the one the system has for it.",
                name,
                kind,
                crate::utils::format_file_size(size)
            )),
            Ok(Viewed::NoContents { name }) => text.set_text(&tr!(
                "\"{}\" is an online document or a special file: there are no contents in it to show.",
                name
            )),
            Err(error) => text.set_text(&tr!("Error reading the file: {}", error)),
        }
    }
}

/// How much of a file the viewer reads and shows: its beginning, for a larger one. It
/// used to refuse a larger one outright.
const VIEW_LIMIT: u64 = 1024 * 1024;

/// What the viewer shows of a file read for it.
#[derive(Debug)]
enum Viewed {
    /// Text, read whole or `cut` short.
    Text {
        text: crate::decoding::Text,
        cut: Option<Cut>,
    },
    Empty,
    /// No text, by what its beginning holds: named, with what GIO calls its type.
    Binary {
        name: String,
        kind: String,
        size: u64,
    },
    /// No file with contents of its own: a pipe, a socket, a device, or a Google document
    /// online — named. It used to be an error in English, "not a regular file".
    NoContents {
        name: String,
    },
}

/// How much of a file larger than the viewer reads was shown, of how much.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cut {
    shown: u64,
    size: u64,
}

/// Reads the beginning of a file, and decides by it: [`crate::decoding::SAMPLE`] first,
/// which tells text from what is not, and then, for text, on to [`VIEW_LIMIT`] — so a
/// video of gigabytes costs 64 KB. Text not in UTF-8 is read in `legacy`.
///
/// Only regular files are opened. A fifo or a device node reports no useful size and
/// would block the read for as long as nothing writes to it.
///
/// Blocking, and on a server for as long as it takes: run off the main thread, with a
/// `cancellable` the viewer's closing cancels.
fn read_beginning(
    file_path: &Path,
    legacy: crate::decoding::Legacy,
    cancellable: &gio::Cancellable,
) -> std::io::Result<Viewed> {
    use std::io::Read;

    // Through GIO like every other file operation, so a file on a server or a phone is
    // read by its backend. Followed, as opening the file follows a link.
    let info = crate::gfile::query(file_path, true, cancellable)?;
    let name = || file_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if info.kind != crate::gfile::Kind::File {
        return Ok(Viewed::NoContents { name: name() });
    }

    let mut reader = crate::gfile::read(file_path, cancellable)?;
    let mut bytes = Vec::new();
    (&mut reader).take(crate::decoding::SAMPLE as u64).read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(Viewed::Empty);
    }
    if crate::decoding::is_binary(&bytes) {
        let name = name();
        let (kind, _) = gio::content_type_guess(Some(file_path), Some(&bytes[..]));
        let kind = gio::content_type_get_description(&kind).to_string();
        return Ok(Viewed::Binary { name, kind, size: info.size.max(bytes.len() as u64) });
    }

    // One byte over the limit tells "exactly at the limit" apart from "larger than it".
    let left = VIEW_LIMIT + 1 - bytes.len() as u64;
    reader.take(left).read_to_end(&mut bytes)?;
    let cut = (bytes.len() as u64 > VIEW_LIMIT).then(|| {
        bytes.truncate(VIEW_LIMIT as usize);
        // The file may have grown between the look and the read.
        Cut { shown: VIEW_LIMIT, size: info.size.max(VIEW_LIMIT + 1) }
    });
    let mut text = crate::decoding::decode(&bytes, legacy);
    if cut.is_some() {
        let whole = crate::decoding::whole_lines(&text.text).len();
        text.text.truncate(whole);
    }
    Ok(Viewed::Text { text, cut })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATIN: crate::decoding::Legacy =
        crate::decoding::Legacy { iconv: "WINDOWS-1252", name: "Windows-1252" };

    fn read(content: &[u8]) -> Viewed {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a");
        std::fs::write(&file, content).unwrap();
        read_beginning(&file, LATIN, &crate::gfile::never()).unwrap()
    }

    fn text_of(viewed: Viewed) -> (String, Option<Cut>) {
        match viewed {
            Viewed::Text { text, cut } => (text.text, cut),
            other => panic!("not text: {other:?}"),
        }
    }

    #[test]
    fn a_small_file_is_read_whole() {
        assert_eq!(text_of(read(b"hello")), ("hello".to_owned(), None));
        assert!(matches!(read(b""), Viewed::Empty));
    }

    #[test]
    fn a_file_exactly_at_the_limit_is_shown_whole() {
        let (text, cut) = text_of(read(&vec![b'x'; VIEW_LIMIT as usize]));
        assert_eq!((text.len() as u64, cut), (VIEW_LIMIT, None));
    }

    /// A larger file shows its beginning, in whole lines, and says how much of how much —
    /// it used to be refused.
    #[test]
    fn a_larger_file_shows_its_beginning_in_whole_lines() {
        let line = b"0123456789abcdef\n";
        let content: Vec<u8> = line.iter().copied().cycle().take(2 * VIEW_LIMIT as usize).collect();
        let (text, cut) = text_of(read(&content));
        assert_eq!(cut, Some(Cut { shown: VIEW_LIMIT, size: 2 * VIEW_LIMIT }));
        assert!(text.ends_with('\n'));
        assert!(text.len() as u64 <= VIEW_LIMIT && text.len() as u64 > VIEW_LIMIT - 17);
    }

    /// Not text by its bytes, whatever its name: only the sample is read.
    #[test]
    fn what_is_not_text_is_named_with_its_type() {
        let mut content = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
        content.extend([0u8; 100]);
        content.extend(vec![b'x'; 3 * VIEW_LIMIT as usize]);
        match read(&content) {
            Viewed::Binary { name, kind, size } => {
                assert_eq!(name, "a");
                assert!(!kind.is_empty());
                assert_eq!(size, content.len() as u64);
            }
            other => panic!("taken for text: {other:?}"),
        }
    }

    /// What is not a file is not opened — a FIFO would wait for a writer for good — and is
    /// named, not an error.
    #[test]
    fn what_has_no_contents_is_not_opened_but_named() {
        let tmp = tempfile::TempDir::new().unwrap();
        let fifo = tmp.path().join("pipe");
        let name = std::ffi::CString::new(fifo.clone().into_os_string().into_encoded_bytes());
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.unwrap().as_ptr(), 0o600) }, 0);
        for path in [fifo.as_path(), tmp.path()] {
            match read_beginning(path, LATIN, &crate::gfile::never()) {
                Ok(Viewed::NoContents { name }) => {
                    assert_eq!(name, path.file_name().unwrap().to_string_lossy());
                }
                other => panic!("{} read as {other:?}", path.display()),
            }
        }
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
        assert!(read_beginning(&file, LATIN, &cancellable).is_err());
    }
}
