// SPDX-License-Identifier: GPL-3.0-or-later

//! Acting as the administrator on this machine's own files, through gvfs's `admin://`.
//!
//! `gvfsd-admin`, from gvfs-backends, serves the local filesystem as root. Mounting
//! `admin:///` starts it through pkexec, so polkit asks for the password then, and every
//! client process gets an instance of its own (`MountPerClient=true` in its `.mount`
//! file). Each operation is checked with polkit again, for the process asking, under
//! `auth_admin_keep`: the password is asked once and kept for a few minutes. And it
//! implements `g_file_set_attribute` — checked against the symbols of the installed
//! daemon — so changing an owner, a group, or the mode of someone else's file is the very
//! GIO call that changes one's own, made on another URI. No helper of our own runs as root.
//!
//! What goes through it is decided by [`crate::modes::needs_admin`]; only paths on this
//! machine can, since gvfs mounts are served by their own backends.
//!
//! **A panel can stand in `admin:///` too**, and that mount has no path: the backend marks
//! itself not user-visible (`g_vfs_backend_set_user_visible (backend, FALSE)`), and gvfsd
//! gives a FUSE mount point only to the visible ones (gvfs 1.54.4, `daemon/mount.c`). Every
//! panel and every operation holds a path, though. So an administrator's place is a path
//! that stands in for one — [`path_of`]: `$XDG_RUNTIME_DIR/gvfs/admin:` and the local path
//! after it, named like a gvfs mount directory so that everything which already reads those
//! (`remote::scheme_under`) takes it for one. [`crate::gfile::file`] turns it into the
//! `admin://` file, and whatever is built from it — a copy's destinations, the journal, a
//! search's rows — stays the administrator's without being told. Nothing is there on disk:
//! gvfsd-fuse answers a name it has no mount for with ENOENT and mounts nothing
//! (`file_from_full_path`), so a call that bypasses `gfile` finds no file rather than
//! acting on one as the user.
//!
//! The password is asked twice. Mounting runs pkexec for the daemon, and the backend asks
//! polkit again, for this process, at its first operation. polkit keeps either answer for
//! five minutes from when it was given, and for the process it was given to — so after
//! that the next operation asks again (polkit 124,
//! `temporary_authorization_store_has_authorization`). Another application handed an
//! `admin://` file has no mount of ours: the backend is `AutoMount=false`, so one that
//! mounts it itself asks for the password itself (gnome-text-editor does), and one that
//! does not finds it "not mounted" — Sushi, which is why F3 there takes the built-in viewer.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::path::{Path, PathBuf};

/// The scheme, as GIO lists it among the ones it supports.
pub(crate) const SCHEME: &str = "admin";

/// The directory under the gvfs root that stands for `admin:///`. Shaped as gvfs names its
/// mounts, `<scheme>:<parameters>`, with no parameters — as `localtest:` has none.
pub(crate) const ROOT_DIR: &str = "admin:";

/// The icon of an administrator's place: GTK's lock button, unlocked.
pub const ICON: &str = "changes-allow-symbolic";

/// Whether the backend is installed: GIO lists the schemes its daemon can serve.
pub fn available() -> bool {
    gio::Vfs::default().supported_uri_schemes().iter().any(|scheme| scheme == SCHEME)
}

/// Whether `path` is a file of this machine's, which the backend can reach — not a gvfs
/// mount of a server, a phone or an archive.
pub fn can_reach(path: &Path) -> bool {
    crate::remote::gvfs_root().is_none_or(|root| !path.starts_with(root))
}

/// `admin:///…` for a local path, escaped exactly as its `file://` URI is: a space, a
/// `#` or a name that is not UTF-8 survive the trip.
pub fn uri(path: &Path) -> String {
    let local = gio::File::for_path(path).uri();
    match local.strip_prefix("file:") {
        Some(rest) => format!("{SCHEME}:{rest}"),
        // Not a local path at all; GIO will say so when it is used.
        None => local.to_string(),
    }
}

/// The file at `path`, as the administrator sees it.
pub fn file(path: &Path) -> gio::File {
    gio::File::for_uri(&uri(path))
}

/// The administrator's place for a path on this machine; `None` for one that is not —
/// a server's, a phone's, an archive's, or an administrator's place already.
pub fn path_of(local: &Path) -> Option<PathBuf> {
    path_under(local, &crate::remote::gvfs_root()?)
}

pub(crate) fn path_under(local: &Path, gvfs_root: &Path) -> Option<PathBuf> {
    if !local.is_absolute() || local.starts_with(gvfs_root) {
        return None;
    }
    let root = gvfs_root.join(ROOT_DIR);
    // `join("")` would leave a trailing slash, which makes another history entry.
    let inside = local.strip_prefix("/").ok()?;
    Some(if inside.as_os_str().is_empty() { root } else { root.join(inside) })
}

/// The path on this machine an administrator's place stands for; `None` for any other.
pub fn local_of(path: &Path) -> Option<PathBuf> {
    local_under(path, &crate::remote::gvfs_root()?)
}

pub(crate) fn local_under(path: &Path, gvfs_root: &Path) -> Option<PathBuf> {
    let inside = path.strip_prefix(gvfs_root.join(ROOT_DIR)).ok()?;
    Some(Path::new("/").join(inside))
}

/// Whether `path` is an administrator's place.
pub fn is_admin(path: &Path) -> bool {
    local_of(path).is_some()
}

/// The `admin:///…` address of an administrator's place.
pub fn uri_of(path: &Path) -> Option<String> {
    local_of(path).map(|local| uri(&local))
}

