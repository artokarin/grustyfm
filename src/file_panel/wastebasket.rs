// SPDX-License-Identifier: GPL-3.0-or-later

//! The bar under the path while the panel is in the wastebasket, as Nautilus's banner: how
//! much it holds, and the buttons that put back and empty.
//!
//! The panel only shows it. Putting back and emptying ask first and report after, which is
//! the window's, so the buttons hand the panel to it ([`FilePanel::set_on_wastebasket_callback`]).

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use tr::tr;

use super::FilePanel;

/// What the bar's buttons ask the window for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Put back what is marked, or the row under the cursor.
    Restore,
    Empty,
}

/// The bar drawn as the path's field is, so the two read as one block: libadwaita's own
/// `AdwBanner` takes one button, and this one has two.
fn install_bar_css() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let provider = gtk::CssProvider::new();
        provider.load_from_string(
            ".trash-bar { background-color: alpha(currentColor, .1); border-radius: 6px; padding: 3px 3px 3px 12px; }",
        );
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    });
}

impl FilePanel {
    /// Who puts back and empties: the window.
    pub fn set_on_wastebasket_callback<F>(&self, callback: F)
    where
        F: Fn(&FilePanel, Ask) + 'static,
    {
        *self.imp().on_wastebasket_callback.borrow_mut() = Some(Box::new(callback));
    }

    pub(super) fn connect_wastebasket(&self) {
        install_bar_css();
        let imp = self.imp();
        for (button, ask) in
            [(imp.trash_restore.get(), Ask::Restore), (imp.trash_empty.get(), Ask::Empty)]
        {
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_| {
                    let imp = panel.imp();
                    let callback = imp.on_wastebasket_callback.borrow();
                    if let Some(callback) = callback.as_ref() {
                        callback(&panel, ask);
                    }
                }
            ));
        }
    }

    /// Whether the panel stands in the wastebasket: its top, or a folder in it.
    pub fn in_wastebasket(&self) -> bool {
        !self.showing_results() && crate::trash::is_inside(&self.current_path())
    }

    /// Shows the bar while the panel is in the wastebasket, saying how much it holds:
    /// counted afresh, every trash's — gvfsd-trash's `trash::item-count`, asked without
    /// waiting, the bar filled in when it answers.
    pub(super) fn sync_wastebasket_bar(&self) {
        let imp = self.imp();
        let inside = self.in_wastebasket();
        imp.trash_bar.set_visible(inside);
        if !inside {
            return;
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            async move {
                let asked = gio::File::for_uri(crate::trash::ADDRESS)
                    .query_info_future(
                        "trash::item-count",
                        gio::FileQueryInfoFlags::NONE,
                        glib::Priority::DEFAULT,
                    )
                    .await;
                let count = asked.map_or(0, |info| info.attribute_uint32("trash::item-count"));
                if panel.in_wastebasket() {
                    panel.show_wastebasket_count(count as usize);
                }
            }
        ));
    }

    /// The bar's line and buttons, for `count` items.
    fn show_wastebasket_count(&self, count: usize) {
        let imp = self.imp();
        let text = if count == 0 {
            tr!("The wastebasket is empty")
        } else {
            tr!("{n} item in the wastebasket" | "{n} items in the wastebasket" % count)
        };
        imp.trash_label.set_text(&text);
        // Putting back is of the items themselves, which are listed at the top.
        imp.trash_restore.set_visible(count > 0 && crate::trash::is_top(&self.current_path()));
        imp.trash_empty.set_visible(count > 0);
    }
}
