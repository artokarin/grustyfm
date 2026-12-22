// SPDX-License-Identifier: GPL-3.0-or-later

//! Network locations — sftp, smb, dav, ftp and the rest — through gvfs.
//!
//! The same trick as [`crate::archive`], and for the same reason: `gvfsd-fuse` exposes a
//! mounted share as an ordinary POSIX directory under `$XDG_RUNTIME_DIR/gvfs`, so every
//! `PathBuf` in this application — reading a directory, F3, F5, the MD5 pass — works on a
//! server with no change at all. Extending a file manager through a gvfs backend is how
//! GNOME does this; a protocol plugin of our own would buy nothing.
//!
//! Authentication is not ours either. `gtk::MountOperation` is GTK's own implementation of
//! `GMountOperation`: it asks for the password, verifies an unknown host key and offers to
//! remember the answer, and gvfsd puts what it is told into the keyring. This module hands
//! one to gio and has no idea what a password is.
//!
//! **Decisions parse the mount directory's name; display does not.** Asking gio to map a
//! FUSE path back to its URI is cheap — 4.4 µs, measured — and it is what `display` uses.
//! But it answers only for a share that is *really* mounted: for a path that merely looks
//! like one it hands back `file:///run/…`. So everything that has to hold as a decision —
//! is this a server, what does ".." do, may F8 use the wastebasket — reads the mount
//! directory's name instead, which is a plain function a test can drive. The cost is a
//! dependency on how `gvfsd-fuse` names its mounts, the same bet [`crate::archive`]
//! already makes.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use tr::tr;
use tracing::{debug, warn};

/// The directory `gvfsd-fuse` mounts itself on, inside the runtime directory.
const GVFS_DIR: &str = "gvfs";

/// The one gvfs backend that is not a network location: an archive opened as a folder,
/// which [`crate::archive`] has its own answers for.
pub(crate) const ARCHIVE_SCHEME: &str = "archive";

/// gvfs backends that are a thing plugged into this machine rather than a server: a phone
/// over MTP or as a camera, an iPhone. They are reached exactly as a share is — mounted by
/// gvfs, listed through it, deleted from without a wastebasket — so they stay "remote" for
/// everything the code decides by location. What they are not is a *server*: there is no
/// address to type, nothing to reconnect to later, and the way to disconnect one is the
/// eject button in the volumes dropdown. So the network menu does not remember them.
const DEVICE_SCHEMES: [&str; 3] = ["mtp", "gphoto2", "afc"];

/// Whether a URI names a device rather than a server.
fn is_device_uri(uri: &str) -> bool {
    glib::Uri::peek_scheme(uri).is_some_and(|scheme| DEVICE_SCHEMES.contains(&scheme.as_str()))
}

/// The GSettings key the remembered servers live under.
pub(crate) const RECENT_KEY: &str = "recent-servers";

/// How many servers the network menu remembers.
const RECENT_LIMIT: usize = 10;

/// The directory `gvfsd-fuse` mounts under: in the user's runtime directory as GLib names
/// it, which is how gvfsd finds it (`g_get_user_runtime_dir`, with `XDG_RUNTIME_DIR`
/// unset the cache directory).
pub(crate) fn gvfs_root() -> PathBuf {
    glib::user_runtime_dir().join(GVFS_DIR)
}

/// The name of the gvfs mount directory a path lies in: `sftp:host=example-server`.
///
/// Every backend names its mount `<scheme>:<parameters>`, `localtest:` with no parameters
/// included, so the colon is what tells a mount directory from an ordinary one.
fn mount_dir_under<'a>(path: &'a Path, gvfs_root: &Path) -> Option<&'a str> {
    let relative = path.strip_prefix(gvfs_root).ok()?;

    let Component::Normal(name) = relative.components().next()? else {
        return None;
    };
    let name = name.to_str()?;

    name.contains(':').then_some(name)
}

/// The gvfs backend serving a path: `sftp`, `dav`, `archive`, …
pub(crate) fn scheme_under<'a>(path: &'a Path, gvfs_root: &Path) -> Option<&'a str> {
    let (scheme, _parameters) = mount_dir_under(path, gvfs_root)?.split_once(':')?;
    (!scheme.is_empty()).then_some(scheme)
}

/// Whether the path lives on a server rather than on this machine.
///
/// An archive is mounted through gvfs too and is deliberately not one: it is a local file,
/// and its own module decides what may be done inside it.
pub fn is_remote(path: &Path) -> bool {
    is_remote_under(path, &gvfs_root())
}

fn is_remote_under(path: &Path, gvfs_root: &Path) -> bool {
    matches!(scheme_under(path, gvfs_root), Some(scheme) if scheme != ARCHIVE_SCHEME)
}

/// The backend whose paths end in an object's id rather than its name.
const GOOGLE_DRIVE_SCHEME: &str = "google-drive";

/// Whether a path's last component is an object's id rather than its name: on Google Drive
/// it is (`standard::name` is the id, the title being the display name), on every other
/// backend the name. Where it is, a name can be neither read off the path nor given by one.
pub fn names_by_id(path: &Path) -> bool {
    names_by_id_under(path, &gvfs_root())
}

fn names_by_id_under(path: &Path, gvfs_root: &Path) -> bool {
    scheme_under(path, gvfs_root) == Some(GOOGLE_DRIVE_SCHEME)
}

/// Whether the place is an online drive's, which keeps the versions of each file by itself: a
/// file there is written over and never replaced by another, since that is what other people
/// have links to.
pub fn keeps_versions(path: &Path) -> bool {
    keeps_versions_under(path, &gvfs_root())
}

fn keeps_versions_under(path: &Path, gvfs_root: &Path) -> bool {
    matches!(scheme_under(path, gvfs_root), Some(GOOGLE_DRIVE_SCHEME | "onedrive"))
}

/// The directory the whole share appears under — or the phone, the archive or the
/// administrator's place: every gvfs mount has one.
pub(crate) fn mount_root_under(path: &Path, gvfs_root: &Path) -> Option<PathBuf> {
    mount_dir_under(path, gvfs_root).map(|dir| gvfs_root.join(dir))
}

