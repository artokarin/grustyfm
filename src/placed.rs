// SPDX-License-Identifier: GPL-3.0-or-later

//! The places this program has put something at, in the order it did.
//!
//! A question may be answered long before its answer is acted on: the operation waits for its disk
//! behind another, and that one may put something in the very place the question was about. On
//! this machine's disks the two are told apart by when each was made. Most servers do not say
//! that, and of a folder there is then nothing but its date, which a copy keeps: of two folders
//! moved one after the other to the place of a third, each answered "Replace" about that third, the
//! second replaced the first, whose original was gone.
//!
//! But what was put there was put there by this program, and it knows. So a look at a place takes
//! down what was last put there or above it ([`crate::gfile::Info::placed`]), and what is there later
//! is still what was seen only if nothing has been put there since.

use std::collections::HashMap;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;

/// The number of the last time something was put at each place, by the hash of its path: a big copy
/// has a great many. Two places with one would be taken for one another, and an answer about the
/// one be out of date sooner than it is.
static PLACES: Mutex<Option<Places>> = Mutex::new(None);

#[derive(Default)]
struct Places {
    last: u32,
    at: HashMap<u64, u32>,
}

/// Notes that something has just been put at `path`, in the place of what was there if anything was.
pub fn note(path: &Path) {
    let Some(key) = key(path) else { return };
    let mut places = PLACES.lock().unwrap();
    let places = places.get_or_insert_default();
    places.last += 1;
    places.at.insert(key, places.last);
}

/// The number of the last time something was put at `path` or above it; 0, if never.
pub fn last_at(path: &Path) -> u32 {
    let places = PLACES.lock().unwrap();
    let Some(places) = places.as_ref() else { return 0 };
    keys(path).filter_map(|key| places.at.get(&key)).copied().max().unwrap_or(0)
}

/// [`last_at`] for the place alone, whatever was put above it.
pub fn last_right_at(path: &Path) -> u32 {
    let places = PLACES.lock().unwrap();
    places.as_ref().and_then(|places| places.at.get(&key(path)?)).copied().unwrap_or(0)
}

/// The number of the last time something was put anywhere.
pub fn last() -> u32 {
    PLACES.lock().unwrap().as_ref().map_or(0, |places| places.last)
}

fn key(path: &Path) -> Option<u64> {
    keys(path).last()
}

/// The hash of each path on the way down to `path`, and its own. In one pass, and by as little as
/// tells them apart (FNV-1a): with each folder hashed from the root anew, a tree some thousands of
/// folders deep took minutes to walk.
fn keys(path: &Path) -> impl Iterator<Item = u64> {
    let names = path.as_os_str().as_bytes().split(|byte| *byte == b'/');
    names.filter(|name| !name.is_empty()).scan(0xcbf2_9ce4_8422_2325_u64, |hash, name| {
        for byte in [b'/'].iter().chain(name) {
            *hash = (*hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
        Some(*hash)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_goes_by_what_was_put_there_or_above_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (folder, inside) = (tmp.path().join("folder"), tmp.path().join("folder/deep/file"));
        assert_eq!((last_at(&folder), last_at(&inside)), (0, 0));
        note(&inside);
        let first = last_at(&inside);
        assert!(first > 0 && first <= last());
        assert_eq!(last_at(&folder), 0, "what is put into a folder makes it no other");
        assert_eq!(last_right_at(&inside), first);
        note(&folder);
        assert!(last_at(&folder) > first && last_at(&inside) == last_at(&folder));
        assert_eq!(last_right_at(&inside), first);
        assert_eq!(last_at(&tmp.path().join("folde/r")), 0);
        assert_eq!(last_at(&tmp.path().join("folder/")), last_at(&folder));
    }
}
