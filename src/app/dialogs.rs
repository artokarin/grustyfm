use gtk::prelude::*;
use gtk::{
    ApplicationWindow, Box, HeaderBar, Orientation, Window, ScrolledWindow,
    TextView, AboutDialog, AlertDialog, gio,
};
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
        const LOGO_SVG: &str = include_str!("../../assets/icons/org.github.grustyfm.svg");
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
            .program_name("GRustyFM")
            .version("0.1.0")
            .comments(tr!("A two-pane file manager in the Total Commander style"))
            .copyright("© 2025")
            .license_type(gtk::License::MitX11)
            .website("https://github.com/artokarin/grustyfm")
            .website_label("GitHub")
            .build();

        Self::update_about_logo(&about);
        // Re-rasterize when the dialog moves to a monitor with another scale.
        about.connect_scale_factor_notify(Self::update_about_logo);

        let authors = vec!["Oleg Lomakin <art.okarin@yandex.ru>"];
        about.set_authors(&authors);

        let artists = vec!["Claude Sonnet"];
        about.set_artists(&artists);

        about.present();
    }

    pub(crate) fn show_shortcuts_window(parent_window: &ApplicationWindow) {
        // A hotkeys window of our own, in the style of the system one
        let shortcuts_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(tr!("Keyboard Shortcuts"))
            .default_width(600)
            .default_height(500)
            .resizable(false)
            .build();

        // The header
        let header_bar = HeaderBar::new();
        header_bar.set_title_widget(Some(&gtk::Label::new(Some(&tr!("Keyboard Shortcuts")))));
        shortcuts_window.set_titlebar(Some(&header_bar));

        // The main container
        let main_box = Box::new(Orientation::Vertical, 20);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(30);
        main_box.set_margin_end(30);

        // The scrollable area
        let scrolled = ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_vexpand(true);

        let content_box = Box::new(Orientation::Vertical, 24);
        scrolled.set_child(Some(&content_box));

        // The file-operations group
        let file_ops_frame = gtk::Frame::new(Some(&tr!("File operations")));
        let file_ops_box = Box::new(Orientation::Vertical, 8);
        file_ops_box.set_margin_top(12);
        file_ops_box.set_margin_bottom(12);
        file_ops_box.set_margin_start(16);
        file_ops_box.set_margin_end(16);

        let file_shortcuts = [
            ("F2", tr!("Rename"), tr!("Rename the file or folder")),
            ("F3", tr!("View"), tr!("Open the file in the viewer")),
            ("F4", tr!("Edit"), tr!("Open the file in the editor")),
            ("F5", tr!("Copy"), tr!("Copy to the opposite panel")),
            ("F6", tr!("Move"), tr!("Move to the opposite panel")),
            ("F7", tr!("New folder"), tr!("Create a new folder")),
            ("F8", tr!("Delete"), tr!("Move to the wastebasket")),
        ];

        for (key, title, description) in file_shortcuts.iter() {
            let shortcut_row = Box::new(Orientation::Horizontal, 16);

            // The key
            let key_box = Box::new(Orientation::Horizontal, 0);
            key_box.add_css_class("card");
            key_box.set_margin_top(4);
            key_box.set_margin_bottom(4);
            key_box.set_margin_start(8);
            key_box.set_margin_end(8);

            let key_label = gtk::Label::new(Some(key));
            key_label.add_css_class("monospace");
            key_label.set_size_request(60, 30);
            key_label.set_halign(gtk::Align::Center);
            key_label.set_valign(gtk::Align::Center);
            key_box.append(&key_label);

            // The description
            let info_box = Box::new(Orientation::Vertical, 2);
            let title_label = gtk::Label::new(Some(title.as_str()));
            title_label.add_css_class("heading");
            title_label.set_halign(gtk::Align::Start);

            let desc_label = gtk::Label::new(Some(description.as_str()));
            desc_label.add_css_class("dim-label");
            desc_label.set_halign(gtk::Align::Start);
            desc_label.set_wrap(true);

            info_box.append(&title_label);
            info_box.append(&desc_label);

            shortcut_row.append(&key_box);
            shortcut_row.append(&info_box);
            file_ops_box.append(&shortcut_row);
        }

        file_ops_frame.set_child(Some(&file_ops_box));
        content_box.append(&file_ops_frame);

        // The navigation group
        let nav_frame = gtk::Frame::new(Some(&tr!("Navigation")));
        let nav_box = Box::new(Orientation::Vertical, 8);
        nav_box.set_margin_top(12);
        nav_box.set_margin_bottom(12);
        nav_box.set_margin_start(16);
        nav_box.set_margin_end(16);

        let nav_shortcuts = [
            ("Tab", tr!("Switch panel"), tr!("Switch between the left and right panels")),
            ("Ctrl+H", tr!("Hidden files"), tr!("Show or hide hidden files")),
            ("Alt+\u{2190}", tr!("Back in history"), tr!("Go to the previous folder in the navigation history")),
            ("Alt+\u{2192}", tr!("Forward in history"), tr!("Go to the next folder in the navigation history")),
        ];

        for (key, title, description) in nav_shortcuts.iter() {
            let shortcut_row = Box::new(Orientation::Horizontal, 16);

            // The key
            let key_box = Box::new(Orientation::Horizontal, 0);
            key_box.add_css_class("card");
            key_box.set_margin_top(4);
            key_box.set_margin_bottom(4);
            key_box.set_margin_start(8);
            key_box.set_margin_end(8);

            let key_label = gtk::Label::new(Some(key));
            key_label.add_css_class("monospace");
            key_label.set_size_request(80, 30);
            key_label.set_halign(gtk::Align::Center);
            key_label.set_valign(gtk::Align::Center);
            key_box.append(&key_label);

            // The description
            let info_box = Box::new(Orientation::Vertical, 2);
            let title_label = gtk::Label::new(Some(title));
            title_label.add_css_class("heading");
            title_label.set_halign(gtk::Align::Start);

            let desc_label = gtk::Label::new(Some(description));
            desc_label.add_css_class("dim-label");
            desc_label.set_halign(gtk::Align::Start);
            desc_label.set_wrap(true);

            info_box.append(&title_label);
            info_box.append(&desc_label);

            shortcut_row.append(&key_box);
            shortcut_row.append(&info_box);
            nav_box.append(&shortcut_row);
        }

        nav_frame.set_child(Some(&nav_box));
        content_box.append(&nav_frame);

        main_box.append(&scrolled);

        // The close button
        let button_box = Box::new(Orientation::Horizontal, 0);
        button_box.set_halign(gtk::Align::Center);

        let close_button = gtk::Button::with_label(&tr!("Close"));
        close_button.add_css_class("suggested-action");
        close_button.set_size_request(120, -1);

        let window_clone = shortcuts_window.clone();
        close_button.connect_clicked(move |_| {
            window_clone.close();
        });

        button_box.append(&close_button);
        main_box.append(&button_box);

        shortcuts_window.set_child(Some(&main_box));
        shortcuts_window.present();
    }

    pub(crate) fn show_error_dialog<W: IsA<gtk::Window>>(parent_window: &W, title: &str, message: &str) {
        let dialog = AlertDialog::builder()
            .modal(true)
            .message(title)
            .detail(message)
            .buttons(vec![tr!("OK")])
            .default_button(0)
            .build();

        dialog.choose(Some(parent_window), Some(&gio::Cancellable::new()), |_result| {
            // The dialog closes by itself
        });
    }

    pub(crate) fn show_content_viewer(parent_window: &ApplicationWindow, file_path: &std::path::Path, content: &str) {
        // The viewer window
        let viewer_window = Window::builder()
            .title(tr!("View - {}", file_path.display()))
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