/// Whether the path is on a server gvfs reaches — sftp, smb, nfs, WebDAV, an online
/// account's drive — rather than on a phone plugged in, in an archive, or in an
/// administrator's place, which gvfs serves as well. Mounts of the kernel's or of another
/// FUSE tool are paths like any other, and not this.
pub fn is_server(path: &Path) -> bool {
    is_server_under(path, &gvfs_root())
}

fn is_server_under(path: &Path, gvfs_root: &Path) -> bool {
    matches!(
        scheme_under(path, gvfs_root),
        Some(scheme) if scheme != ARCHIVE_SCHEME
            && scheme != crate::admin::SCHEME
            && !DEVICE_SCHEMES.contains(&scheme)
    )
}

/// The URI of the share a path is on — the server, not the folder within it.
///
/// This is what the network menu remembers: one entry per server, so walking around inside
/// a share does not fill the list with a dozen near-identical addresses.
pub fn server_of(path: &Path) -> Option<String> {
    let root = gvfs_root();
    if !is_server_under(path, &root) {
        return None;
    }
    uri_of(&mount_root_under(path, &root)?).filter(|uri| !is_device_uri(uri))
}

/// The directory the ".." row should lead to, for any gvfs location.
///
/// The dispatcher for all three cases, because "what is above this?" is one question and
/// the panel should only have to ask it once. Inside an archive the answer belongs to
/// [`crate::archive`]; at the top of a share there is no answer at all, exactly as at the
/// root of the filesystem — the way back out is the history or the volumes dropdown.
pub fn parent_of(path: &Path) -> Option<PathBuf> {
    if let Some(parent) = crate::trash::parent_of(path) {
        return parent;
    }
    parent_of_under(path, &gvfs_root())
}

pub(crate) fn parent_of_under(path: &Path, gvfs_root: &Path) -> Option<PathBuf> {
    match scheme_under(path, gvfs_root) {
        Some(ARCHIVE_SCHEME) => crate::archive::parent_of_under(path, gvfs_root),
        Some(_) if mount_root_under(path, gvfs_root).as_deref() == Some(path) => None,
        _ => path.parent().map(Path::to_path_buf),
    }
}

/// How a path is shown to the user.
///
/// A share is shown as its URI: the FUSE path is `/run/user/1000/gvfs/sftp:host=example-server`
/// and says nothing to anyone. The URI is unescaped on the way out, so a folder with a
/// Russian name reads as one — and that costs nothing, because `g_file_new_for_uri`
/// accepts the unescaped form and resolves it to the same path (measured), so what is
/// shown can still be typed back in.
///
/// On Google Drive the folders are shown by their titles, where they are known — see
/// [`learn_titles`]. Drive itself does not always take that form back: it resolves a title
/// in a path under "My Drive" but not under "Shared with me" (measured). The path entry
/// does, for the places on the way, which it reads against their real paths
/// ([`crate::location`]).
///
/// Inside an archive the answer is [`crate::archive`]'s: the archive's own path with the
/// path inside it appended.
pub fn display(path: &Path) -> String {
    if let Some(shown) = crate::trash::display(path) {
        return shown;
    }
    display_under(path, &gvfs_root())
}

fn display_under(path: &Path, gvfs_root: &Path) -> String {
    let plain = || path.to_string_lossy().into_owned();

    match scheme_under(path, gvfs_root) {
        Some(ARCHIVE_SCHEME) => {
            crate::archive::display_path_under(path, gvfs_root).to_string_lossy().into_owned()
        }
        Some(crate::admin::SCHEME) => match crate::admin::local_under(path, gvfs_root) {
            Some(local) => unescaped(crate::admin::uri(&local)),
            None => plain(),
        },
        Some(_) => match titled_display_under(path, gvfs_root) {
            Some(titled) => titled,
            None => match uri_of(path) {
                Some(uri) => unescaped(uri),
                // The share went away between the navigation and this call. The raw path
                // is ugly but true, and the panel is about to be told the mount is gone.
                None => plain(),
            },
        },
        None => plain(),
    }
}

fn unescaped(uri: String) -> String {
    glib::Uri::unescape_string(&uri, None).map(|unescaped| unescaped.to_string()).unwrap_or(uri)
}

// === Titles: where a name in a path is not what the user knows the thing by ===

/// What gvfs has said entries are called, where that is not the name their path is made of.
///
/// That is Google Drive: a path there is a chain of ids —
/// `google-drive://…/GVfsSharedWithMe/1XyZaBcDeF012gHiJkLmNoPqRsTuVwXyZ` — and what the
/// user knows are titles. They come for free with every listing (`standard::display-name`
/// is in the enumeration) and are kept for the life of the process: an id path never
/// starts naming something else, and a title that changes is learnt again the next time
/// its folder is listed. Only names that differ are kept, so an sftp share costs nothing.
#[derive(Default)]
struct TitleBook {
    by_path: HashMap<PathBuf, String>,
    /// Mount directories on which a name and its title have been seen to differ: the only
    /// ones where an unknown ancestor of the current path is worth a question.
    titled_mounts: HashSet<PathBuf>,
}

static TITLES: LazyLock<Mutex<TitleBook>> = LazyLock::new(Mutex::default);

fn title_book() -> std::sync::MutexGuard<'static, TitleBook> {
    // Nothing panics while holding it; and a poisoned book is still a good book.
    TITLES.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Notes the titles a listing brought back: `(path, title)` for every entry whose title
/// is not its name. Called on the worker thread that did the listing.
pub fn learn_titles(entries: Vec<(PathBuf, String)>) {
    title_book().learn(entries, &gvfs_root());
}

/// Asks for the titles of `path` and the folders above it, as far as the mount's top, that
/// are not known yet — on a mount where titles are a thing at all.
///
/// Only a jump straight into a folder needs this: walking there from the list has already
/// taught every title on the way. One `query_info` per folder, once. Meant for the worker
/// thread that reads the directory, so the path entry has the titles by the time it is
/// filled in.
pub fn complete_titles(path: &Path, cancellable: Option<&gio::Cancellable>) {
    let gvfs_root = gvfs_root();
    let Some(mount) = mount_root_under(path, &gvfs_root) else { return };

    let missing: Vec<PathBuf> = {
        let book = title_book();
        if !book.titled_mounts.contains(&mount) {
            return;
        }
        path.ancestors()
            .take_while(|ancestor| *ancestor != mount)
            .filter(|ancestor| !book.by_path.contains_key(*ancestor))
            .map(Path::to_path_buf)
            .collect()
    };

    for folder in missing {
        // Not held across the round trip: the other panel may be listing meanwhile.
        match crate::gfile::titles(&folder, cancellable) {
            // Kept even when it is the name itself, so the question is not asked again.
            Ok(titles) => {
                if let Some(title) = titles.display_name {
                    title_book().by_path.insert(folder, title);
                }
            }
            Err(error) => {
                debug!(path = %folder.display(), %error, "No title for a folder on the way");
                return;
            }
        }
    }
}

