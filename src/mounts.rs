// SPDX-License-Identifier: GPL-3.0-or-later

//! What `/proc/self/mounts` says: the mount points, and which of them are far away.
//!
//! Two walks ask it. A search does not go into a far one unless it starts there; the
//! wastebasket looks for a filesystem's own trash on the near ones only — a `stat` on a
//! mount whose server has gone waits for it.
//!
//! The table is bytes, as paths are: read as text, one mount point not in UTF-8 — a stick
//! named in another encoding — made the whole of it unreadable, and a search went into
//! every FUSE and network mount there was.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// The mount table as the kernel gives it, read now; empty if it cannot be read.
pub fn table() -> Vec<u8> {
    std::fs::read("/proc/self/mounts").unwrap_or_default()
}

/// Whether a filesystem of `kind` is far away: every FUSE filesystem (rclone, sshfs, a
/// monorepo fetched on demand), the network's own, and autofs, which mounts whatever is
/// entered. A search from the home folder went into a FUSE mount there and did not come
/// back; `find -xdev` had not gone in.
fn is_far(kind: &[u8]) -> bool {
    kind == b"fuse"
        || kind.starts_with(b"fuse.")
        || matches!(
            kind,
            b"nfs"
                | b"nfs4"
                | b"cifs"
                | b"smb3"
                | b"smbfs"
                | b"autofs"
                | b"9p"
                | b"ceph"
                | b"glusterfs"
                | b"afs"
        )
}

/// The mount points in `mounts`, each with whether it is far away.
fn points(mounts: &[u8]) -> impl Iterator<Item = (PathBuf, bool)> + '_ {
    mounts.split(|&byte| byte == b'\n').filter_map(|line| {
        let mut fields = line.split(|&byte| byte == b' ');
        let (_device, point, kind) = (fields.next()?, fields.next()?, fields.next()?);
        let point = PathBuf::from(OsString::from_vec(unescape_field(point)));
        Some((point, is_far(kind)))
    })
}

/// The mount points in `mounts` whose files are far away.
pub fn far(mounts: &[u8]) -> Vec<PathBuf> {
    points(mounts).filter(|(_, far)| *far).map(|(point, _)| point).collect()
}

/// The mount points in `mounts` whose files are on this machine.
pub fn near(mounts: &[u8]) -> Vec<PathBuf> {
    points(mounts).filter(|(_, far)| !*far).map(|(point, _)| point).collect()
}

/// A field of `/proc/self/mounts`, where a space, a tab, a newline and a backslash are
/// written as three octal digits after a backslash.
fn unescape_field(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some(at) = rest.iter().position(|&byte| byte == b'\\') {
        out.extend_from_slice(&rest[..at]);
        let code = rest
            .get(at + 1..at + 4)
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        match code {
            Some(byte) => {
                out.push(byte);
                rest = &rest[at + 4..];
            }
            None => {
                out.push(b'\\');
                rest = &rest[at + 1..];
            }
        }
    }
    out.extend_from_slice(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTS: &[u8] = b"/dev/nvme0n1p2 / ext4 rw 0 0\n\
        vcs /home/u/projects fuse.vcs rw 0 0\n\
        remote: /home/u/My\\040Drive fuse.rclone rw 0 0\n\
        server:/export /mnt/nfs nfs4 rw 0 0\n\
        /dev/sda1 /media/u/STICK vfat rw 0 0\n\
        systemd-1 /proc/sys/fs/binfmt_misc autofs rw 0 0\n";

    #[test]
    fn far_mounts_are_fuse_the_network_and_autofs() {
        assert_eq!(
            far(MOUNTS),
            ["/home/u/projects", "/home/u/My Drive", "/mnt/nfs", "/proc/sys/fs/binfmt_misc"]
                .map(PathBuf::from)
        );
    }

    #[test]
    fn near_mounts_are_the_rest() {
        assert_eq!(near(MOUNTS), ["/", "/media/u/STICK"].map(PathBuf::from));
    }

    #[test]
    fn a_mount_field_is_unescaped() {
        assert_eq!(unescape_field(b"/a\\040b\\011c\\134d"), b"/a b\tc\\d");
        assert_eq!(unescape_field(b"/plain"), b"/plain");
        assert_eq!(unescape_field(b"/odd\\x"), b"/odd\\x");
        assert_eq!(unescape_field(b"/odd\\\xff12"), b"/odd\\\xff12");
    }

    #[test]
    fn a_mount_point_not_in_utf8_leaves_the_rest_of_the_table_readable() {
        let mounts = b"/dev/sdb1 /media/u/\xff\xfe vfat rw 0 0\n\
            host:/srv /home/u/server fuse.sshfs rw 0 0\n\
            /dev/nvme0n1p2 / ext4 rw 0 0\n";
        assert_eq!(far(mounts), [PathBuf::from("/home/u/server")]);
        let stick = PathBuf::from(OsString::from_vec(b"/media/u/\xff\xfe".to_vec()));
        assert_eq!(near(mounts), [stick, PathBuf::from("/")]);
    }
}
