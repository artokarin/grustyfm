// SPDX-License-Identifier: GPL-3.0-or-later

//! Reading what was typed into the path entry.
//!
//! One function, [`interpret`], and no I/O in it: everything it needs to know about the
//! world — where the panel stands, where home is, which URI schemes gvfs serves, what the
//! places on the way are shown as — is handed to it in a [`Context`]. So every rule below
//! is a unit test, and the panel only has to say what is true *now*.
//!
//! What comes in is whatever the user had to hand: a path, an address, a path relative to
//! the folder the panel is in, something pasted from a terminal with quotes or escapes
//! around it, an scp-style `host:/path`, a Windows share as `\\server\share`. What goes
//! out is either a path on this machine or an address for gvfs to mount.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::path::{Component, Path, PathBuf};

use crate::remote::Landing;

/// Where a line typed into the path entry leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A path on this machine — or under a gvfs mount that is already up, which is a path
    /// on this machine too.
    Local(PathBuf),
    /// A location that has to be mounted before it can be walked into.
    Remote { uri: String, landing: Landing },
}

/// What [`interpret`] needs to know about the world.
pub struct Context<'a> {
    /// The folder the panel is in: what a relative path is relative to.
    pub current: &'a Path,
    pub home: &'a Path,
    /// Where gvfs mounts, so that `..` at the top of a share or an archive does what the
    /// ".." row does there.
    pub gvfs_root: &'a Path,
    /// The URI schemes gvfs serves on this machine — `gio::Vfs::supported_uri_schemes`.
    pub schemes: &'a [String],
    /// Places whose text in the entry is not their path: `(as shown, real path)`.
    ///
    /// The path entry shows a share as its address, a folder inside an archive as the
    /// archive's own path with the inside appended, and a Google Drive folder by its title.
    /// None of those is a path, and the titles are not even always an address that gvfs
    /// can resolve (see [`crate::remote::display`]). But the panel knows the real path of
    /// every place it is showing — the folder it is in and each one above it — so an edit
    /// of what the entry says is read against those.
    pub known: &'a [(String, PathBuf)],
    /// Where a panel stands to show the wastebasket ([`crate::trash::root`]): what
    /// `trash:///` leads to.
    pub trash: &'a Path,
}

/// Reads a line typed into the path entry; `None` when there is nothing in it.
///
/// The rules, in the order they are tried:
///
/// 1. Whitespace around it goes, and so does a pair of quotes around the whole of it —
///    a path copied from a terminal often comes with either. Not from a [`Context::known`]
///    place as it was put into the entry: a name may end in a space, and F5 with the other
///    panel in `Photos ` made a `Photos` beside it, or poured the files into the one there.
/// 2. Text that starts with one of the [`Context::known`] places is read against that
///    place's real path. The longest one wins.
/// 3. `~` is the home folder, and `trash:///` the wastebasket — read here, not by gvfs,
///    whose `trash:///` has no path to stand in (see [`crate::trash`]).
/// 4. `\\server\share\folder` is a Windows share, reached through smb.
/// 5. A URI is an address — but a scheme counts only if gvfs serves it, or if `://`
///    follows it. Otherwise `example-server:/mnt` would be an address with the scheme
///    "example-server", which is how it used to be read.
/// 6. `[user@]host:/path` is what scp and rsync call a path on another machine, and it is
///    read as sftp. `[user@]host:` alone is the server, and lands where the server says
///    to start, as `sftp://host/` does from the network menu.
/// 7. Anything else is a path, relative to the panel's folder unless it starts with `/`.
///    A backslash escapes the character after it, as a shell's does.
///
/// `.` and `..` are resolved here, as text, rather than left for the filesystem: `..` is
/// asked of [`crate::remote::parent_of`], so it leads where the ".." row leads — nowhere
/// at the top of a share, and to the folder the archive lives in at the top of an
/// archive, where the real parent is the gvfs directory. A trailing slash goes too, so
/// `/a/`, `/a/.` and `/a` are one place and one history entry.
pub fn interpret(text: &str, cx: &Context) -> Option<Target> {
    if text.trim() != text
        && let Some((_, real)) =
            cx.known.iter().find(|(shown, _)| rest_after(text, shown) == Some(""))
    {
        return Some(Target::Local(real.clone()));
    }

    let text = unquoted(text.trim());
    if text.is_empty() {
        return None;
    }

    if let Some(target) = within_known_place(text, cx) {
        return Some(target);
    }

    if text == "~" {
        return Some(Target::Local(cx.home.to_path_buf()));
    }
    if let Some(rest) = text.strip_prefix("trash:") {
        // Below the top, an item by its name in the trash: the same as the name it had,
        // unless that was taken there. The entry's own text is a known place already.
        return Some(Target::Local(walk(cx.trash, rest.trim_start_matches('/'), cx.gvfs_root)));
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return Some(Target::Local(walk(cx.home, &unescaped(rest), cx.gvfs_root)));
    }

    if let Some(uri) = windows_share(text) {
        return Some(remote(uri, Landing::Exactly));
    }

    if let Some(target) = uri(text, cx.schemes) {
        return Some(target);
    }

    if let Some(target) = scp_location(text) {
        return Some(target);
    }

    let path = unescaped(text);
    let base = if path.starts_with('/') { Path::new("/") } else { cx.current };
    Some(Target::Local(walk(base, &path, cx.gvfs_root)))
}

