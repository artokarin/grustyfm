// SPDX-License-Identifier: GPL-3.0-or-later

//! The window's size and the divider between the panels, kept from one run to the next.
//!
//! As the gtk-rs book does it: the size is written when the window is closed —
//! `default_size`, which GTK keeps as the size of the window not maximized, so a maximized
//! one comes back to it when restored — and set again with `set_default_size` before the
//! window is shown, maximized after it if it was.
//!
//! The divider is kept as the share of the width the left panel takes, so a window of
//! another size is divided in the same proportion. It can only be put in place once the
//! panels have a width, at their first allocation; GTK keeps the proportion from then on,
//! both panels being resizable. With `remember-panel-split` off the panels start even.

use std::cell::RefCell;
use std::rc::Rc;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};

use super::AppWindow;

pub(crate) const WIDTH_KEY: &str = "window-width";
pub(crate) const HEIGHT_KEY: &str = "window-height";
pub(crate) const MAXIMIZED_KEY: &str = "window-maximized";
pub(crate) const SPLIT_KEY: &str = "panel-split";
pub(crate) const REMEMBER_SPLIT_KEY: &str = "remember-panel-split";

/// Both panels of one width.
const EVEN: f64 = 0.5;
/// The narrowest share either panel is given, and the widest: the schema's range.
const MIN_SHARE: f64 = 0.05;
const MAX_SHARE: f64 = 0.95;
/// The size the schema allows, either way: a value outside it is refused when written.
const MIN_SIDE: i32 = 360;
const MAX_SIDE: i32 = 20000;

/// A share that can be used: within the schema's range; even, for one that is no number.
pub(crate) fn sane_share(share: f64) -> f64 {
    if share.is_finite() {
        share.clamp(MIN_SHARE, MAX_SHARE)
    } else {
        EVEN
    }
}

/// Where the divider goes in panes `width` wide, for the left panel to take `share`.
pub(crate) fn position_for(share: f64, width: i32) -> i32 {
    // Within an i32 whatever the share: it is at most 0.95 of the width.
    (sane_share(share) * f64::from(width)).round() as i32
}

/// The share the left panel takes with the divider at `position` in panes `width` wide;
/// `None` before the panes have a width.
pub(crate) fn share_of(position: i32, width: i32) -> Option<f64> {
    (width > 0).then(|| sane_share(f64::from(position) / f64::from(width)))
}

impl AppWindow {
    /// The size and the state the window was closed in, and the divider where it was — or
    /// in the middle, with `remember-panel-split` off. Before the window is shown.
    pub(super) fn restore_size(&self, settings: &gio::Settings) {
        self.set_default_size(settings.int(WIDTH_KEY), settings.int(HEIGHT_KEY));
        if settings.boolean(MAXIMIZED_KEY) {
            self.maximize();
        }
        let share = if settings.boolean(REMEMBER_SPLIT_KEY) {
            settings.double(SPLIT_KEY)
        } else {
            EVEN
        };
        self.divide_once_allocated(share);

        // Turned off, the setting shows what it does at once.
        settings.connect_changed(
            Some(REMEMBER_SPLIT_KEY),
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |settings, key| {
                    if !settings.boolean(key) {
                        window.divide(EVEN);
                    }
                }
            ),
        );
    }

    /// Writes the window's size and state, and where the panels are divided.
    pub(super) fn save_size(&self) {
        let Some(settings) = self.imp().settings.get() else { return };
        let (width, height) = self.default_size();
        let panes = self.imp().panes.get();
        let mut written = vec![
            settings.set_boolean(MAXIMIZED_KEY, self.is_maximized()),
        ];
        // Never set, a side is 0 or less: GTK took the window's natural size, and there is
        // nothing to keep.
        if width > 0 && height > 0 {
            written.push(settings.set_int(WIDTH_KEY, width.clamp(MIN_SIDE, MAX_SIDE)));
            written.push(settings.set_int(HEIGHT_KEY, height.clamp(MIN_SIDE, MAX_SIDE)));
        }
        if let Some(share) = share_of(panes.position(), panes.width()) {
            written.push(settings.set_double(SPLIT_KEY, share));
        }
        for error in written.into_iter().filter_map(Result::err) {
            tracing::warn!(%error, "The window's size could not be kept");
        }
    }

    /// Puts the divider where the left panel takes `share`, now.
    fn divide(&self, share: f64) {
        let panes = self.imp().panes.get();
        panes.set_position(position_for(share, panes.width()));
    }

    /// Puts the divider at `share` once the panes have a width: at their first allocation,
    /// which is when GtkPaned works out `max-position` and says so.
    fn divide_once_allocated(&self, share: f64) {
        let panes = self.imp().panes.get();
        let handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
        let id = panes.connect_notify_local(
            Some("max-position"),
            glib::clone!(
                #[strong]
                handler,
                move |panes, _| {
                    let width = panes.width();
                    if width <= 0 {
                        return;
                    }
                    panes.set_position(position_for(share, width));
                    if let Some(id) = handler.borrow_mut().take() {
                        panes.disconnect(id);
                    }
                }
            ),
        );
        handler.replace(Some(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_is_kept_within_the_schemas_range() {
        assert_eq!(sane_share(0.3), 0.3);
        assert_eq!(sane_share(0.0), MIN_SHARE);
        assert_eq!(sane_share(1.0), MAX_SHARE);
        assert_eq!(sane_share(-4.0), MIN_SHARE);
        assert_eq!(sane_share(f64::NAN), EVEN);
        assert_eq!(sane_share(f64::INFINITY), EVEN);
    }

    #[test]
    fn the_divider_goes_where_the_share_says() {
        assert_eq!(position_for(0.5, 1200), 600);
        assert_eq!(position_for(0.3, 1000), 300);
        assert_eq!(position_for(0.0, 1000), 50);
        assert_eq!(position_for(f64::NAN, 801), 401);
    }

    #[test]
    fn the_share_is_read_off_the_divider_once_there_is_a_width() {
        assert_eq!(share_of(300, 1000), Some(0.3));
        assert_eq!(share_of(990, 1000), Some(MAX_SHARE));
        assert_eq!(share_of(300, 0), None);
        // Kept and put back, a share comes out where it went in.
        let width = 1366;
        let share = share_of(position_for(0.37, width), width).unwrap();
        assert!((share - 0.37).abs() < 1.0 / f64::from(width));
    }
}
