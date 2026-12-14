// SPDX-License-Identifier: GPL-3.0-or-later

//! What `/proc/self/mounts` says: the mount points, and which of them are far away.
//!
//! Two walks ask it. A search does not go into a far one unless it starts there; the
//! wastebasket looks for a filesystem's own trash on the near ones only — a `stat` on a
//! mount whose server has gone waits for it.

use std::path::PathBuf;

/// The mount table as the kernel gives it, read now; empty if it cannot be read.
pub fn table() -> String {
    std::fs::read_to_string("/proc/self/mounts").unwrap_or_default()
}

/// Whether a filesystem of `kind` is far away: every FUSE filesystem (rclone, sshfs, a
/// monorepo fetched on demand), the network's own, and autofs, which mounts whatever is
/// entered. A search from the home folder went into a FUSE mount there and did not come
/// back; `find -xdev` had not gone in.
fn is_far(kind: &str) -> bool {
    kind == "fuse"
        || kind.starts_with("fuse.")
        || matches!(
            kind,
            "nfs"
                | "nfs4"
                | "cifs"
                | "smb3"
                | "smbfs"
                | "autofs"
                | "9p"
                | "ceph"
                | "glusterfs"
                | "afs"
        )
}

/// The mount points in `mounts`, each with whether it is far away.
fn points(mounts: &str) -> impl Iterator<Item = (PathBuf, bool)> + '_ {
    mounts.lines().filter_map(|line| {
        let mut fields = line.split(' ');
        let (_device, point, kind) = (fields.next()?, fields.next()?, fields.next()?);
        Some((PathBuf::from(unescape_field(point)), is_far(kind)))
    })
}

/// The mount points in `mounts` whose files are far away.
pub fn far(mounts: &str) -> Vec<PathBuf> {
    points(mounts).filter(|(_, far)| *far).map(|(point, _)| point).collect()
}

/// The mount points in `mounts` whose files are on this machine.
pub fn near(mounts: &str) -> Vec<PathBuf> {
    points(mounts).filter(|(_, far)| !*far).map(|(point, _)| point).collect()
}

/// A field of `/proc/self/mounts`, where a space, a tab, a newline and a backslash are
/// written as three octal digits after a backslash.
fn unescape_field(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut rest = field;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let code = rest.get(at + 1..at + 4).and_then(|digits| u8::from_str_radix(digits, 8).ok());
        match code {
            Some(byte) => {
                out.push(char::from(byte));
                rest = &rest[at + 4..];
            }
            None => {
                out.push('\\');
                rest = &rest[at + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTS: &str = "/dev/nvme0n1p2 / ext4 rw 0 0\n\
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
        assert_eq!(unescape_field("/a\\040b\\011c\\134d"), "/a b\tc\\d");
        assert_eq!(unescape_field("/plain"), "/plain");
        assert_eq!(unescape_field("/odd\\x"), "/odd\\x");
    }
}
