// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;
use gtk::{AboutDialog, ApplicationWindow, ScrolledWindow, TextView, Window, gio};
use tr::tr;
use tracing::error;

use super::AppWindow;

impl AppWindow {
    fn create_texture_from_svg_string(
        svg_content: &str,
        scale_factor: i32,
    ) -> Result<gtk::gdk::Texture, gtk::glib::Error> {
        let bytes = gtk::glib::Bytes::from(svg_content.as_bytes());
        let stream = gio::MemoryInputStream::from_bytes(&bytes);
        // About shows the logo at 128 logical pixels. Rasterize the SVG straight to
        // the physical size so GTK never upscales a finished bitmap.
        let size = 128 * scale_factor;
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
            &stream,
            size,
            size,
            true,
            gio::Cancellable::NONE,
        )?;

        Ok(gtk::gdk::Texture::for_pixbuf(&pixbuf))
    }

    fn update_about_logo(about: &AboutDialog) {
        const LOGO_SVG: &str = include_str!("../../assets/icons/io.github.artokarin.GrustyFM.svg");
        match Self::create_texture_from_svg_string(LOGO_SVG, about.scale_factor()) {
            Ok(texture) => about.set_logo(Some(&texture)),
            Err(e) => {
                error!(error = %e, "Failed to create texture from embedded SVG");
                about.set_logo_icon_name(Some("folder-manager"));
            }
        }
    }

    pub(crate) fn show_about_dialog(parent_window: &ApplicationWindow) {
        let about = AboutDialog::builder()
            .transient_for(parent_window)
            .modal(true)
            .program_name("GrustyFM")
            .version(env!("CARGO_PKG_VERSION"))
            .comments(tr!("A two-pane file manager in the Total Commander style"))
            .copyright("© 2025–2026 Oleg Lomakin")
            .license_type(gtk::License::Gpl30)
            .website("https://github.com/artokarin/grustyfm")
            .website_label("GitHub")
            .build();

        Self::update_about_logo(&about);
        // Re-rasterize when the dialog moves to a monitor with another scale.
        about.connect_scale_factor_notify(Self::update_about_logo);

        // Claude by its family name: Sonnet and Opus of several versions have worked on this.
        let authors = vec!["Oleg Lomakin <art.okarin@yandex.ru>", "Claude (Anthropic)"];
        about.set_authors(&authors);

        about.present();
    }

    /// Kept as a method so the call sites inside `app` read the way the rest of the
    /// module does. The dialog itself lives in [`crate::ui`], where `file_panel` can
    /// reach it too.
    pub(crate) fn show_error_dialog<W: IsA<gtk::Window>>(
        parent_window: &W,
        title: &str,
        message: &str,
    ) {
        crate::ui::error_dialog(parent_window, title, message);
    }

    /// The viewer's window, showing `content` — and its text, for what is read afterwards.
    pub(crate) fn show_content_viewer(
        parent_window: &ApplicationWindow,
        file_path: &std::path::Path,
        content: &str,
    ) -> (Window, gtk::TextBuffer) {
        // The viewer window
        let viewer_window = Window::builder()
            // Through the same formatter the panel uses, so a file inside an archive is
            // named by the archive rather than by its gvfs mount point.
            .title(tr!("View - {}", crate::utils::format_path_for_display(file_path)))
            .default_width(800)
            .default_height(600)
            .transient_for(parent_window)
            .modal(false)
            .build();

        let text_view = TextView::new();
        text_view.set_editable(false);
        text_view.set_cursor_visible(false);
        text_view.set_monospace(true);

        let text_buffer = text_view.buffer();
        text_buffer.set_text(content);

        let scrolled = ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        scrolled.set_child(Some(&text_view));

        viewer_window.set_child(Some(&scrolled));
        viewer_window.present();
        (viewer_window, text_buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gtk::test]
    #[ignore = "requires a display; run under Xvfb with GDK_SCALE=1 and GDK_SCALE=2"]
    fn about_logo_has_enough_pixels_for_the_window_scale() {
        let parent = ApplicationWindow::builder().build();
        parent.present();
        AppWindow::show_about_dialog(&parent);

        let context = gtk::glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }

        let about = Window::list_toplevels()
            .into_iter()
            .find_map(|window| window.downcast::<AboutDialog>().ok())
            .expect("About dialog should be open");
        let texture = about.logo().unwrap().downcast::<gtk::gdk::Texture>().unwrap();
        // About displays the logo at 128 logical pixels. Run with GDK_SCALE=2
        // as well as GDK_SCALE=1 to catch upscaling of a low-resolution texture.
        let required_pixels = 128 * about.scale_factor();
        let actual_size = (texture.width(), texture.height());
        about.close();
        parent.close();

        assert_eq!(actual_size, (required_pixels, required_pixels));
    }
}
