// SPDX-License-Identifier: GPL-3.0-or-later

//! Translation setup.
//!
//! The catalogue is installed application data, exactly like the GSettings schema, so
//! the same rule applies: its location is discovered at run time rather than baked in.
//! `make install` puts the compiled `.mo` files under `$PREFIX/share/locale`, and this
//! module looks through the XDG data directories for them. In debug builds it also
//! accepts the copy `build.rs` compiles into the build directory, which is what makes
//! `cargo run` show a translated interface without a system-wide install.
//!
//! # Why the C library
//!
//! The domain is bound through the libintl that ships with glibc, not through a
//! Rust-side catalogue. That is not a stylistic choice. The `.blp` templates mark their
//! labels `translatable`, and the substitution is performed by GtkBuilder — C code,
//! calling C `gettext()`. A catalogue living in Rust memory would never be consulted
//! for anything in the markup.
//!
//! # Why the default domain
//!
//! GTK offers no way to give a widget class template a translation domain of its own:
//! `gtk_widget_class_set_template()` takes no domain and there is no setter for one.
//! The builder therefore translates through the process-wide default domain, which is
//! why [`init`] calls `textdomain` and not just `bindtextdomain`.
//!
//! The two halves of the interface reach the catalogue by different routes, and they
//! have to agree on the domain. Markup goes through the default domain, as above.
//! Rust strings go through `tr!`, which calls `dgettext` with a domain it derives from
//! `module_path!()` — the first segment, i.e. the **crate name**. That the crate is
//! called `grustyfm` and [`DOMAIN`] is `"grustyfm"` is therefore load-bearing rather
//! than cosmetic: renaming the crate would silently send `tr!` to a catalogue that
//! does not exist, leaving the markup translated and the code not. `domain_is_the_crate_name`
//! below fails if the two ever drift apart.

use std::path::{Path, PathBuf};

use gettextrs::LocaleCategory;
use tracing::{debug, warn};

/// The gettext domain, and the base name of the `.mo` files.
pub const DOMAIN: &str = "grustyfm";

/// Prepares the process for translated output.
///
/// Call before anything builds a widget: templates are translated while they are
/// parsed, which happens the first time a class is instantiated.
///
/// Failure is not fatal and is deliberately not reported to the user. A missing
/// catalogue means every lookup returns its `msgid`, so the interface falls back to
/// English — degraded, but perfectly usable. Refusing to start would be a far worse
/// outcome than an untranslated window.
pub fn init() {
    // An empty locale name means "take it from the environment" (LC_ALL, LC_MESSAGES,
    // LANG). Without this call the C library stays in the "C" locale and translates
    // nothing, whatever the environment says.
    if gettextrs::setlocale(LocaleCategory::LcAll, "").is_none() {
        warn!("setlocale failed; the interface will not be translated");
    }

    let Some(dir) = locale_dir() else {
        warn!(domain = DOMAIN, "no message catalogue found; falling back to untranslated text");
        return;
    };

    if let Err(error) = gettextrs::bindtextdomain(DOMAIN, &dir) {
        warn!(dir = %dir.display(), %error, "bindtextdomain failed");
        return;
    }

    // The catalogues are UTF-8. Without this the encoding follows the locale, so a
    // user running a KOI8-R or CP1251 locale would get mojibake in GTK, which expects
    // UTF-8 unconditionally.
    if let Err(error) = gettextrs::bind_textdomain_codeset(DOMAIN, "UTF-8") {
        warn!(%error, "bind_textdomain_codeset failed");
    }

    if let Err(error) = gettextrs::textdomain(DOMAIN) {
        warn!(%error, "textdomain failed");
        return;
    }

    debug!(dir = %dir.display(), domain = DOMAIN, "message catalogue bound");
}

/// Finds the directory holding the compiled catalogues.
///
/// Search order: the build directory in debug builds, then the XDG data directories —
/// which is where `$PREFIX/share/locale` shows up for any prefix the user installed
/// under. Returns `None` when no catalogue is installed anywhere.
fn locale_dir() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    {
        let build_dir = PathBuf::from(env!("OUT_DIR")).join("locale");
        if holds_catalogue(&build_dir) {
            return Some(build_dir);
        }
    }

    let mut candidates: Vec<PathBuf> = glib::system_data_dirs();
    candidates.push(glib::user_data_dir());
    // The default of last resort. It is normally already in XDG_DATA_DIRS, but that
    // variable can be set to something narrower.
    candidates.push(PathBuf::from("/usr/share"));

    candidates
        .into_iter()
        .map(|dir| dir.join("locale"))
        .find(|dir| holds_catalogue(dir))
}

/// Whether `dir` looks like a locale root holding this application's catalogue,
/// i.e. contains at least one `<lang>/LC_MESSAGES/<DOMAIN>.mo`.
///
/// Testing for the file rather than for the directory matters: `/usr/share/locale`
/// exists on every desktop system and binding to it unconditionally would mask a
/// catalogue installed under another prefix.
fn holds_catalogue(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };

    entries.flatten().any(|entry| {
        entry
            .path()
            .join("LC_MESSAGES")
            .join(format!("{DOMAIN}.mo"))
            .is_file()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A locale root is recognised by the catalogue inside it, not by its own name.
    #[test]
    fn holds_catalogue_wants_the_mo_file() {
        let root = tempfile::tempdir().expect("temp dir");
        let locale = root.path().join("locale");

        std::fs::create_dir_all(locale.join("ru/LC_MESSAGES")).expect("create dirs");
        assert!(!holds_catalogue(&locale), "an empty LC_MESSAGES is not a catalogue");

        std::fs::write(locale.join("ru/LC_MESSAGES").join(format!("{DOMAIN}.mo")), b"")
            .expect("write mo");
        assert!(holds_catalogue(&locale), "the .mo file should have been found");
    }

    #[test]
    fn holds_catalogue_rejects_a_missing_directory() {
        assert!(!holds_catalogue(Path::new("/nonexistent/locale")));
    }

    /// `tr!` looks its strings up with `dgettext(<crate name>, …)`, while GtkBuilder
    /// uses the default domain that `init` binds to [`DOMAIN`]. If the crate is ever
    /// renamed without renaming the domain, the two part ways: the markup keeps its
    /// translations and every string in the code silently reverts to English. Nothing
    /// else in the build would notice, so it is checked here.
    #[test]
    fn domain_is_the_crate_name() {
        let crate_name = module_path!().split("::").next().expect("a module path");
        assert_eq!(
            crate_name, DOMAIN,
            "tr! derives its gettext domain from the crate name; keep DOMAIN in step with it"
        );
    }

    /// Another domain's catalogue must not be mistaken for ours — this is what stops
    /// `init` from binding to a system-wide /usr/share/locale that has no grustyfm.mo.
    #[test]
    fn holds_catalogue_ignores_a_foreign_domain() {
        let root = tempfile::tempdir().expect("temp dir");
        let locale = root.path().join("locale");

        std::fs::create_dir_all(locale.join("ru/LC_MESSAGES")).expect("create dirs");
        std::fs::write(locale.join("ru/LC_MESSAGES/nautilus.mo"), b"").expect("write mo");

        assert!(!holds_catalogue(&locale));
    }
}