/// Reads the location of a place in the history, which is no typed line: a path is that path to
/// the last space of its name, with nothing in it to be undone ([`interpret`] took the space for
/// a slip and a backslash for an escape, and the panel went to another folder, or to none). What
/// is no path is an address, and read as one.
pub fn remembered(location: &str, cx: &Context) -> Option<Target> {
    if location.starts_with('/') {
        return Some(Target::Local(PathBuf::from(location)));
    }
    interpret(location, cx)
}

/// Whether a line typed into the path entry asks for the recent files, which are a list
/// and no place: `recent:///`, as GNOME writes it.
pub fn is_recent(text: &str) -> bool {
    unquoted(text.trim()).strip_prefix("recent:").is_some_and(|rest| rest.chars().all(|c| c == '/'))
}

fn remote(uri: String, landing: Landing) -> Target {
    Target::Remote { uri, landing }
}

/// The text inside a pair of matching quotes, or the text itself.
fn unquoted(text: &str) -> &str {
    for quote in ['\'', '"'] {
        if text.len() >= 2 && text.starts_with(quote) && text.ends_with(quote) {
            return &text[1..text.len() - 1];
        }
    }
    text
}

/// Shell escapes undone: `My\ Files` is `My Files`.
///
/// Applied to paths only. In a URI a backslash means nothing to undo, and a Windows share
/// is made of them.
fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            // A trailing backslash has nothing to escape and is kept as it was.
            out.push(chars.next().unwrap_or('\\'));
        } else {
            out.push(c);
        }
    }
    out
}

/// `text` read against the longest known place it starts with.
fn within_known_place(text: &str, cx: &Context) -> Option<Target> {
    cx.known
        .iter()
        .filter_map(|(shown, real)| Some((shown, real, rest_after(text, shown)?)))
        .max_by_key(|(shown, _, _)| shown.trim_end_matches('/').len())
        .map(|(_, real, rest)| Target::Local(walk(real, &unescaped(rest), cx.gvfs_root)))
}

/// What follows `place` in `text`, when `text` is that place or something inside it.
///
/// On a component boundary only: `/home/user2` is not inside `/home/user`.
fn rest_after<'a>(text: &'a str, place: &str) -> Option<&'a str> {
    let place = place.trim_end_matches('/');
    if text.trim_end_matches('/') == place {
        return Some("");
    }
    // A doubled slash is still one boundary, and what follows it is still inside.
    let rest = text.strip_prefix(place)?.strip_prefix('/')?;
    Some(rest.trim_start_matches('/'))
}

