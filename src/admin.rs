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

use gtk::prelude::*;
use gtk::{gio, glib};
use std::path::Path;

/// The scheme, as GIO lists it among the ones it supports.
const SCHEME: &str = "admin";

/// Whether the backend is installed: GIO lists the schemes its daemon can serve.
pub fn available() -> bool {
    gio::Vfs::default()
        .supported_uri_schemes()
        .iter()
        .any(|scheme| scheme == SCHEME)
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

/// Mounts `admin:///` if it is not mounted yet. pkexec asks for the password, through the
/// desktop's polkit agent, over `parent`. Mounted already is success: each process has its
/// own mount, and it stays for as long as the process does.
pub async fn mount(parent: &impl IsA<gtk::Window>) -> Result<(), glib::Error> {
    let operation = gtk::MountOperation::new(Some(parent));
    match gio::File::for_uri(&format!("{SCHEME}:///"))
        .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&operation))
        .await
    {
        Err(error) if !error.matches(gio::IOErrorEnum::AlreadyMounted) => Err(error),
        _ => Ok(()),
    }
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

    #[test]
    fn only_this_machines_files_are_reached() {
        assert!(can_reach(Path::new("/etc/hostname")));
        if let Some(root) = crate::remote::gvfs_root() {
            assert!(!can_reach(&root.join("sftp:host=example/etc")));
        }
    }
}
