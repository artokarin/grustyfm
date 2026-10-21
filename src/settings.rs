// SPDX-License-Identifier: GPL-3.0-or-later

//! Locating the GSettings schema and building the settings object.
//!
//! The schema is installed application data, just like the .desktop file and the
//! icons. Its path therefore cannot be decided at compile time: the build directory
//! exists only on the developer's machine. In production the schema is looked up in
//! the system schema directories ($XDG_DATA_DIRS/glib-2.0/schemas), where
//! `make install` puts it.

use gtk::gio::{self, Settings, SettingsSchemaSource};
use tr::tr;
use tracing::debug;

use crate::APP_ID;

/// Looks the settings schema up and builds a `Settings` object from it.
///
/// Search order: the system schema directories, then — in debug builds only — the
/// build directory, where `build.rs` puts the schema. The latter is what lets
/// `cargo run` work without a system-wide install; that path never reaches a release
/// binary.
///
/// # Errors
///
/// Returns `Err` with a message for the user when the schema is nowhere to be found.
/// That means a broken installation: `gio::Settings::new()` would abort the process
/// through `g_error()` in that case, which is why the check happens up front.
pub fn load() -> Result<Settings, String> {
    let system_source = SettingsSchemaSource::default();

    if let Some(schema) = system_source.as_ref().and_then(|src| src.lookup(APP_ID, true)) {
        debug!(schema = APP_ID, "GSettings schema found in the system directories");
        return Ok(Settings::new_full(&schema, gio::SettingsBackend::NONE, None));
    }

    #[cfg(debug_assertions)]
    {
        let build_dir = env!("OUT_DIR");
        match SettingsSchemaSource::from_directory(build_dir, system_source.as_ref(), true) {
            Ok(source) => match source.lookup(APP_ID, true) {
                Some(schema) => {
                    debug!(dir = build_dir, "GSettings schema taken from the build directory");
                    return Ok(Settings::new_full(&schema, gio::SettingsBackend::NONE, None));
                }
                None => tracing::warn!(dir = build_dir, schema = APP_ID, "the schema is not in the build directory"),
            },
            Err(error) => {
                tracing::warn!(dir = build_dir, %error, "could not read the schemas from the build directory");
            }
        }
    }

    // The line break separates the diagnosis from what to do about it; keep it.
    Err(tr!(
        "The GSettings schema \"{}\" is not installed.\nInstall the application: sudo make install",
        APP_ID
    ))
}