/// `\\server\share\folder` as the smb address it names.
fn windows_share(text: &str) -> Option<String> {
    let rest = text.strip_prefix("\\\\")?;
    let parts: Vec<&str> = rest.split('\\').filter(|part| !part.is_empty()).collect();
    let (server, path) = parts.split_first()?;

    let mut uri = format!("smb://{server}/");
    uri.push_str(&path.join("/"));
    Some(uri)
}

/// A URI, when the text is one.
///
/// A scheme gvfs does not know is still a scheme when `://` follows it: that is
/// unmistakably an address, and gvfs is better placed than this function to say why it
/// cannot be reached. Without `://` it has to be one gvfs serves, or `host:/path` and
/// `notes:draft.txt` would be addresses too.
fn uri(text: &str, schemes: &[String]) -> Option<Target> {
    let scheme = glib::Uri::peek_scheme(text)?;
    let known = schemes.iter().any(|known| *known == scheme);
    if !known && !text.contains("://") {
        return None;
    }

    // `file://` is a path in disguise and is unwrapped into one. Mounting it would be
    // nonsense.
    if scheme == "file"
        && let Some(path) = gio::File::for_uri(text).path()
    {
        return Some(Target::Local(path));
    }
    Some(remote(text.to_owned(), Landing::Exactly))
}

/// `[user@]host:/path`, or `[user@]host:` alone, as an sftp address.
fn scp_location(text: &str) -> Option<Target> {
    let (login, path) = text.split_once(':')?;
    let host = match login.split_once('@') {
        Some((user, host)) if !user.is_empty() => host,
        Some(_) => return None,
        None => login,
    };
    let host_like = !host.is_empty()
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'));
    if !host_like {
        return None;
    }

    if path.is_empty() {
        return Some(remote(format!("sftp://{login}/"), Landing::WhereTheServerStarts));
    }
    // A relative path after the colon is relative to the remote home in scp, and there
    // is no way to say that in an sftp URI. Better left as a local name than guessed at.
    if !path.starts_with('/') {
        return None;
    }
    Some(remote(format!("sftp://{login}{path}"), Landing::Exactly))
}

