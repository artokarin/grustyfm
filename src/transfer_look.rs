// SPDX-License-Identifier: GPL-3.0-or-later

//! What the questions before a copy or a move go by: one pass over the items, off the main
//! thread, before anything is asked.
//!
//! The questions used to ask the disk as they went, on the main thread — whether the
//! source was there, what it would be called, what stood in its place, whether a folder
//! met a file, one filesystem or two: four calls an item for a copy, up to nine for a
//! move, each a round trip on a server. 2000 photographs on a phone, F5, and the window
//! stood still for minutes; a server that stopped answering held it for good. Now the
//! items are looked at here, two calls each at most ([`gfile::Picked`]) and one for each
//! folder they go to, and the questions walk the answer ([`Looked`]) without touching the
//! disk.
//!
//! An answer may be out of date by the time the user has given theirs. That is the case
//! the copy and the move already meet: a place that was free when it was asked about is
//! taken only as new, and what has turned up there is left as it is and said.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use gio::prelude::*;

use crate::destination::Arrival;
use crate::gfile::{self, Info, Kind};
use crate::utils::{TransferBlock, Whereabouts};

/// One item, as the disk had it when it was looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Looked {
    pub source: PathBuf,
    pub arrival: Arrival,
    /// What is at the source, a link not followed — `None`: nothing, or nothing that
    /// would answer. Its size and time are what the question about a conflict shows.
    pub source_info: Option<Info>,
    /// Where the item goes: the folder and the name it arrives under. `None` for the root
    /// and a path ending in `..`, which have no name to arrive under.
    pub target: Option<PathBuf>,
    /// What stands at the target now, a link not followed: a link to a folder is a link,
    /// which a move swaps whole and a copy writes over — never a folder to merge into.
    pub there: Option<Info>,
    /// For a move: the source and the folder it goes to are on one filesystem, so it is
    /// the backend's own move ([`gfile::same_filesystem`]). Always `false` for a copy.
    pub same_filesystem: bool,
    /// A folder is to go where a folder stands, and that one holds something of what is being
    /// transferred — as in `project/project` going a level up. It cannot be replaced: what is
    /// to take its place would be moved aside with it.
    pub holds_a_source: bool,
    /// For a move: what is mounted at the source itself, or else inside it
    /// ([`crate::mounts::inside`]). A move that copies leaves that where it is.
    pub mounted: Vec<PathBuf>,
}

impl Looked {
    pub fn source_kind(&self) -> Option<Kind> {
        self.source_info.as_ref().map(|info| info.kind)
    }

    pub fn there_kind(&self) -> Option<Kind> {
        self.there.as_ref().map(|info| info.kind)
    }

    pub fn source_is_dir(&self) -> bool {
        self.source_kind() == Some(Kind::Dir)
    }

    pub fn target_is_dir(&self) -> bool {
        self.there_kind() == Some(Kind::Dir)
    }
}

/// What the pass came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    Items(Vec<Looked>),
    /// Refused as a whole: see [`Whereabouts`].
    Blocked(TransferBlock),
}

/// Looks at `items`, each going where its [`Arrival`] says, for a move (`moving`) or a
/// copy. With `check_blocks` the transfer is first checked for going where the items are
/// already or into one of them — what a transfer with no dialog to judge its destination
/// needs. Blocking; the cancellable is looked at before each item and handed to each call,
/// and a cancelled pass is an error ([`gfile::is_cancelled`]).
pub fn look(
    items: &[(PathBuf, Arrival)],
    moving: bool,
    check_blocks: bool,
    cancellable: &gio::Cancellable,
) -> io::Result<Look> {
    let mut whereabouts = Whereabouts::new(cancellable);
    if check_blocks {
        let mut each = items.iter();
        if each.any(|(source, arrival)| whereabouts.already_in(source, &arrival.folder)) {
            return Ok(Look::Blocked(TransferBlock::SameDirectory));
        }
    }

    // A folder's own filesystem, asked once however many items go there.
    let mut filesystems: HashMap<PathBuf, Option<String>> = HashMap::new();
    // The folders the items are in: one, but for what a search found.
    let sources_in: BTreeSet<&Path> =
        items.iter().filter_map(|(source, _)| source.parent()).collect();
    let mut picked = gfile::Picked::new(items.iter().map(|(source, _)| source.as_path()));
    let mut looked = Vec::with_capacity(items.len());
    let mounted = match moving {
        true => crate::mounts::inside(items.iter().map(|(source, _)| source.as_path())),
        false => vec![Vec::new(); items.len()],
    };
    for ((source, arrival), mounted) in items.iter().zip(mounted) {
        stop_if_cancelled(cancellable)?;
        let (source_info, titles) = match picked.query_titled(source, cancellable) {
            Ok((info, titles)) => (Some(info), titles),
            Err(error) if gfile::is_cancelled(&error) => return Err(error),
            Err(_) => (None, gfile::Titles::default()),
        };
        let is_folder = source_info.as_ref().is_some_and(|info| info.kind == Kind::Dir);
        if check_blocks && is_folder && whereabouts.inside(&arrival.folder, source) {
            return Ok(Look::Blocked(TransferBlock::IntoOwnSubtree));
        }
        let fs_id = source_info.as_ref().and_then(|info| info.fs_id.clone());

        let same_filesystem = moving
            && fs_id.is_some()
            && crate::admin::is_admin(source) == crate::admin::is_admin(&arrival.folder)
            && {
                let folder = match filesystems.get(&arrival.folder) {
                    Some(folder) => folder.clone(),
                    None => {
                        let folder = match gfile::query(&arrival.folder, false, cancellable) {
                            Ok(info) => info.fs_id,
                            Err(error) if gfile::is_cancelled(&error) => return Err(error),
                            Err(_) => None,
                        };
                        filesystems.insert(arrival.folder.clone(), folder.clone());
                        folder
                    }
                };
                folder == fs_id
            };

        let target = arrival_name(source, arrival, &titles, moving, same_filesystem)
            .map(|name| arrival.folder.join(name));
        let there = match &target {
            Some(target) => match gfile::query(target, false, cancellable) {
                Ok(info) => Some(info),
                Err(error) if gfile::is_cancelled(&error) => return Err(error),
                Err(_) => None,
            },
            None => None,
        };
        let onto_folder = there.as_ref().is_some_and(|there| there.kind == Kind::Dir);
        let holds_a_source = is_folder
            && onto_folder
            && target.as_ref().is_some_and(|target| {
                sources_in.iter().any(|folder| whereabouts.inside(folder, target))
            });

        looked.push(Looked {
            source: source.clone(),
            arrival: arrival.clone(),
            source_info,
            target,
            there,
            same_filesystem,
            holds_a_source,
            mounted,
        });
    }
    Ok(Look::Items(looked))
}