impl TitleBook {
    fn learn(&mut self, entries: Vec<(PathBuf, String)>, gvfs_root: &Path) {
        for (path, title) in entries {
            if let Some(mount) = mount_root_under(&path, gvfs_root) {
                self.titled_mounts.insert(mount);
            }
            self.by_path.insert(path, title);
        }
    }

    /// The components of `path` below `mount`, each by its title where one is known.
    /// `None` when not one of them has a title: then there is nothing to put in place.
    fn titled_components(&self, path: &Path, mount: &Path) -> Option<Vec<String>> {
        let relative = path.strip_prefix(mount).ok()?;
        let mut current = mount.to_path_buf();
        let mut any = false;
        let parts = relative
            .components()
            .map(|component| {
                current.push(component);
                match self.by_path.get(&current) {
                    Some(title) => {
                        any = true;
                        title.clone()
                    }
                    None => component.as_os_str().to_string_lossy().into_owned(),
                }
            })
            .collect();
        any.then_some(parts)
    }
}

/// The share's URI with the titles put in place of the names, if there are any to put.
fn titled_display_under(path: &Path, gvfs_root: &Path) -> Option<String> {
    let mount = mount_root_under(path, gvfs_root)?;
    let parts = title_book().titled_components(path, &mount)?;
    let root = unescaped(uri_of(&mount)?);
    Some(join_display(&root, &parts))
}

fn join_display(root_uri: &str, parts: &[String]) -> String {
    format!("{}/{}", root_uri.trim_end_matches('/'), parts.join("/"))
}

// === Breadcrumbs: a path as the places along it ===

/// One place along a path, as the breadcrumbs show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    pub label: String,
    pub path: PathBuf,
    /// The icon a root is shown with — the one the volumes dropdown gives the same place,
    /// so the row and the dropdown above it agree. `None` for an ordinary folder.
    pub icon: Option<&'static str>,
}

/// The places along `path`, from the top, each by the name the user knows it by.
///
/// The same three readings as [`display`], one place at a time. A share begins at its
/// server, named as the network menu names it — `example-server`, `someone@example.com` — rather
/// than at its address: `sftp://example-server` took half the row to say what the dropdown above
/// it already said, and `google-drive://…` more than that. The address is the button's
/// tooltip. On Google Drive each folder is its title. An archive is the folder its file lives in, then the file itself standing
/// for the archive's top, then what is inside; an archive inside another one nests as
/// that suggests.
pub fn crumbs(path: &Path) -> Vec<Crumb> {
    if let Some(crumbs) = crate::trash::crumbs(path) {
        return crumbs;
    }
    crumbs_under(path, &gvfs_root(), &title_book(), &|mount| uri_of(mount))
}

/// [`crumbs`], with the title book and the address of a mount handed in: the address is
/// asked of the live mount list, which a test does not have.
fn crumbs_under(
    path: &Path,
    gvfs_root: &Path,
    titles: &TitleBook,
    address_of: &dyn Fn(&Path) -> Option<String>,
) -> Vec<Crumb> {
    match scheme_under(path, gvfs_root) {
        Some(ARCHIVE_SCHEME) => {
            let Some(location) = crate::archive::enclosing_archive_under(path, gvfs_root) else {
                return local_crumbs(path);
            };
            let mut crumbs = crumbs_under(&location.archive, gvfs_root, titles, address_of);
            if let Some(archive) = crumbs.last_mut() {
                archive.path = location.mount_root.clone();
            }
            push_components(&mut crumbs, path, &location.mount_root, Some(titles));
            crumbs
        }
        // The local path's places, under a root that says whose they are: the lock, still
        // named "/", the address its tooltip.
        Some(crate::admin::SCHEME) => {
            let root = gvfs_root.join(crate::admin::ROOT_DIR);
            let mut crumbs = vec![Crumb {
                label: "/".to_owned(),
                path: root.clone(),
                icon: Some(crate::admin::ICON),
            }];
            push_components(&mut crumbs, path, &root, None);
            crumbs
        }
        Some(_) => {
            let Some(mount) = mount_root_under(path, gvfs_root) else {
                return local_crumbs(path);
            };
            let address = address_of(&mount);
            let label = match &address {
                // A server with no host — `localtest:///` — is named by its backend rather
                // than by the address `server_label` falls back to.
                Some(uri) => match server_label(uri) {
                    label if label == *uri => glib::Uri::peek_scheme(uri)
                        .map(|scheme| scheme.to_string())
                        .unwrap_or(label),
                    label => label,
                },
                // The share went away meanwhile: its directory's name is ugly but true.
                None => mount_dir_under(path, gvfs_root).unwrap_or_default().to_owned(),
            };
            // A phone is not a server, and the dropdown does not draw it as one.
            let icon = if address.as_deref().is_some_and(is_device_uri) {
                "drive-removable-media-symbolic"
            } else {
                "folder-remote-symbolic"
            };
            let mut crumbs = vec![Crumb { label, path: mount.clone(), icon: Some(icon) }];
            push_components(&mut crumbs, path, &mount, Some(titles));
            crumbs
        }
        None => local_crumbs(path),
    }
}

fn local_crumbs(path: &Path) -> Vec<Crumb> {
    let mut crumbs = vec![Crumb {
        label: "/".to_owned(),
        path: PathBuf::from("/"),
        icon: Some("drive-harddisk-system-symbolic"),
    }];
    push_components(&mut crumbs, path, Path::new("/"), None);
    crumbs
}