/// `path` walked from `base` one component at a time.
fn walk(base: &Path, path: &str, gvfs_root: &Path) -> PathBuf {
    let mut current = base.to_path_buf();
    for component in Path::new(path).components() {
        match component {
            Component::RootDir => current = PathBuf::from("/"),
            Component::CurDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                if let Some(parent) = crate::remote::parent_of_under(&current, gvfs_root) {
                    current = parent;
                }
            }
            Component::Normal(name) => current.push(name),
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for `$XDG_RUNTIME_DIR/gvfs`, as in the tests of [`crate::remote`].
    const GVFS: &str = "/run/user/1000/gvfs";
    const TRASH: &str = "/home/u/.local/share/Trash/files";
    const SFTP_MOUNT: &str = "sftp:host=example-server";
    const ARCHIVE_MOUNT: &str = "archive:host=file%253A%252F%252F%252Fhome%252Fu%252Fbackup.zip";

    fn schemes() -> Vec<String> {
        ["file", "sftp", "smb", "dav", "localtest", "archive", "google-drive", "trash"]
            .map(String::from)
            .to_vec()
    }

    /// Reads `text` in `current`, with nothing known but what is given.
    fn read_in(current: &Path, known: &[(String, PathBuf)], text: &str) -> Option<Target> {
        in_context(current, known, |cx| interpret(text, cx))
    }

    fn in_context<T>(
        current: &Path,
        known: &[(String, PathBuf)],
        read: impl FnOnce(&Context) -> T,
    ) -> T {
        let schemes = schemes();
        let cx = Context {
            current,
            home: Path::new("/home/u"),
            gvfs_root: Path::new(GVFS),
            schemes: &schemes,
            known,
            trash: Path::new(TRASH),
        };
        read(&cx)
    }

    /// Reads `text` in `/home/u/docs`, knowing what the panel would know there: the folder
    /// and every one above it, each shown as its own path.
    fn read(text: &str) -> Option<Target> {
        let current = Path::new("/home/u/docs");
        let places: Vec<(String, PathBuf)> = current
            .ancestors()
            .map(|place| (place.to_string_lossy().into_owned(), place.to_path_buf()))
            .collect();
        read_in(current, &places, text)
    }

    fn local(path: &str) -> Option<Target> {
        Some(Target::Local(PathBuf::from(path)))
    }

    fn exactly(uri: &str) -> Option<Target> {
        Some(Target::Remote { uri: uri.to_owned(), landing: Landing::Exactly })
    }

    fn under(mount: &str, inner: &str) -> PathBuf {
        Path::new(GVFS).join(mount).join(inner)
    }

    // === paths ===

    #[test]
    fn an_absolute_path_is_itself() {
        assert_eq!(read("/home/u/music"), local("/home/u/music"));
        assert_eq!(read("  /home/u/music \n"), local("/home/u/music"));
    }

    #[test]
    fn nothing_typed_is_nowhere() {
        assert_eq!(read(""), None);
        assert_eq!(read("   "), None);
        assert_eq!(read("''"), None);
    }

    /// Relative to the panel, not to whatever directory the process was started in —
    /// which is what `PathBuf::from` alone gave, and a relative path in the history.
    #[test]
    fn a_relative_path_is_relative_to_the_panel() {
        assert_eq!(read("letters"), local("/home/u/docs/letters"));
        assert_eq!(read("letters/2024"), local("/home/u/docs/letters/2024"));
        assert_eq!(read("just some text"), local("/home/u/docs/just some text"));
    }

    #[test]
    fn dots_are_resolved_and_slashes_tidied() {
        assert_eq!(read(".."), local("/home/u"));
        assert_eq!(read("../music/./albums"), local("/home/u/music/albums"));
        assert_eq!(read("/home/u/docs/"), local("/home/u/docs"));
        assert_eq!(read("/home//u/./docs/"), local("/home/u/docs"));
        assert_eq!(read("/home/x/../u"), local("/home/u"));
        assert_eq!(read("/.."), local("/"));
    }

    #[test]
    fn a_tilde_is_the_home_folder() {
        assert_eq!(read("~"), local("/home/u"));
        assert_eq!(read("~/Downloads"), local("/home/u/Downloads"));
        // Somebody else's home is not looked up; it is a name like any other.
        assert_eq!(read("~bob"), local("/home/u/docs/~bob"));
    }

    #[test]
    fn what_a_terminal_adds_is_taken_off() {
        assert_eq!(read("'/home/u/My Files'"), local("/home/u/My Files"));
        assert_eq!(read("\"/home/u/My Files\""), local("/home/u/My Files"));
        assert_eq!(read("/home/u/My\\ Files"), local("/home/u/My Files"));
        assert_eq!(read("~/My\\ Files"), local("/home/u/My Files"));
        // Unmatched quotes are part of the name.
        assert_eq!(read("'/home/u"), local("/home/u/docs/'/home/u"));
    }

    /// A name ending in a space, as an archive or another system's disk brings: the place the
    /// entry shows is that place, with a slash after it or not, and so is what is inside it.
    /// Typed by hand, a space at the end is still a slip, and quotes keep it.
    #[test]
    fn a_place_whose_name_ends_in_a_space_is_itself() {
        let photos = Path::new("/home/u/Photos ");
        let places = [
            ("/home/u/Photos ".to_owned(), photos.to_path_buf()),
            ("/home/u".to_owned(), PathBuf::from("/home/u")),
        ];
        let read = |text| read_in(photos, &places, text);
        assert_eq!(read("/home/u/Photos "), local("/home/u/Photos "));
        assert_eq!(read("/home/u/Photos /"), local("/home/u/Photos "));
        assert_eq!(read("/home/u/Photos /2024 "), local("/home/u/Photos /2024"));
        assert_eq!(read("/home/u "), local("/home/u"));
        assert_eq!(read("/home/u/Videos "), local("/home/u/Videos"));
        assert_eq!(read("'/home/u/Videos '"), local("/home/u/Videos "));
    }

    /// What the history keeps of a folder leads back to it, whatever it is called; an address
    /// is mounted as a typed one is.
    #[test]
    fn a_remembered_place_is_the_one_that_was_visited() {
        let read =
            |location: &str| in_context(Path::new("/home/u"), &[], |cx| remembered(location, cx));
        for name in ["Photos ", " Photos", "a\\b", "'Photos'", "\"it\"", "~", "host:x", "My Files"]
        {
            let path = Path::new("/home/u").join(name);
            let (location, _) = crate::places::remembered_as(&path).unwrap();
            assert_eq!(read(&location), Some(Target::Local(path)), "{name:?}");
        }
        assert_eq!(read("sftp://example-server/srv"), exactly("sftp://example-server/srv"));
    }

    // === addresses ===

    #[test]
    fn an_address_is_mounted() {
        for uri in [
            "sftp://example-server/mnt/storage",
            "smb://server/share",
            "dav://example.com:8080/",
            "localtest:///tmp",
        ] {
            assert_eq!(read(uri), exactly(uri));
        }
    }

    /// `://` makes it an address whatever the scheme; gvfs will say what is wrong with it.
    #[test]
    fn an_unknown_scheme_with_slashes_is_still_an_address() {
        assert_eq!(read("gopher://example.com/"), exactly("gopher://example.com/"));
    }

    #[test]
    fn a_file_uri_is_a_local_path() {
        assert_eq!(read("file:///home/u/docs"), local("/home/u/docs"));
        assert_eq!(read("file:///home/u/My%20Files"), local("/home/u/My Files"));
    }

    #[test]
    fn a_windows_share_is_reached_through_smb() {
        assert_eq!(read("\\\\server\\share\\folder"), exactly("smb://server/share/folder"));
        assert_eq!(read("\\\\server"), exactly("smb://server/"));
        assert_eq!(read("\\\\"), local("/home/u/docs/\\"));
    }

    #[test]
    fn an_scp_path_is_read_as_sftp() {
        assert_eq!(
            read("example-server:/mnt/storage"),
            exactly("sftp://example-server/mnt/storage")
        );
        assert_eq!(read("user@example-server:/mnt"), exactly("sftp://user@example-server/mnt"));
        assert_eq!(read("10.0.0.5:/srv"), exactly("sftp://10.0.0.5/srv"));
    }

    /// The server alone is a pick of the server, as from the network menu.
    #[test]
    fn an_scp_host_alone_lands_where_the_server_starts() {
        assert_eq!(
            read("user@example-server:"),
            Some(Target::Remote {
                uri: "sftp://user@example-server/".to_owned(),
                landing: Landing::WhereTheServerStarts,
            })
        );
    }

    #[test]
    fn a_colon_alone_does_not_make_an_address() {
        // Relative to the remote home in scp, which no sftp URI can say.
        assert_eq!(read("example-server:notes"), local("/home/u/docs/example-server:notes"));
        assert_eq!(read("@host:/x"), local("/home/u/docs/@host:/x"));
        assert_eq!(read("my notes:/x"), local("/home/u/docs/my notes:/x"));
    }

    /// A scheme gvfs serves, written the short way, is the scheme and not a host.
    #[test]
    fn a_served_scheme_wins_over_a_host() {
        assert_eq!(read("localtest:/"), exactly("localtest:/"));
    }

    // === where the panel already is ===

    /// `..` leads where the ".." row does: at the top of a share, nowhere.
    #[test]
    fn dot_dot_stops_at_the_top_of_a_share() {
        let root = under(SFTP_MOUNT, "");
        let current = under(SFTP_MOUNT, "mnt");
        assert_eq!(read_in(&current, &[], ".."), Some(Target::Local(root.clone())));
        assert_eq!(read_in(&current, &[], "../.."), Some(Target::Local(root)));
    }

    /// At the top of an archive, to the folder the archive lives in rather than to the
    /// gvfs directory that really holds the mount.
    #[test]
    fn dot_dot_leaves_an_archive_for_its_folder() {
        let current = under(ARCHIVE_MOUNT, "inner");
        assert_eq!(read_in(&current, &[], "../.."), local("/home/u"));
    }

    fn known(places: &[(&str, PathBuf)]) -> Vec<(String, PathBuf)> {
        places.iter().map(|(shown, real)| (shown.to_string(), real.clone())).collect()
    }

    /// A folder a field was filled in with is that folder, whatever its name holds: `a\\b` typed
    /// is `ab`, and a drop on the folder `a\\b` went to the one beside it.
    #[test]
    fn a_folder_put_into_the_field_is_not_read_as_typed() {
        let current = Path::new("/home/u/out");
        for name in ["a\\b", " a", "a ", "~", "sftp:x"] {
            let folder = current.join(name);
            let shown = folder.display().to_string();
            let places = known(&[(&shown, folder.clone())]);
            assert_eq!(read_in(current, &places, &shown), Some(Target::Local(folder.clone())));
            assert_eq!(
                read_in(current, &places, &format!("{shown}/new")),
                Some(Target::Local(folder.join("new")))
            );
        }
        assert_eq!(read_in(current, &[], "/home/u/out/a\\b"), local("/home/u/out/ab"));
    }

    /// What the entry shows for a share can be edited and still lead somewhere, through
    /// the mount that is already up rather than through a second one.
    #[test]
    fn an_address_on_the_way_is_read_as_its_mount() {
        let places = known(&[
            ("sftp://example-server/mnt", under(SFTP_MOUNT, "mnt")),
            ("sftp://example-server/", under(SFTP_MOUNT, "")),
        ]);
        let current = under(SFTP_MOUNT, "mnt");
        assert_eq!(
            read_in(&current, &places, "sftp://example-server/mnt/storage"),
            Some(Target::Local(under(SFTP_MOUNT, "mnt/storage")))
        );
        assert_eq!(
            read_in(&current, &places, "sftp://example-server/etc"),
            Some(Target::Local(under(SFTP_MOUNT, "etc")))
        );
        // Not on a component boundary: another place altogether.
        assert_eq!(
            read_in(&current, &places, "sftp://example-server/mntx"),
            Some(Target::Local(under(SFTP_MOUNT, "mntx")))
        );
        // An address elsewhere is mounted as before.
        assert_eq!(read_in(&current, &places, "sftp://other/x"), exactly("sftp://other/x"));
    }

    /// The text the entry shows inside an archive is not a path, and used to be refused.
    #[test]
    fn an_archive_path_on_the_way_is_read_as_its_mount() {
        let places = known(&[
            ("/home/u/backup.zip/inner", under(ARCHIVE_MOUNT, "inner")),
            ("/home/u/backup.zip", under(ARCHIVE_MOUNT, "")),
        ]);
        let current = under(ARCHIVE_MOUNT, "inner");
        assert_eq!(
            read_in(&current, &places, "/home/u/backup.zip/inner/deeper"),
            Some(Target::Local(under(ARCHIVE_MOUNT, "inner/deeper")))
        );
        assert_eq!(
            read_in(&current, &places, "/home/u/backup.zip/"),
            Some(Target::Local(under(ARCHIVE_MOUNT, "")))
        );
        assert_eq!(read_in(&current, &places, "/home/u/backup.zip/.."), local("/home/u"));
    }

    /// Google Drive: the entry shows titles, the path is made of ids, and the titles do
    /// not always resolve as an address. The known places are what tie the two together.
    #[test]
    fn titles_on_the_way_are_read_as_ids() {
        const DRIVE: &str = "google-drive:host=example.com,user=someone";
        let shared = under(DRIVE, "GVfsSharedWithMe");
        let tool = under(DRIVE, "GVfsSharedWithMe/1XyZaBcDeF01");
        let places = known(&[
            ("google-drive://someone@example.com/Shared with me/Official Tool", tool.clone()),
            ("google-drive://someone@example.com/Shared with me", shared.clone()),
        ]);
        assert_eq!(
            read_in(&tool, &places, "google-drive://someone@example.com/Shared with me"),
            Some(Target::Local(shared))
        );
        assert_eq!(
            read_in(
                &tool,
                &places,
                "google-drive://someone@example.com/Shared with me/Official Tool/1abc"
            ),
            Some(Target::Local(tool.join("1abc")))
        );
    }

    // === the administrator's places ===

    const ADMIN_ROOT: &str = "admin:";

    /// The places an administrator's panel at `admin:///etc` knows: its own two as their
    /// addresses, and the gvfs directories above them as the paths they are.
    fn admin_places() -> Vec<(String, PathBuf)> {
        let mut places = known(&[
            ("admin:///etc", under(ADMIN_ROOT, "etc")),
            ("admin:///", under(ADMIN_ROOT, "")),
        ]);
        places.extend(
            Path::new(GVFS)
                .ancestors()
                .map(|place| (place.to_string_lossy().into_owned(), place.to_path_buf())),
        );
        places
    }

    #[test]
    fn an_admin_address_is_mounted() {
        assert_eq!(read("admin:///etc"), exactly("admin:///etc"));
    }

    /// Within the administrator's places a path stays theirs; a path of its own, or `~`,
    /// is the user's — the address is a place, as in Nautilus, and not a mode.
    #[test]
    fn the_administrators_places_are_read_as_theirs() {
        let current = under(ADMIN_ROOT, "etc");
        let places = admin_places();
        assert_eq!(
            read_in(&current, &places, "admin:///etc/ssh"),
            Some(Target::Local(under(ADMIN_ROOT, "etc/ssh")))
        );
        assert_eq!(
            read_in(&current, &places, "admin:///root"),
            Some(Target::Local(under(ADMIN_ROOT, "root")))
        );
        assert_eq!(
            read_in(&current, &places, "admin:///"),
            Some(Target::Local(under(ADMIN_ROOT, "")))
        );
        assert_eq!(
            read_in(&current, &places, "ssh"),
            Some(Target::Local(under(ADMIN_ROOT, "etc/ssh")))
        );
        assert_eq!(read_in(&current, &places, ".."), Some(Target::Local(under(ADMIN_ROOT, ""))));
        assert_eq!(read_in(&current, &places, "../.."), Some(Target::Local(under(ADMIN_ROOT, ""))));
        assert_eq!(read_in(&current, &places, "/etc"), local("/etc"));
        assert_eq!(read_in(&current, &places, "~"), local("/home/u"));
    }

    /// The longest place wins, so a deeper one is not read against its parent.
    #[test]
    fn the_longest_known_place_wins() {
        let places =
            known(&[("/", PathBuf::from("/")), ("/home/u/backup.zip", under(ARCHIVE_MOUNT, ""))]);
        assert_eq!(
            read_in(Path::new("/"), &places, "/home/u/backup.zip/a"),
            Some(Target::Local(under(ARCHIVE_MOUNT, "a")))
        );
        assert_eq!(read_in(Path::new("/"), &places, "/etc"), local("/etc"));
    }

    #[test]
    fn the_wastebasket_is_its_own_and_not_gvfs_s() {
        assert_eq!(read("trash:///"), local(TRASH));
        assert_eq!(read("trash:"), local(TRASH));
        assert_eq!(read("trash:///report.odt"), local(&format!("{TRASH}/report.odt")));
        // What the entry shows of a folder inside it leads back to the folder.
        let item = PathBuf::from(format!("{TRASH}/docs.2"));
        let known = [("trash:///docs".to_owned(), item.clone())];
        assert_eq!(read_in(&item, &known, "trash:///docs"), Some(Target::Local(item)));
    }

    #[test]
    fn the_recent_files_are_asked_for_as_gnome_writes_them() {
        for text in ["recent:///", "recent:", " 'recent:///' "] {
            assert!(is_recent(text), "{text}");
        }
        for text in ["recent:///a", "recent", "/recent:///"] {
            assert!(!is_recent(text), "{text}");
        }
    }
}