/// What `source` is called where it arrives: the name given there, if one is, and
/// otherwise what its copy is called ([`crate::copy_plan::arrival_name`]) — except that a
/// move within one filesystem is the backend's own and keeps the object as it is: on
/// Google Drive the id its path ends in, which gvfs recognises as the object being moved
/// and leaves its title alone (measured by `gvfs_probe` on a real Drive).
fn arrival_name(
    source: &Path,
    arrival: &Arrival,
    titles: &gfile::Titles,
    moving: bool,
    same_filesystem: bool,
) -> Option<OsString> {
    if let Some(name) = &arrival.rename {
        return Some(name.clone());
    }
    let name = source.file_name()?;
    let copy_name = crate::copy_plan::name_for_copy(name, titles);
    if moving && same_filesystem && copy_name != name {
        Some(name.to_os_string())
    } else {
        Some(copy_name)
    }
}

fn stop_if_cancelled(cancellable: &gio::Cancellable) -> io::Result<()> {
    cancellable.set_error_if_cancelled().map_err(gfile::to_io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(sources: &[PathBuf], folder: &Path) -> Vec<(PathBuf, Arrival)> {
        sources.iter().map(|source| (source.clone(), Arrival::into(folder))).collect()
    }

    fn looked(items: &[(PathBuf, Arrival)], moving: bool) -> Vec<Looked> {
        match look(items, moving, false, &gio::Cancellable::new()).unwrap() {
            Look::Items(looked) => looked,
            Look::Blocked(block) => panic!("blocked: {block:?}"),
        }
    }

    /// Each kind of meeting, as the questions see it: a free place, a file on a file, a
    /// folder on a folder, a folder on a file, a source that is gone, a link to a folder
    /// standing in the way — a link, not a folder — and a broken link on either side, which
    /// is something: as a source it can be moved, and in the way it is a conflict.
    /// `Path::exists` follows the link, and a name a broken link held did not count as
    /// taken, so a move wrote over it in silence.
    #[test]
    fn each_item_is_seen_as_it_stands() {
        let tmp = tempfile::TempDir::new().unwrap();
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        for dir in [&from, &to] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(from.join("free.txt"), b"a").unwrap();
        std::fs::write(from.join("same.txt"), b"a").unwrap();
        std::fs::write(to.join("same.txt"), b"b").unwrap();
        std::fs::create_dir(from.join("dir")).unwrap();
        std::fs::create_dir(to.join("dir")).unwrap();
        std::fs::create_dir(from.join("onto_file")).unwrap();
        std::fs::write(to.join("onto_file"), b"b").unwrap();
        std::fs::create_dir(from.join("onto_link")).unwrap();
        std::os::unix::fs::symlink(&to, to.join("onto_link")).unwrap();
        std::os::unix::fs::symlink("/nowhere", from.join("broken")).unwrap();
        std::os::unix::fs::symlink("/nowhere", to.join("broken")).unwrap();

        let names = ["free.txt", "same.txt", "dir", "onto_file", "onto_link", "gone", "broken"];
        let sources: Vec<PathBuf> = names.iter().map(|name| from.join(name)).collect();
        let seen: Vec<_> = looked(&items(&sources, &to), false)
            .into_iter()
            .map(|item| (item.source_kind(), item.target.clone(), item.there_kind()))
            .collect();
        assert_eq!(
            seen,
            vec![
                (Some(Kind::File), Some(to.join("free.txt")), None),
                (Some(Kind::File), Some(to.join("same.txt")), Some(Kind::File)),
                (Some(Kind::Dir), Some(to.join("dir")), Some(Kind::Dir)),
                (Some(Kind::Dir), Some(to.join("onto_file")), Some(Kind::File)),
                (Some(Kind::Dir), Some(to.join("onto_link")), Some(Kind::Symlink)),
                (None, Some(to.join("gone")), None),
                (Some(Kind::Symlink), Some(to.join("broken")), Some(Kind::Symlink)),
            ]
        );
    }

    /// A name given in the dialog is the name looked for; the root has none to arrive
    /// under.
    #[test]
    fn a_name_given_is_where_the_item_goes() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        std::fs::write(tmp.path().join("b.txt"), b"b").unwrap();
        let renamed = Arrival { folder: tmp.path().to_path_buf(), rename: Some("b.txt".into()) };

        let seen = looked(&[(tmp.path().join("a.txt"), renamed)], false);
        assert_eq!(seen[0].target, Some(tmp.path().join("b.txt")));
        assert_eq!(seen[0].there_kind(), Some(Kind::File));

        let root = looked(&[(PathBuf::from("/"), Arrival::into(tmp.path()))], false);
        assert_eq!(root[0].target, None);
    }

    /// A move knows whether it stays on one filesystem; a copy never asks.
    #[test]
    fn a_move_knows_its_filesystem() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        std::fs::create_dir(tmp.path().join("to")).unwrap();
        let items = items(&[tmp.path().join("a.txt")], &tmp.path().join("to"));

        assert!(looked(&items, true)[0].same_filesystem);
        assert!(!looked(&items, false)[0].same_filesystem);
    }

    /// With the check asked for, a transfer where the items are already, or into one of
    /// them, is refused as a whole; without it, it is not looked for.
    #[test]
    fn a_transfer_into_itself_is_blocked_when_asked() {
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = tmp.path().join("folder");
        std::fs::create_dir_all(folder.join("inner")).unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        let cancellable = gio::Cancellable::new();

        let here = items(&[tmp.path().join("a.txt")], tmp.path());
        assert_eq!(
            look(&here, false, true, &cancellable).unwrap(),
            Look::Blocked(TransferBlock::SameDirectory)
        );
        let inside = items(std::slice::from_ref(&folder), &folder.join("inner"));
        assert_eq!(
            look(&inside, true, true, &cancellable).unwrap(),
            Look::Blocked(TransferBlock::IntoOwnSubtree)
        );
        assert!(matches!(look(&here, false, false, &cancellable).unwrap(), Look::Items(_)));
    }

    /// A folder in the way that holds what is to take its place, or anything else of what is
    /// transferred, is told from one that does not.
    #[test]
    fn a_folder_in_the_way_that_holds_a_source_is_known() {
        let tmp = tempfile::TempDir::new().unwrap();
        for dir in ["project/project", "projects/notes", "notes", "elsewhere/project"] {
            std::fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        std::fs::write(tmp.path().join("project/a.txt"), b"a").unwrap();
        let holds = |sources: &[&str]| -> Vec<bool> {
            let sources: Vec<PathBuf> = sources.iter().map(|name| tmp.path().join(name)).collect();
            let looked = looked(&items(&sources, tmp.path()), true);
            looked.iter().map(|item| item.holds_a_source).collect()
        };
        assert_eq!(holds(&["project/project"]), [true]);
        assert_eq!(holds(&["elsewhere/project"]), [false]);
        assert_eq!(holds(&["projects/notes"]), [false]);
        // Out of a search's results: the folder replaced would go with a.txt in it.
        assert_eq!(holds(&["elsewhere/project", "project/a.txt"]), [true, false]);
    }

    /// Called off, the pass says so rather than handing on half an answer.
    #[test]
    fn a_cancelled_pass_is_an_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();

        let error =
            look(&items(&[tmp.path().join("a.txt")], tmp.path()), false, false, &cancellable)
                .unwrap_err();
        assert!(gfile::is_cancelled(&error));
    }

    /// A move is told of the disks inside what it moves, and of an item that is one; a copy takes
    /// them along and does not ask.
    #[test]
    fn a_move_knows_what_is_mounted_inside() {
        let tmp = tempfile::TempDir::new().unwrap();
        let disk = tmp.path().join("folder/disk");
        std::fs::create_dir_all(&disk).unwrap();
        std::fs::create_dir(tmp.path().join("to")).unwrap();
        let _disk = crate::mounts::pretended::disks_at(&[&disk]);
        let sources = [tmp.path().join("folder"), disk.clone(), tmp.path().join("to")];
        let items = items(&sources, &tmp.path().join("to"));

        let mounted = |moving| {
            let looked = looked(&items, moving);
            looked.into_iter().map(|item| item.mounted).collect::<Vec<_>>()
        };
        assert_eq!(mounted(true), [vec![disk.clone()], vec![disk], vec![]]);
        assert!(mounted(false).concat().is_empty());
    }
}