/// A crumb for every component of `path` below `base`, by its title where one is known.
fn push_components(crumbs: &mut Vec<Crumb>, path: &Path, base: &Path, titles: Option<&TitleBook>) {
    let Ok(relative) = path.strip_prefix(base) else { return };
    let mut current = base.to_path_buf();
    for component in relative.components() {
        current.push(component);
        let label = titles
            .and_then(|book| book.by_path.get(&current))
            .cloned()
            .unwrap_or_else(|| component.as_os_str().to_string_lossy().into_owned());
        crumbs.push(Crumb { label, path: current.clone(), icon: None });
    }
}

/// The URI gio maps a FUSE path back to, when that path really is on a share.
///
/// Cheap — 4.4 µs, measured — but it consults the live mount list, so a `file://` answer
/// means "not actually mounted" and never "not a share".
pub(crate) fn uri_of(path: &Path) -> Option<String> {
    // No mount list has it, and asking would be a round trip to gvfsd for every call.
    if let Some(uri) = crate::admin::uri_of(path) {
        return Some(uri);
    }
    let uri = gio::File::for_path(path).uri().to_string();
    (!uri.starts_with("file:")).then_some(uri)
}

/// Whether writing past the page cache would change anything at `path`.
///
/// Not on anything gvfs serves — a server (sftp, smb, dav, ftp), a phone (mtp, afc), a
/// camera (gphoto2). All of them reach this application through one FUSE daemon,
/// `gvfsd-fuse`, which asks for no kernel write-back cache, has no `fsync` or `flush`
/// handler, and turns every `write` into `g_output_stream_write_all` plus `flush` on the
/// backend's stream (gvfs 1.54.4, `client/gvfsfusedaemon.c`; measured on `localtest://`
/// too). The page cache is out of the picture whatever the flags, so the copy dialog greys
/// the option out rather than offer a switch that does nothing.
///
/// What the *backend* then does is its own affair, and not always synchronous: gphoto2
/// only `memcpy`s each write into a buffer and uploads the whole file when it is closed
/// or renamed. No flag of ours reaches that either.
///
/// Decided by the gvfs directory and nothing else. Other FUSE tools — rclone and the like
/// — may or may not keep a cache of their own, and there is no telling which from here.
pub fn writes_bypass_the_cache_anyway(path: &Path) -> bool {
    mount_dir_under(path, &gvfs_root()).is_some()
}

/// Whether F8 has to delete outright: there is no wastebasket on a server.
///
/// Measured on WebDAV, where `g_file_trash` fails with "operation not supported" while
/// deleting works. Deciding by location rather than by trying means the confirmation can
/// say what will happen *before* the user agrees to it.
pub fn deletes_permanently(path: &Path) -> bool {
    is_remote(path)
}

/// What to call a server in the menu: `example-server`, `user@example-server`, `127.0.0.1:8080`.
///
/// The host, because that is what the user recognises; the user name when there is one,
/// since two accounts on one machine are two different places; the port when it is not the
/// default. A URI too broken to parse is shown as it was written rather than dropped.
pub fn server_label(uri: &str) -> String {
    let Ok(parsed) = glib::Uri::parse(uri, glib::UriFlags::NONE) else {
        return uri.to_owned();
    };
    // `localtest:///tmp` parses fine and its host is the empty string, which would make an
    // empty label — worse than showing the address as it was written.
    let Some(host) = parsed.host().filter(|host| !host.is_empty()) else {
        return uri.to_owned();
    };

    let mut label = String::new();
    if let Some(user) = parsed.user() {
        label.push_str(&user);
        label.push('@');
    }
    label.push_str(&host);
    if parsed.port() > 0 {
        label.push_str(&format!(":{}", parsed.port()));
    }

    label
}

/// The servers the network menu offers, newest first.
///
/// Devices are filtered out on the way, which is what clears a phone remembered by an
/// earlier build: the entry stays in the setting until the next server is remembered and
/// the list is written back without it.
pub fn recent_servers(settings: &gio::Settings) -> Vec<String> {
    settings
        .strv(RECENT_KEY)
        .iter()
        .map(ToString::to_string)
        .filter(|uri| !is_device_uri(uri))
        .collect()
}

/// Puts a server at the top of that list.
pub fn remember_server(settings: &gio::Settings, uri: &str) {
    save_servers(settings, with_server(recent_servers(settings), uri));
}

/// Drops a server from the list, because the user said to.
///
/// Only the menu forgets: nothing prunes the list behind the user's back, and a server
/// visited again comes straight back to the top.
pub fn forget_server(settings: &gio::Settings, uri: &str) {
    debug!(%uri, "Forgetting a server");
    save_servers(settings, without_server(recent_servers(settings), uri));
}

fn save_servers(settings: &gio::Settings, servers: Vec<String>) {
    let borrowed: Vec<&str> = servers.iter().map(String::as_str).collect();

    if let Err(error) = settings.set_strv(RECENT_KEY, borrowed) {
        warn!(%error, "The list of servers could not be saved");
    }
}

/// The list with this server at the front of it.
///
/// A plain function over the list, so the rule — newest first, one entry per server, ten
/// kept — is a unit test rather than something to be checked by connecting to servers.
fn with_server(servers: Vec<String>, uri: &str) -> Vec<String> {
    let mut updated = vec![uri.to_owned()];
    updated.extend(servers.into_iter().filter(|known| known != uri));
    updated.truncate(RECENT_LIMIT);
    updated
}

/// The list without this server, and with the order of the rest untouched.
fn without_server(servers: Vec<String>, uri: &str) -> Vec<String> {
    servers.into_iter().filter(|known| known != uri).collect()
}

/// Why a location could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    /// The user closed the password or host-key dialog, or gvfs has already explained
    /// itself to them. There is nothing left to say.
    Cancelled,
    /// gvfs refused: no such host, no route, the password was wrong. Its own message is
    /// carried through, because only it knows which of those happened.
    Mount(String),
    /// It mounted, but there is no path to reach it by, because `gvfsd-fuse` is not
    /// running. Without it a share cannot be shown as a folder at all.
    NoFusePath,
    /// `admin:///` would not mount, or polkit said no.
    Admin(String),
}

