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
//! Rust strings go through `tr!`, which hands each to the translator [`init`] registers
//! for this crate, [`Catalogue`], and that names [`DOMAIN`] in every lookup.
//!
//! # Why a translator of our own
//!
//! `tr` comes with one, on gettext-rs 0.7, whose `setlocale` is unsound — safe to call
//! from any thread while it changes the locale under all of them (RUSTSEC-2026-0244) —
//! and there is no release of `tr` on a later gettext-rs. So `tr` is the macro alone
//! (`default-features = false`), and [`Catalogue`] does what its backend did: `dgettext`
//! and `dngettext`, a context joined to its msgid as GNU gettext joins them. A `tr!`
//! before [`init`] comes back as it was written.
//!
//! # Who sets the locale
//!
//! GTK: `gtk_init` calls `setlocale(LC_ALL, "")` itself — the locale the environment
//! asks for — unless `gtk_disable_setlocale` was called first, and nothing here calls
//! it. So [`init`] makes no such call of its own: it would be the same call a moment
//! earlier, and in gettext-rs an `unsafe` one, as `setlocale` races every other thread
//! that reads the locale or the environment. Nothing needs the locale before GTK's
//! initialisation either: binding the domain does not, and gettext reads the locale at
//! each lookup, not at the binding. `adw::init` comes right after [`init`] in `main`,
//! and GTK sets the locale before it even opens the display, so the one message that
//! can come before it — that libadwaita would not start — is translated too.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use tracing::{debug, warn};

/// The gettext domain, and the base name of the `.mo` files.
pub const DOMAIN: &str = "grustyfm";

/// Prepares the process for translated output: the catalogue bound, `tr!` led to it. The
/// locale is GTK's to set (see the module's notes).
///
/// Call before anything builds a widget: templates are translated while they are
/// parsed, which happens the first time a class is instantiated.
///
/// Failure is not fatal and is deliberately not reported to the user. A missing
/// catalogue means every lookup returns its `msgid`, so the interface falls back to
/// English — degraded, but perfectly usable. Refusing to start would be a far worse
/// outcome than an untranslated window.
pub fn init() {
    tr::set_translator!(Catalogue);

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

/// What `tr!` looks its strings up through: the catalogue of [`DOMAIN`], in the locale
/// [`init`] set.
struct Catalogue;

impl tr::Translator for Catalogue {
    fn translate<'a>(&'a self, msgid: &'a str, context: Option<&'a str>) -> Cow<'a, str> {
        Cow::Owned(match context {
            Some(context) => {
                without_context(gettextrs::dgettext(DOMAIN, with_context(context, msgid)))
            }
            None => gettextrs::dgettext(DOMAIN, msgid),
        })
    }

    fn ntranslate<'a>(
        &'a self,
        n: u64,
        singular: &'a str,
        plural: &'a str,
        context: Option<&'a str>,
    ) -> Cow<'a, str> {
        // gettext-rs takes a u32. Past it, the last digits are what a language's plural
        // rule looks at, and they stay; a million more keeps it off "one".
        let n = u32::try_from(n).unwrap_or((n % 1_000_000) as u32 + 1_000_000);
        Cow::Owned(match context {
            Some(context) => without_context(gettextrs::dngettext(
                DOMAIN,
                with_context(context, singular),
                with_context(context, plural),
                n,
            )),
            None => gettextrs::dngettext(DOMAIN, singular, plural, n),
        })
    }
}

/// A msgid with its context, as GNU gettext's `pgettext` builds the key: the context,
/// EOT, the msgid.
fn with_context(context: &str, msgid: &str) -> String {
    format!("{context}\u{4}{msgid}")
}

/// What a lookup by [`with_context`] gave back, shown: a translation as it is, and a key
/// that found none — gettext then hands back the key — as its msgid alone.
fn without_context(found: String) -> String {
    match found.split_once('\u{4}') {
        Some((_, msgid)) => msgid.to_owned(),
        None => found,
    }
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

    candidates.into_iter().map(|dir| dir.join("locale")).find(|dir| holds_catalogue(dir))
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

    entries
        .flatten()
        .any(|entry| entry.path().join("LC_MESSAGES").join(format!("{DOMAIN}.mo")).is_file())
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

    /// With no catalogue to find it in — the tests' C locale — a string comes back as it
    /// was written: without its context, which a key that finds nothing still carries.
    #[test]
    fn an_untranslated_string_comes_back_without_its_context() {
        use tr::Translator;
        assert_eq!(Catalogue.translate("Folder", None), "Folder");
        assert_eq!(Catalogue.translate("Folder", Some("shown in place of a size")), "Folder");
        let items = |n| Catalogue.ntranslate(n, "{n} item", "{n} items", Some("a count"));
        assert_eq!(items(1), "{n} item");
        assert_eq!(items(2), "{n} items");
        assert_eq!(items(0), "{n} items");
        assert_eq!(items(u64::from(u32::MAX) + 2), "{n} items", "past u32, still not one");
    }

    /// The strings of one entry of a catalogue, by what each is: `msgid`, `msgstr[0]`, …
    fn strings_of(entry: &str) -> Vec<(&str, String)> {
        let mut strings: Vec<(&str, String)> = Vec::new();
        for line in entry.lines().filter(|line| !line.starts_with('#')) {
            let (key, quoted) = line.split_once('"').expect("a line of an entry has a string");
            let text = quoted.strip_suffix('"').expect("a string is closed");
            match (key.trim(), strings.last_mut()) {
                ("", Some((_, last))) => last.push_str(text),
                (key, _) => strings.push((key, text.to_owned())),
            }
        }
        strings
    }

    /// What is put into a message, `{}` or `{n}`, sorted.
    fn filled_in(text: &str) -> Vec<&str> {
        let mut places: Vec<&str> = text
            .match_indices('{')
            .filter_map(|(at, _)| Some(&text[at..=at + text[at..].find('}')?]))
            .collect();
        places.sort();
        places
    }

    /// A translation has the places of what is put into it that its message has. `msgfmt
    /// --check` does not ask: "Could not connect: {}" went for months with a piece of another
    /// message on its end, a second `{}` and all, and that is what a wrong password showed.
    #[test]
    fn a_translation_takes_what_its_message_takes() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("po");
        let mut seen = 0;
        for language in std::fs::read_to_string(folder.join("LINGUAS")).unwrap().lines() {
            let language = language.split('#').next().unwrap().trim();
            if language.is_empty() {
                continue;
            }
            let catalogue = std::fs::read_to_string(folder.join(format!("{language}.po"))).unwrap();
            for entry in catalogue.split("\n\n") {
                let strings = strings_of(entry);
                let of = |key: &str| strings.iter().find(|(name, _)| *name == key);
                // Of a message with a plural, by the plural: the singular may say "one file".
                let Some((_, message)) = of("msgid_plural").or_else(|| of("msgid")) else {
                    continue;
                };
                for (key, text) in strings.iter().filter(|(key, _)| key.starts_with("msgstr")) {
                    // Not translated yet, which is shown in English.
                    if !text.is_empty() && !message.is_empty() {
                        assert_eq!(
                            filled_in(text),
                            filled_in(message),
                            "{language}: {key} of {message:?} is {text:?}"
                        );
                        seen += 1;
                    }
                }
            }
        }
        assert!(seen > 0, "no translation was looked at");
    }

    #[test]
    fn a_translation_is_shown_as_it_is_and_a_key_as_its_msgid() {
        assert_eq!(without_context("Папка".to_owned()), "Папка");
        assert_eq!(without_context(with_context("a size", "Folder")), "Folder");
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