/// The path on this machine an `admin:` address names. The address may be escaped or not,
/// as the path entry shows it unescaped.
pub fn local_from_uri(address: &str) -> Option<PathBuf> {
    let scheme = glib::Uri::peek_scheme(address)?;
    if scheme != SCHEME {
        return None;
    }
    let rest = &address[SCHEME.len() + 1..];
    let (path, _host) = glib::filename_from_uri(&format!("file:{rest}")).ok()?;
    Some(path)
}

/// Mounts `admin:///` if it is not mounted yet. pkexec asks for the password, through the
/// desktop's polkit agent, over `parent`. Mounted already is success: each process has its
/// own mount, and it stays for as long as the process does.
pub async fn mount(parent: &impl IsA<gtk::Window>) -> Result<(), glib::Error> {
    mount_over(Some(parent.upcast_ref())).await
}

async fn mount_over(parent: Option<&gtk::Window>) -> Result<(), glib::Error> {
    let operation = gtk::MountOperation::new(parent);
    match gio::File::for_uri(&format!("{SCHEME}:///"))
        .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&operation))
        .await
    {
        Err(error) if !error.matches(gio::IOErrorEnum::AlreadyMounted) => Err(error),
        _ => Ok(()),
    }
}

/// Mounts `admin:///` and has the backend ask its question now, rather than at the first
/// listing: that would wait for the password on a thread of the pool, and this waits on
/// the main loop, holding nothing.
pub async fn open(parent: Option<&gtk::Window>) -> Result<(), glib::Error> {
    mount_over(parent).await?;
    gio::File::for_uri(&format!("{SCHEME}:///"))
        .query_info_future("standard::type", gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT)
        .await
        .map(|_| ())
}

/// Whether the error is the user closing a password dialog, or gvfs having said why
/// already: nothing is left to tell them.
pub fn was_dismissed(error: &glib::Error) -> bool {
    error.matches(gio::IOErrorEnum::Cancelled) || error.matches(gio::IOErrorEnum::FailedHandled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    #[test]
    fn a_path_becomes_an_admin_uri() {
        assert_eq!(uri(Path::new("/etc/hostname")), "admin:///etc/hostname");
    }

    #[test]
    fn the_uri_is_escaped_as_a_file_uri_is() {
        assert_eq!(
            uri(Path::new("/home/u/a b#c/файл")),
            "admin:///home/u/a%20b%23c/%D1%84%D0%B0%D0%B9%D0%BB"
        );
        let not_utf8 = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/bad\xff"));
        assert_eq!(uri(&not_utf8), "admin:///tmp/bad%FF");
    }

    const GVFS: &str = "/run/user/1000/gvfs";

    #[test]
    fn a_place_on_this_machine_has_an_administrators_place_and_back() {
        let gvfs = Path::new(GVFS);
        for local in ["/", "/etc", "/home/u/a b#c/файл", "/run/user/1000/doc"] {
            let admin = path_under(Path::new(local), gvfs).unwrap();
            assert!(admin.starts_with("/run/user/1000/gvfs/admin:"), "{}", admin.display());
            assert_eq!(local_under(&admin, gvfs).as_deref(), Some(Path::new(local)));
        }
        assert_eq!(
            path_under(Path::new("/"), gvfs).unwrap(),
            Path::new("/run/user/1000/gvfs/admin:")
        );
        assert_eq!(
            path_under(Path::new("/etc/ssh"), gvfs).unwrap(),
            Path::new("/run/user/1000/gvfs/admin:/etc/ssh")
        );
        let not_utf8 = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/bad\xff"));
        let admin = path_under(&not_utf8, gvfs).unwrap();
        assert_eq!(local_under(&admin, gvfs), Some(not_utf8));
    }

    #[test]
    fn a_server_an_archive_or_an_administrators_place_has_none() {
        let gvfs = Path::new(GVFS);
        assert_eq!(path_under(&Path::new(GVFS).join("sftp:host=example/etc"), gvfs), None);
        assert_eq!(path_under(&Path::new(GVFS).join("admin:/etc"), gvfs), None);
        assert_eq!(path_under(Path::new("relative"), gvfs), None);
        assert_eq!(local_under(Path::new("/etc"), gvfs), None);
        assert_eq!(local_under(&Path::new(GVFS).join("sftp:host=example"), gvfs), None);
    }

    #[test]
    fn an_address_names_the_path_it_stands_for() {
        assert_eq!(
            local_from_uri("admin:///etc/hostname").as_deref(),
            Some(Path::new("/etc/hostname"))
        );
        assert_eq!(local_from_uri("admin:///").as_deref(), Some(Path::new("/")));
        assert_eq!(
            local_from_uri("admin:///home/u/a%20b/%D1%84%D0%B0%D0%B9%D0%BB").as_deref(),
            Some(Path::new("/home/u/a b/файл"))
        );
        assert_eq!(
            local_from_uri("admin:///home/u/a b/файл").as_deref(),
            Some(Path::new("/home/u/a b/файл"))
        );
        assert_eq!(local_from_uri("sftp://host/etc"), None);
        assert_eq!(local_from_uri("/etc"), None);
        let local = Path::new("/home/u/a b#c/файл");
        assert_eq!(local_from_uri(&uri(local)).as_deref(), Some(local));
    }

    #[test]
    fn only_this_machines_files_are_reached() {
        assert!(can_reach(Path::new("/etc/hostname")));
        if let Some(root) = crate::remote::gvfs_root() {
            assert!(!can_reach(&root.join("sftp:host=example/etc")));
        }
    }
}