impl OpenError {
    /// The explanation to show the user, or `None` when they have already seen one.
    pub fn message(&self) -> Option<String> {
        match self {
            Self::Cancelled => None,
            Self::Mount(reason) => Some(tr!("Could not connect: {}", reason)),
            Self::NoFusePath => Some(tr!("Connecting to a server needs the gvfs-fuse package")),
            Self::Admin(reason) => Some(tr!("Could not act as the administrator: {}", reason)),
        }
    }
}

/// Where to put the user once the location is mounted.
///
/// The two differ only for an address that names the **share itself**, and only on a
/// backend whose default location is not its root — which in practice means sftp, where
/// the root is `sftp://host/` and the default location is the remote home. What decides
/// between them is not the address but where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Landing {
    /// Exactly the directory the address names. An address the user wrote out is a
    /// request for that place, and answering it with somewhere else — however sensible —
    /// is not what was asked.
    Exactly,
    /// Where the server says to start. Picking a server from a menu or from the volumes
    /// dropdown is asking for the server, not for its root directory, and the server has
    /// a better idea than we do of where its files are. This is what `sftp://host/` does
    /// in Nautilus, and it is what the volumes dropdown has always done here.
    WhereTheServerStarts,
}

/// Mounts the location and hands back the directory to show.
///
/// `on_done` runs on the main thread. `parent` is the window the authentication dialogs
/// belong to; without one they come up unparented.
///
/// The mount is left in place afterwards, for the life of the session — gvfs mounts
/// outlive the process that made them, unmounting is asynchronous and would have to race
/// the shutdown, and leaving them up is what Nautilus does. Reconnecting to the same
/// server then costs nothing, because gvfs answers `AlreadyMounted` — which is why that is
/// treated here as success.
pub fn open<F>(uri: &str, parent: Option<&gtk::Window>, landing: Landing, on_done: F)
where
    F: FnOnce(Result<PathBuf, OpenError>) + 'static,
{
    if glib::Uri::peek_scheme(uri).as_deref() == Some(crate::admin::SCHEME) {
        return open_as_admin(uri, parent, on_done);
    }
    debug!(%uri, "Mounting a network location");

    let file = gio::File::for_uri(uri);
    let operation = gtk::MountOperation::new(parent);

    glib::spawn_future_local(async move {
        let mounted =
            file.mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&operation)).await;

        if let Err(error) = mounted
            && !error.matches(gio::IOErrorEnum::AlreadyMounted)
        {
            // FailedHandled is gio's way of saying the mount operation has already
            // put the reason in front of the user — a second dialog would only
            // repeat it. Cancelled is the user closing the password prompt.
            let handled = error.matches(gio::IOErrorEnum::FailedHandled)
                || error.matches(gio::IOErrorEnum::Cancelled);

            warn!(%error, "The location could not be mounted");
            on_done(Err(if handled {
                OpenError::Cancelled
            } else {
                OpenError::Mount(error.message().to_owned())
            }));
            return;
        }

        // Valid straight away: gvfsd-fuse has the mount registered by the time this
        // callback runs, so there is nothing to wait for here.
        match file.path() {
            Some(path) => {
                let landed = match landing {
                    Landing::Exactly => path,
                    // Off the main loop: the call inside is a synchronous D-Bus round
                    // trip, and this whole block runs on the main thread, so asking here
                    // froze the window for as long as the mount took to answer.
                    // `gio::spawn_blocking` uses Gio's own pool, not the one every file
                    // operation shares, so nothing queues behind it.
                    Landing::WhereTheServerStarts => {
                        let probe = file.clone();
                        let fallback = path.clone();
                        gio::spawn_blocking(move || where_the_server_starts(&probe, path))
                            .await
                            .unwrap_or(fallback)
                    }
                };
                on_done(Ok(landed))
            }
            None => {
                warn!("The location is mounted but gvfsd-fuse gives it no path");
                on_done(Err(OpenError::NoFusePath));
            }
        }
    });
}

/// [`open`] for an `admin:` address: its mount has no FUSE path, so what comes back is the
/// path that stands in for one (see [`crate::admin`]). Both of polkit's questions are asked
/// before that, on the main loop.
fn open_as_admin<F>(uri: &str, parent: Option<&gtk::Window>, on_done: F)
where
    F: FnOnce(Result<PathBuf, OpenError>) + 'static,
{
    debug!(%uri, "Acting as the administrator");
    let Some(path) =
        crate::admin::local_from_uri(uri).and_then(|local| crate::admin::path_of(&local))
    else {
        on_done(Err(OpenError::Admin(tr!("Not a place on this machine: {}", uri))));
        return;
    };
    let parent = parent.cloned();
    glib::spawn_future_local(async move {
        match crate::admin::open(parent.as_ref()).await {
            Ok(()) => on_done(Ok(path)),
            Err(error) if crate::admin::was_dismissed(&error) => on_done(Err(OpenError::Cancelled)),
            Err(error) => {
                warn!(%error, "Could not act as the administrator");
                on_done(Err(OpenError::Admin(error.message().to_owned())))
            }
        }
    });
}

