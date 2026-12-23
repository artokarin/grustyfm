// SPDX-License-Identifier: GPL-3.0-or-later

//! What a file has besides its contents, its permissions and its date: the user's own extended
//! attributes (`user.*`: where a download came from, its tags) and its access control lists.
//!
//! A copy that did not carry them lost them in silence, and a move to another disk lost them for
//! good, the original deleted: a file shared with one more person by its list was theirs no
//! longer. What is carried is what `mv` and Nautilus carry: a copy takes the attributes, as
//! Nautilus's does, and a move the lists too, as `mv` does — a copy's permissions are the
//! user's own ([`crate::modes::Carry`]), and a list is a part of them.
//!
//! The system's calls and not GIO's: GIO has the lists for no attribute at all, and takes an
//! attribute's bytes only as text of its own. So only between places the system has mounted: of
//! gvfs's no backend keeps any of this.

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::modes::Carry;

/// The names of the lists: who else may do what, and what is made in a folder starts with.
const LISTS: [&CStr; 2] = [c"system.posix_acl_access", c"system.posix_acl_default"];

/// Whether `name` is of what goes along.
fn goes_along(name: &CStr, carry: Carry) -> bool {
    name.to_bytes().starts_with(b"user.") || (carry == Carry::Move && LISTS.contains(&name))
}

/// Gives `target` — itself, never what a link there leads to — what `source` has of these; a
/// link at `source` is followed, as a copy of what it leads to follows it. What `target` has
/// already of the same name is written over, and the rest stays. Every one is tried, and the
/// first that would not go is the error: `Unsupported` from a disk that keeps none, as FAT.
///
/// Before `target` is given its permissions: an attribute of a file closed to writing is refused,
/// and with a list the group's part of the permissions says what the list allows at most, so that
/// for a moment without one the group had all that somebody on it has.
pub fn carry(source: &Path, target: &Path, carry: Carry) -> io::Result<()> {
    let (source, target) = (c_path(source)?, c_path(target)?);
    let mut names = names(&source)?;
    names.retain(|name| goes_along(name, carry));
    // The lists last: one says what the owner may do too, and on a file closed to writing by it
    // no other attribute could be put.
    names.sort_by_key(|name| LISTS.contains(&name.as_c_str()));
    let mut first = Ok(());
    for name in &names {
        let given = match value(&source, name) {
            Ok(value) => set(&target, name, &value),
            // Taken off since the names were read.
            Err(error) if error.raw_os_error() == Some(libc::ENODATA) => Ok(()),
            Err(error) => Err(error),
        };
        first = first.and(given);
    }
    first
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::from)
}

/// The names of all the attributes `path` has that this user may know of: none where its disk
/// keeps none.
fn names(path: &CStr) -> io::Result<Vec<CString>> {
    // SAFETY: a path that ends in a zero, and a buffer of the size given with it.
    let read =
        read_whole(|buffer, size| unsafe { libc::listxattr(path.as_ptr(), buffer.cast(), size) });
    match read {
        Ok(names) => Ok(names
            .split_inclusive(|byte| *byte == 0)
            .filter_map(|name| CStr::from_bytes_with_nul(name).ok())
            .map(CStr::to_owned)
            .collect()),
        Err(error) if error.kind() == io::ErrorKind::Unsupported => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn value(path: &CStr, name: &CStr) -> io::Result<Vec<u8>> {
    // SAFETY: strings that end in a zero, and a buffer of the size given with it.
    read_whole(|buffer, size| unsafe {
        libc::getxattr(path.as_ptr(), name.as_ptr(), buffer.cast(), size)
    })
}

fn set(path: &CStr, name: &CStr, value: &[u8]) -> io::Result<()> {
    // SAFETY: strings that end in a zero, and the value's bytes with their number.
    let done = unsafe {
        libc::lsetxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0)
    };
    if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// What `read` puts into a buffer, asked for the size of it first: `ERANGE` where it has grown
/// in between, and it is asked again.
fn read_whole(read: impl Fn(*mut u8, usize) -> libc::ssize_t) -> io::Result<Vec<u8>> {
    let sized = |came: libc::ssize_t| usize::try_from(came).map_err(|_| io::Error::last_os_error());
    loop {
        let size = sized(read(std::ptr::null_mut(), 0))?;
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut buffer = vec![0; size];
        match sized(read(buffer.as_mut_ptr(), size)) {
            Ok(read) => {
                buffer.truncate(read);
                return Ok(buffer);
            }
            Err(error) if error.raw_os_error() == Some(libc::ERANGE) => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A list as the kernel takes one: the owner reads and writes, so does the user numbered
    /// 12345, and nobody else does anything.
    pub fn a_list() -> Vec<u8> {
        const NOBODY_IN_PARTICULAR: u32 = u32::MAX;
        let entry = |tag: u16, allowed: u16, id: u32| {
            [&tag.to_le_bytes()[..], &allowed.to_le_bytes(), &id.to_le_bytes()].concat()
        };
        [
            2u32.to_le_bytes().to_vec(),
            entry(0x01, 6, NOBODY_IN_PARTICULAR),
            entry(0x02, 6, 12345),
            entry(0x04, 0, NOBODY_IN_PARTICULAR),
            entry(0x10, 6, NOBODY_IN_PARTICULAR),
            entry(0x20, 0, NOBODY_IN_PARTICULAR),
        ]
        .concat()
    }

    pub fn give(path: &Path, name: &CStr, value: &[u8]) -> io::Result<()> {
        set(&c_path(path).unwrap(), name, value)
    }

    /// What `path` has under `name`; `None` where there is no such thing.
    pub fn of(path: &Path, name: &CStr) -> Option<Vec<u8>> {
        value(&c_path(path).unwrap(), name).ok()
    }

    #[test]
    fn a_copy_takes_the_users_attributes_and_a_move_the_lists_too() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = tmp.path().join("source");
        std::fs::write(&source, b"").unwrap();
        // The disk under the tests may keep neither, and then there is nothing to test.
        let kept = give(&source, c"user.origin", b"a \xff\0b")
            .and_then(|()| give(&source, c"user.empty", b""))
            .and_then(|()| give(&source, LISTS[0], &a_list()));
        if kept.is_err_and(|error| error.kind() == io::ErrorKind::Unsupported) {
            return;
        }
        for how in [Carry::Copy, Carry::Move] {
            let target = tmp.path().join(format!("{how:?}"));
            std::fs::write(&target, b"").unwrap();
            carry(&source, &target, how).unwrap();
            assert_eq!(of(&target, c"user.origin").unwrap(), b"a \xff\0b");
            assert_eq!(of(&target, c"user.empty").unwrap(), b"");
            assert_eq!(of(&target, LISTS[0]).is_some(), how == Carry::Move, "{how:?}");
        }
    }

    /// `/proc` keeps none, whichever way it is asked.
    #[test]
    fn a_place_that_keeps_none_is_no_error_to_read_and_one_to_write() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("file");
        std::fs::write(&file, b"").unwrap();
        carry(Path::new("/proc/self/status"), &file, Carry::Move).unwrap();
        if give(&file, c"user.origin", b"x").is_ok() {
            let refused = carry(&file, Path::new("/proc/self/status"), Carry::Copy);
            assert!(refused.is_err());
        }
    }
}
