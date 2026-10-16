//! The path entry: reading what was typed into it, and going there.

use gtk::gio;
use gtk::prelude::*;
use std::path::PathBuf;

use crate::location::{self, Target};
use crate::utils;

use super::FilePanel;

impl FilePanel {
    /// Reads a line typed into the path entry, or into the connect dialog, against where
    /// this panel stands. See [`location::interpret`].
    pub(super) fn interpret_typed(&self, text: &str) -> Option<Target> {
        let current = self.current_path();
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let gvfs_root = crate::remote::gvfs_root();
        let schemes: Vec<String> = gio::Vfs::default()
            .supported_uri_schemes()
            .into_iter()
            .map(String::from)
            .collect();
        let known = self.known_places();

        location::interpret(
            text,
            &location::Context {
                current: &current,
                home: &home,
                gvfs_root: gvfs_root.as_deref(),
                schemes: &schemes,
                known: &known,
            },
        )
    }

    /// The places whose text in the entry is known to lead somewhere: the folder the panel
    /// is in and every one above it, each as the entry would show it.
    ///
    /// Cheap enough to build on every keystroke: mapping a gvfs path back to its address is
    /// 4.4 µs (see [`crate::remote::display`]), and a path is a dozen components deep.
    fn known_places(&self) -> Vec<(String, PathBuf)> {
        let current = self.current_path();
        current
            .ancestors()
            .map(|place| (utils::format_path_for_display(place), place.to_path_buf()))
            .collect()
    }
}