/// The mount's own idea of where to begin, when the address named the share itself.
///
/// An address that already names a folder is left alone: the caller asked for a server and
/// got one, but this is still no place to second-guess a path that was spelled out.
///
/// `find_enclosing_mount` is a synchronous D-Bus round trip, which is why nothing else in
/// this application uses it and why the caller hands it to `gio::spawn_blocking` rather
/// than running it on the main loop. It happens once per connection, off the back of a
/// mount that has just finished, and it is the only way to ask a mount where it would
/// rather start.
fn where_the_server_starts(file: &gio::File, path: PathBuf) -> PathBuf {
    let Ok(mount) = file.find_enclosing_mount(gio::Cancellable::NONE) else {
        return path;
    };
    if mount.root().path().as_deref() != Some(path.as_path()) {
        return path;
    }

    match mount.default_location().path() {
        Some(default) => {
            debug!(landing = %default.display(), "The server has a place of its own to start");
            default
        }
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for `$XDG_RUNTIME_DIR/gvfs`. Every function under test takes the root as
    /// an argument precisely so that no test has to touch the environment — `cargo test`
    /// runs them in one process, in parallel.
    const GVFS: &str = "/run/user/1000/gvfs";

    const SFTP_MOUNT: &str = "sftp:host=example-server";
    const ARCHIVE_MOUNT: &str = "archive:host=file%253A%252F%252F%252Fhome%252Fu%252Fbackup.zip";

    fn under(mount: &str, inner: &str) -> PathBuf {
        Path::new(GVFS).join(mount).join(inner)
    }

    // === titles ===

    const DRIVE_MOUNT: &str = "google-drive:host=example.com,user=someone";

    /// Only Drive's paths end in ids: a share's, a phone's and this machine's end in names.
    #[test]
    fn only_drive_names_by_id() {
        let gvfs = Path::new(GVFS);
        assert!(names_by_id_under(&under(DRIVE_MOUNT, "0AbC/1AbC"), gvfs));
        assert!(!names_by_id_under(&under("sftp:host=example-server", "home/a.txt"), gvfs));
        assert!(!names_by_id_under(&under("mtp:host=Phone", "Download/a.jpg"), gvfs));
        assert!(!names_by_id_under(Path::new("/home/u/a.txt"), gvfs));

        assert!(keeps_versions_under(&under(DRIVE_MOUNT, "0AbC/1AbC"), gvfs));
        assert!(keeps_versions_under(&under("onedrive:host=x,user=u", "a.txt"), gvfs));
        assert!(!keeps_versions_under(&under("sftp:host=example-server", "home/a.txt"), gvfs));
        assert!(!keeps_versions_under(Path::new("/home/u/a.txt"), gvfs));
    }

    fn book_with(titles: &[(&str, &str)]) -> TitleBook {
        let mut book = TitleBook::default();
        book.learn(
            titles
                .iter()
                .map(|(inner, title)| (under(DRIVE_MOUNT, inner), title.to_string()))
                .collect(),
            Path::new(GVFS),
        );
        book
    }

    /// The path of ids reads as the path of titles the user walked down.
    #[test]
    fn a_path_of_ids_is_shown_by_its_titles() {
        let book = book_with(&[
            ("GVfsSharedWithMe", "Shared with me"),
            ("GVfsSharedWithMe/1XyZaBcDeF01", "Official Tool"),
        ]);
        let mount = Path::new(GVFS).join(DRIVE_MOUNT);

        let parts = book
            .titled_components(&under(DRIVE_MOUNT, "GVfsSharedWithMe/1XyZaBcDeF01"), &mount)
            .unwrap();
        assert_eq!(parts, vec!["Shared with me", "Official Tool"]);
        assert_eq!(
            join_display("google-drive://someone@example.com/", &parts),
            "google-drive://someone@example.com/Shared with me/Official Tool"
        );
    }

    /// A folder not learnt yet keeps its name rather than disappearing from the path.
    #[test]
    fn an_unknown_folder_keeps_its_name() {
        let book = book_with(&[("GVfsSharedWithMe", "Shared with me")]);
        let mount = Path::new(GVFS).join(DRIVE_MOUNT);

        assert_eq!(
            book.titled_components(&under(DRIVE_MOUNT, "GVfsSharedWithMe/1XyZaBcDeF01"), &mount),
            Some(vec!["Shared with me".to_string(), "1XyZaBcDeF01".to_string()])
        );
    }

    /// Nothing known means nothing to change: the URI is shown exactly as before, which is
    /// what keeps every sftp share as it was.
    #[test]
    fn with_no_titles_there_is_nothing_to_put_in_place() {
        let book = book_with(&[]);
        let mount = Path::new(GVFS).join(SFTP_MOUNT);
        assert_eq!(book.titled_components(&under(SFTP_MOUNT, "mnt/storage"), &mount), None);
        assert!(book.titled_mounts.is_empty());
    }

    /// Learning a title marks its mount as one where ancestors are worth asking about.
    #[test]
    fn a_title_marks_its_mount() {
        let book = book_with(&[("GVfsSharedWithMe", "Shared with me")]);
        assert!(book.titled_mounts.contains(&Path::new(GVFS).join(DRIVE_MOUNT)));
    }

    // === scheme_under ===

    #[test]
    fn the_scheme_is_read_off_the_mount_directory() {
        for (mount, expected) in [
            (SFTP_MOUNT, "sftp"),
            ("dav:host=example.com,port=8080,ssl=false", "dav"),
            ("smb:server=srv,share=pub", "smb"),
            ("localtest:", "localtest"),
            (ARCHIVE_MOUNT, "archive"),
        ] {
            assert_eq!(scheme_under(&under(mount, "some/where"), Path::new(GVFS)), Some(expected));
        }
    }

    /// Everything outside the gvfs directory, and the directory itself, is local. So is a
    /// directory that happens to sit there without a colon in its name.
    #[test]
    fn an_ordinary_path_has_no_scheme() {
        for path in ["/home/u/docs", "/", "/run/user/1000", GVFS] {
            assert_eq!(scheme_under(Path::new(path), Path::new(GVFS)), None);
        }
        assert_eq!(scheme_under(&under("not-a-mount", "x"), Path::new(GVFS)), None);
    }

    // === writes_bypass_the_cache_anyway ===

    /// Every gvfs mount counts, the local-looking ones included: an mtp phone goes through
    /// the same FUSE daemon as a server does.
    #[test]
    fn everything_under_gvfs_is_written_through_already() {
        for mount in
            [SFTP_MOUNT, "mtp:host=Xiaomi_Redmi_Note_8_abc123", "localtest:", ARCHIVE_MOUNT]
        {
            assert!(mount_dir_under(&under(mount, "a/b"), Path::new(GVFS)).is_some(), "{mount}");
        }
        for path in ["/home/u/docs", "/media/u/STICK", GVFS] {
            assert!(mount_dir_under(Path::new(path), Path::new(GVFS)).is_none(), "{path}");
        }
    }

    // === is_device_uri ===

    /// A phone is mounted by gvfs exactly as a share is, and everything decided by
    /// location treats it the same — but it is not a server, and the network menu is a
    /// list of servers.
    #[test]
    fn a_device_is_not_a_server() {
        for uri in [
            "mtp://Xiaomi_Xiaomi_Mi_MIX_2S_0123abcd/",
            "gphoto2://%5Busb%3A003%2C019%5D/",
            "afc://0123456789abcdef/",
        ] {
            assert!(is_device_uri(uri), "{uri}");
        }
        for uri in ["sftp://example-server/", "smb://server/share", "dav://example.com/", "localtest:///"]
        {
            assert!(!is_device_uri(uri), "{uri}");
        }
        assert!(!is_device_uri("not a uri at all"));
    }

    // === is_remote_under ===

    #[test]
    fn a_share_is_remote_and_an_archive_is_not() {
        assert!(is_remote_under(&under(SFTP_MOUNT, "mnt/storage"), Path::new(GVFS)));
        assert!(is_remote_under(&under("localtest:", "tmp"), Path::new(GVFS)));

        // Mounted through gvfs, but a local file all the same.
        assert!(!is_remote_under(&under(ARCHIVE_MOUNT, "inner.txt"), Path::new(GVFS)));
        assert!(!is_remote_under(Path::new("/home/u/backup.zip"), Path::new(GVFS)));
    }

    #[test]
    fn the_root_of_a_share_is_itself_remote() {
        assert!(is_remote_under(&Path::new(GVFS).join(SFTP_MOUNT), Path::new(GVFS)));
    }

    // === mount_root_under ===

    #[test]
    fn the_mount_root_is_the_whole_share() {
        assert_eq!(
            mount_root_under(&under(SFTP_MOUNT, "mnt/storage/home"), Path::new(GVFS)),
            Some(Path::new(GVFS).join(SFTP_MOUNT))
        );
        assert_eq!(mount_root_under(Path::new("/home/u"), Path::new(GVFS)), None);
    }

    // === parent_of_under ===

    /// The point of the whole function: without it ".." at the top of a share leads to the
    /// gvfs directory, which lists every mount in the session under a raw name.
    #[test]
    fn there_is_nowhere_above_the_root_of_a_share() {
        let root = Path::new(GVFS).join(SFTP_MOUNT);
        assert_eq!(parent_of_under(&root, Path::new(GVFS)), None);
    }

    #[test]
    fn inside_a_share_the_parent_is_the_ordinary_one() {
        assert_eq!(
            parent_of_under(&under(SFTP_MOUNT, "mnt/storage"), Path::new(GVFS)),
            Some(under(SFTP_MOUNT, "mnt"))
        );
    }

    /// The archive's own rule still applies, through the dispatch: leaving an archive
    /// returns to the directory the archive file lives in.
    #[test]
    fn leaving_an_archive_still_goes_where_the_archive_lives() {
        let root = Path::new(GVFS).join(ARCHIVE_MOUNT);
        assert_eq!(parent_of_under(&root, Path::new(GVFS)), Some(PathBuf::from("/home/u")));
    }

    #[test]
    fn an_ordinary_directory_keeps_its_own_parent() {
        assert_eq!(
            parent_of_under(Path::new("/home/u/docs"), Path::new(GVFS)),
            Some(PathBuf::from("/home/u"))
        );
        assert_eq!(parent_of_under(Path::new("/"), Path::new(GVFS)), None);
    }

    // === crumbs ===

    fn labels(crumbs: &[Crumb]) -> Vec<&str> {
        crumbs.iter().map(|crumb| crumb.label.as_str()).collect()
    }

    fn no_address(_: &Path) -> Option<String> {
        None
    }

    #[test]
    fn a_local_path_is_crumbled_from_the_root() {
        let crumbs = crumbs_under(
            Path::new("/home/u/docs"),
            Path::new(GVFS),
            &TitleBook::default(),
            &no_address,
        );
        assert_eq!(labels(&crumbs), ["/", "home", "u", "docs"]);
        assert_eq!(crumbs[2].path, PathBuf::from("/home/u"));
        assert_eq!(crumbs[0].icon, Some("drive-harddisk-system-symbolic"));
        assert_eq!(crumbs[1].icon, None);
    }

    /// The administrator's places stand for this machine's: the local path's places, under
    /// the unlocked lock rather than the drive.
    #[test]
    fn an_administrators_place_is_crumbled_under_the_lock() {
        let crumbs = crumbs_under(
            &under(crate::admin::ROOT_DIR, "etc/ssh"),
            Path::new(GVFS),
            &TitleBook::default(),
            &no_address,
        );
        assert_eq!(labels(&crumbs), ["/", "etc", "ssh"]);
        assert_eq!(crumbs[0].icon, Some(crate::admin::ICON));
        assert_eq!(crumbs[0].path, Path::new(GVFS).join(crate::admin::ROOT_DIR));
        assert_eq!(crumbs[1].path, under(crate::admin::ROOT_DIR, "etc"));
    }

    #[test]
    fn an_administrators_place_is_shown_as_its_address_and_ends_at_its_root() {
        let gvfs = Path::new(GVFS);
        let root = gvfs.join(crate::admin::ROOT_DIR);
        assert_eq!(display_under(&root.join("etc/a b"), gvfs), "admin:///etc/a b");
        assert_eq!(display_under(&root, gvfs), "admin:///");
        assert_eq!(parent_of_under(&root.join("etc"), gvfs), Some(root.clone()));
        assert_eq!(parent_of_under(&root, gvfs), None);
        assert!(is_remote_under(&root.join("etc"), gvfs), "listed through GIO, deleted for good");
    }

    #[test]
    fn a_server_is_told_from_a_phone_an_archive_and_the_administrators_place() {
        let gvfs = Path::new(GVFS);
        for server in
            [SFTP_MOUNT, DRIVE_MOUNT, "nfs:host=nas,share=export", "dav:host=cloud,ssl=true"]
        {
            assert!(is_server_under(&under(server, "a"), gvfs), "{server}");
        }
        for other in
            ["mtp:host=Phone", "gphoto2:host=Camera", ARCHIVE_MOUNT, crate::admin::ROOT_DIR]
        {
            assert!(!is_server_under(&under(other, "a"), gvfs), "{other}");
        }
        assert!(!is_server_under(Path::new("/mnt/nfs/a"), gvfs), "a kernel mount is a path");
    }

    #[test]
    fn an_administrators_place_is_no_server() {
        if let Some(admin) = crate::admin::path_of(Path::new("/etc")) {
            assert_eq!(server_of(&admin), None);
            assert_eq!(uri_of(&admin).as_deref(), Some("admin:///etc"));
            assert!(deletes_permanently(&admin));
        }
    }

    #[test]
    fn a_share_begins_at_its_server() {
        let address = |_: &Path| Some("sftp://example-server/".to_owned());
        let crumbs = crumbs_under(
            &under(SFTP_MOUNT, "mnt/storage"),
            Path::new(GVFS),
            &TitleBook::default(),
            &address,
        );
        assert_eq!(labels(&crumbs), ["example-server", "mnt", "storage"]);
        assert_eq!(crumbs[0].icon, Some("folder-remote-symbolic"));
        assert_eq!(crumbs[0].path, Path::new(GVFS).join(SFTP_MOUNT));
        assert_eq!(crumbs[1].path, under(SFTP_MOUNT, "mnt"));
    }

    /// Named as the network menu names it: the account and the port are part of which
    /// server it is.
    #[test]
    fn a_server_is_named_with_its_user_and_port() {
        let address = |_: &Path| Some("sftp://user@example-server:2222/%D0%9E/".to_owned());
        let crumbs = crumbs_under(
            &under("sftp:host=example-server,port=2222,user=user", ""),
            Path::new(GVFS),
            &TitleBook::default(),
            &address,
        );
        assert_eq!(labels(&crumbs), ["user@example-server:2222"]);
    }

    #[test]
    fn a_server_with_no_host_is_named_by_its_backend() {
        let address = |_: &Path| Some("localtest:///".to_owned());
        let crumbs = crumbs_under(
            &under("localtest:", "tmp"),
            Path::new(GVFS),
            &TitleBook::default(),
            &address,
        );
        assert_eq!(labels(&crumbs), ["localtest", "tmp"]);
    }

    #[test]
    fn a_phone_is_drawn_as_a_device() {
        let address = |_: &Path| Some("mtp://Xiaomi_Redmi_Note_8T_abc123/".to_owned());
        let crumbs = crumbs_under(
            &under("mtp:host=Xiaomi_Redmi_Note_8T_abc123", "Internal shared storage"),
            Path::new(GVFS),
            &TitleBook::default(),
            &address,
        );
        assert_eq!(labels(&crumbs), ["Xiaomi_Redmi_Note_8T_abc123", "Internal shared storage"]);
        assert_eq!(crumbs[0].icon, Some("drive-removable-media-symbolic"));
    }

    #[test]
    fn a_drive_folder_is_crumbled_by_its_titles() {
        let book = book_with(&[
            ("GVfsSharedWithMe", "Shared with me"),
            ("GVfsSharedWithMe/1XyZaBcDeF01", "Official Tool"),
        ]);
        let address = |_: &Path| Some("google-drive://someone@example.com/".to_owned());
        let crumbs = crumbs_under(
            &under(DRIVE_MOUNT, "GVfsSharedWithMe/1XyZaBcDeF01"),
            Path::new(GVFS),
            &book,
            &address,
        );
        assert_eq!(labels(&crumbs), ["someone@example.com", "Shared with me", "Official Tool"]);
        assert_eq!(crumbs[2].path, under(DRIVE_MOUNT, "GVfsSharedWithMe/1XyZaBcDeF01"));
    }

    /// The archive's own crumb stands for its top, which is where a click on it leads.
    #[test]
    fn an_archive_is_crumbled_through_its_file() {
        let crumbs = crumbs_under(
            &under(ARCHIVE_MOUNT, "inner/deeper"),
            Path::new(GVFS),
            &TitleBook::default(),
            &no_address,
        );
        assert_eq!(labels(&crumbs), ["/", "home", "u", "backup.zip", "inner", "deeper"]);
        assert_eq!(crumbs[2].path, PathBuf::from("/home/u"));
        assert_eq!(crumbs[3].path, Path::new(GVFS).join(ARCHIVE_MOUNT));
        assert_eq!(crumbs[4].path, under(ARCHIVE_MOUNT, "inner"));
    }

    // === server_label ===

    #[test]
    fn a_server_is_named_by_its_host() {
        assert_eq!(server_label("sftp://example-server/"), "example-server");
        assert_eq!(server_label("dav://127.0.0.1:8080/"), "127.0.0.1:8080");
        assert_eq!(server_label("sftp://user@example-server/"), "user@example-server");
    }

    /// A URI with no host of its own — `localtest://`, which the GUI tests use — has
    /// nothing better to be called than what it is.
    #[test]
    fn a_server_without_a_host_is_shown_as_written() {
        assert_eq!(server_label("localtest:///tmp"), "localtest:///tmp");
        assert_eq!(server_label("nonsense"), "nonsense");
    }

    // === with_server ===

    fn servers(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_new_server_goes_to_the_front() {
        assert_eq!(
            with_server(servers(&["sftp://a/", "sftp://b/"]), "dav://c/"),
            servers(&["dav://c/", "sftp://a/", "sftp://b/"])
        );
    }

    /// Visiting a server again moves it up rather than listing it twice — which is the
    /// whole reason this is a function and not a `push`.
    #[test]
    fn a_known_server_moves_up_instead_of_repeating() {
        assert_eq!(
            with_server(servers(&["sftp://a/", "sftp://b/"]), "sftp://b/"),
            servers(&["sftp://b/", "sftp://a/"])
        );
    }

    // === without_server ===

    /// Forgetting one leaves the rest exactly as they were — a list the user has built up
    /// is not something to reorder behind their back.
    #[test]
    fn forgetting_a_server_takes_only_that_one() {
        assert_eq!(
            without_server(servers(&["sftp://a/", "dav://b/", "sftp://c/"]), "dav://b/"),
            servers(&["sftp://a/", "sftp://c/"])
        );
    }

    #[test]
    fn forgetting_something_that_is_not_there_changes_nothing() {
        assert_eq!(
            without_server(servers(&["sftp://a/"]), "sftp://gone/"),
            servers(&["sftp://a/"])
        );
        assert!(without_server(Vec::new(), "sftp://a/").is_empty());
    }

    #[test]
    fn the_list_stops_at_ten() {
        let many: Vec<String> = (0..RECENT_LIMIT).map(|i| format!("sftp://h{i}/")).collect();
        let updated = with_server(many, "dav://new/");

        assert_eq!(updated.len(), RECENT_LIMIT);
        assert_eq!(updated[0], "dav://new/");
        // The oldest one fell off the end.
        assert!(!updated.contains(&format!("sftp://h{}/", RECENT_LIMIT - 1)));
    }
}
