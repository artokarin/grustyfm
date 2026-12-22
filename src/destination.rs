// SPDX-License-Identifier: GPL-3.0-or-later

//! Where a copy or a move goes: a folder, and for a single item perhaps a name of its own.
//!
//! The F5 and F6 dialogs take a path as Total Commander does. What it means is decided by
//! [`resolve`], a pure function of what the disk says about it ([`Facts`]):
//!
//! 1. A folder that is there is the folder the items go into — one item as well.
//! 2. A path ending in `/` is a folder, made if it is not there, with any above it.
//! 3. For several items any path is a folder, made if it is not there.
//! 4. For one item a path where nothing is ends in the name it takes, in the folder above
//!    — made, if that is not there either.
//! 5. For one file a path where a file is ends in its name too, and the question about
//!    replacing it follows as for any other name taken. A folder cannot take a file's
//!    place, and is refused.
//!
//! What is resolved is then held to the refusals every transfer has ([`check`]): into the
//! folder the items are in, into a folder being transferred, into an archive — except
//! that one item may go into its own folder under another name, a copy beside it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use tr::tr;

use crate::file_entry::{self, Named};
use crate::gfile::{self, Kind};

/// Where a transfer arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    /// The folder the items go into.
    pub folder: PathBuf,
    /// The name the single item takes there, instead of its own. Only ever set for one.
    pub rename: Option<OsString>,
}

impl Arrival {
    /// Into `folder`, every item under its own name.
    pub fn into(folder: impl Into<PathBuf>) -> Self {
        Arrival { folder: folder.into(), rename: None }
    }

    /// The name `source` arrives under: the one given, or what its copy is called
    /// ([`crate::copy_plan::arrival_name`]).
    pub fn name_of(&self, source: &Path, cancellable: &gio::Cancellable) -> Option<OsString> {
        match &self.rename {
            Some(name) => Some(name.clone()),
            None => crate::copy_plan::arrival_name(source, cancellable),
        }
    }
}

/// What stands at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum There {
    Nothing,
    /// A folder, or a link to one.
    Folder,
    /// Anything else.
    File,
}

impl There {
    /// Asked of the disk, links followed: a link to a folder is a folder to put things in.
    pub fn at(path: &Path, cancellable: &gio::Cancellable) -> There {
        match gfile::query(path, true, cancellable) {
            Ok(info) if info.kind == Kind::Dir => There::Folder,
            Ok(_) => There::File,
            Err(_) => There::Nothing,
        }
    }
}

/// What [`resolve`] decides by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// The path the text leads to.
    pub path: PathBuf,
    /// The text ended in a slash: a folder is meant, whatever is or is not there.
    pub folder_meant: bool,
    pub there: There,
    /// What is at the folder above the path.
    pub above: There,
    /// How many items are transferred.
    pub count: usize,
    /// The one item is a folder — itself, not a link to one, which goes as a link.
    pub single_is_folder: bool,
}

impl Facts {
    /// Asks the disk about `path` and `sources`: off the main thread, as on a server each
    /// question is a round trip.
    pub fn look(
        path: &Path,
        folder_meant: bool,
        sources: &[Named],
        cancellable: &gio::Cancellable,
    ) -> Facts {
        let at = |path: &Path| There::at(path, cancellable);
        Facts {
            path: path.to_path_buf(),
            folder_meant,
            there: at(path),
            above: path.parent().map_or(There::Nothing, at),
            count: sources.len(),
            single_is_folder: matches!(sources, [one] if one.is_folder(cancellable)),
        }
    }
}

/// What a path typed as a destination means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// Into this folder, which is there.
    Into(PathBuf),
    /// Into this folder, made first — with any missing above it.
    IntoNew(PathBuf),
    /// The one item, under `name` in `folder`; `folder` made first if `make`.
    As { folder: PathBuf, name: OsString, make: bool },
}

impl Destination {
    /// The folder that has to be made before the transfer, if one does.
    pub fn to_make(&self) -> Option<&Path> {
        match self {
            Destination::Into(_) => None,
            Destination::IntoNew(folder) => Some(folder),
            Destination::As { folder, make, .. } => make.then_some(folder.as_path()),
        }
    }

    pub fn arrival(&self) -> Arrival {
        match self {
            Destination::Into(folder) | Destination::IntoNew(folder) => {
                Arrival::into(folder.clone())
            }
            Destination::As { folder, name, .. } => {
                Arrival { folder: folder.clone(), rename: Some(name.clone()) }
            }
        }
    }

    /// What the dialog says under the path; nothing for a folder that is there.
    pub fn summary(&self) -> Option<String> {
        let shown = |path: &Path| crate::utils::format_path_for_display(path);
        match self {
            Destination::Into(_) => None,
            Destination::IntoNew(folder) => {
                Some(tr!("The folder \"{}\" will be made", shown(folder)))
            }
            Destination::As { name, make: false, .. } => {
                Some(tr!("Under the name \"{}\"", name.to_string_lossy()))
            }
            Destination::As { folder, name, make: true } => Some(tr!(
                "Under the name \"{}\", in the folder \"{}\" made for it",
                name.to_string_lossy(),
                shown(folder)
            )),
        }
    }
}

/// Why a destination is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing is typed.
    Empty,
    /// A file stands where a folder has to be.
    FileInTheWay(PathBuf),
    /// One folder onto a file.
    FolderOntoFile(PathBuf),
    /// A path with no last part — no name to give the item.
    NoName,
    /// The item onto itself: its own folder, its own name.
    Itself,
    Transfer(crate::utils::TransferBlock),
    Archive(crate::archive::WriteBlock),
    /// What a link may not do ([`crate::links`]).
    Link(crate::links::LinkBlock),
    Wastebasket(crate::trash::Block),
}

impl Refusal {
    pub fn message(&self) -> String {
        let name =
            |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match self {
            Refusal::Empty => tr!("Type where to"),
            Refusal::FileInTheWay(path) => tr!("\"{}\" is a file, not a folder", name(path)),
            Refusal::FolderOntoFile(path) => {
                tr!("\"{}\" is a file, and a folder cannot take its place", name(path))
            }
            Refusal::NoName => tr!("There is no name here to give it"),
            Refusal::Itself => tr!("It is already here, under this very name"),
            Refusal::Transfer(block) => block.message(),
            Refusal::Archive(block) => block.message(),
            Refusal::Link(block) => block.message(),
            Refusal::Wastebasket(block) => block.message(),
        }
    }
}

/// What the path in `facts` means; see the module's notes for the rules.
pub fn resolve(facts: &Facts) -> Result<Destination, Refusal> {
    let path = facts.path.clone();
    let several = facts.count > 1;
    match facts.there {
        There::Folder => Ok(Destination::Into(path)),
        There::File if facts.folder_meant || several => Err(Refusal::FileInTheWay(path)),
        There::Nothing if facts.folder_meant || several => Ok(Destination::IntoNew(path)),
        There::File if facts.single_is_folder => Err(Refusal::FolderOntoFile(path)),
        There::File | There::Nothing => {
            let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(Refusal::NoName);
            };
            match facts.above {
                There::File => Err(Refusal::FileInTheWay(folder.to_path_buf())),
                above => Ok(Destination::As {
                    folder: folder.to_path_buf(),
                    name: name.to_os_string(),
                    make: above == There::Nothing,
                }),
            }
        }
    }
}

/// Holds what is resolved to the refusals of every transfer; asks the disk.
pub fn check(
    destination: &Destination,
    sources: &[Named],
    is_move: bool,
    cancellable: &gio::Cancellable,
) -> Result<(), Refusal> {
    let arrival = destination.arrival();
    let paths = file_entry::paths_of(sources);
    if let Some(block) = crate::trash::transfer_block(&paths, &arrival.folder) {
        return Err(Refusal::Wastebasket(block));
    }
    match (&arrival.rename, sources) {
        // One item, perhaps into its own folder: that is a copy beside it, unless the name
        // is its own too.
        (Some(name), [source]) => {
            let mut whereabouts = crate::utils::Whereabouts::new(cancellable);
            if source.path.file_name() == Some(name.as_os_str())
                && whereabouts.already_in(&source.path, &arrival.folder)
            {
                return Err(Refusal::Itself);
            }
            if source.is_folder(cancellable) && whereabouts.inside(&arrival.folder, &source.path) {
                return Err(Refusal::Transfer(crate::utils::TransferBlock::IntoOwnSubtree));
            }
        }
        _ => {
            if let Some(block) =
                crate::utils::transfer_block_reason(sources, &arrival.folder, cancellable)
            {
                return Err(Refusal::Transfer(block));
            }
        }
    }
    match crate::archive::transfer_block_reason(&paths, &arrival.folder, is_move) {
        Some(block) => Err(Refusal::Archive(block)),
        None => Ok(()),
    }
}

/// [`Facts::look`], [`resolve`] and [`check`] in one: the dialog's verdict on a path.
pub fn judge(
    path: &Path,
    folder_meant: bool,
    sources: &[Named],
    is_move: bool,
    cancellable: &gio::Cancellable,
) -> Result<Destination, Refusal> {
    let destination = resolve(&Facts::look(path, folder_meant, sources, cancellable))?;
    check(&destination, sources, is_move, cancellable)?;
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(path: &str, there: There, above: There, count: usize) -> Facts {
        Facts {
            path: PathBuf::from(path),
            folder_meant: false,
            there,
            above,
            count,
            single_is_folder: false,
        }
    }

    fn named(folder: &str, name: &str, make: bool) -> Destination {
        Destination::As { folder: PathBuf::from(folder), name: OsString::from(name), make }
    }

    #[test]
    fn a_folder_that_is_there_takes_one_item_or_several() {
        for count in [1, 3] {
            assert_eq!(
                resolve(&facts("/data/backup", There::Folder, There::Folder, count)),
                Ok(Destination::Into(PathBuf::from("/data/backup")))
            );
        }
    }

    #[test]
    fn a_trailing_slash_means_a_folder_even_for_one() {
        let meant =
            Facts { folder_meant: true, ..facts("/data/new", There::Nothing, There::Folder, 1) };
        assert_eq!(resolve(&meant), Ok(Destination::IntoNew(PathBuf::from("/data/new"))));
        let file =
            Facts { folder_meant: true, ..facts("/data/a.txt", There::File, There::Folder, 1) };
        assert_eq!(resolve(&file), Err(Refusal::FileInTheWay(PathBuf::from("/data/a.txt"))));
    }

    #[test]
    fn several_go_into_a_folder_made_for_them_but_not_onto_a_file() {
        assert_eq!(
            resolve(&facts("/data/new/deeper", There::Nothing, There::Nothing, 2)),
            Ok(Destination::IntoNew(PathBuf::from("/data/new/deeper")))
        );
        assert_eq!(
            resolve(&facts("/data/a.txt", There::File, There::Folder, 2)),
            Err(Refusal::FileInTheWay(PathBuf::from("/data/a.txt")))
        );
    }

    #[test]
    fn one_item_takes_the_last_part_as_its_name() {
        assert_eq!(
            resolve(&facts("/data/report-2.pdf", There::Nothing, There::Folder, 1)),
            Ok(named("/data", "report-2.pdf", false))
        );
    }

    #[test]
    fn the_folder_for_a_new_name_is_made_when_it_is_not_there() {
        assert_eq!(
            resolve(&facts("/data/new/report.pdf", There::Nothing, There::Nothing, 1)),
            Ok(named("/data/new", "report.pdf", true))
        );
        assert_eq!(
            resolve(&facts("/data/a.txt/report.pdf", There::Nothing, There::File, 1)),
            Err(Refusal::FileInTheWay(PathBuf::from("/data/a.txt")))
        );
    }

    /// The question about replacing it follows, as for any name taken.
    #[test]
    fn one_file_onto_a_file_is_named_after_it() {
        assert_eq!(
            resolve(&facts("/data/a.txt", There::File, There::Folder, 1)),
            Ok(named("/data", "a.txt", false))
        );
    }

    #[test]
    fn one_folder_onto_a_file_is_refused() {
        let folder =
            Facts { single_is_folder: true, ..facts("/data/a.txt", There::File, There::Folder, 1) };
        assert_eq!(resolve(&folder), Err(Refusal::FolderOntoFile(PathBuf::from("/data/a.txt"))));
    }

    #[test]
    fn what_is_made_and_where_it_arrives() {
        let new = Destination::IntoNew(PathBuf::from("/data/new"));
        assert_eq!(new.to_make(), Some(Path::new("/data/new")));
        assert_eq!(new.arrival(), Arrival::into("/data/new"));
        assert_eq!(named("/data", "b.txt", false).to_make(), None);
        assert_eq!(named("/data/x", "b.txt", true).to_make(), Some(Path::new("/data/x")));
        assert_eq!(
            named("/data", "b.txt", false).arrival(),
            Arrival { folder: PathBuf::from("/data"), rename: Some(OsString::from("b.txt")) }
        );
    }

    fn tree() -> (tempfile::TempDir, Named, Named) {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"a").unwrap();
        let folder = tmp.path().join("box");
        std::fs::create_dir(&folder).unwrap();
        (tmp, Named::by_path(file), Named::by_path(folder))
    }

    /// A copy beside the original, as Total Commander's Shift+F5 makes one.
    #[test]
    fn one_item_may_go_into_its_own_folder_under_another_name() {
        let (tmp, file, _) = tree();
        let beside = named(tmp.path().to_str().unwrap(), "b.txt", false);
        assert_eq!(check(&beside, std::slice::from_ref(&file), false, &gfile::never()), Ok(()));
        let itself = named(tmp.path().to_str().unwrap(), "a.txt", false);
        assert_eq!(check(&itself, &[file], false, &gfile::never()), Err(Refusal::Itself));
    }

    #[test]
    fn into_their_own_folder_under_their_names_is_refused() {
        let (tmp, file, folder) = tree();
        assert_eq!(
            check(
                &Destination::Into(tmp.path().to_path_buf()),
                &[file, folder],
                false,
                &gfile::never()
            ),
            Err(Refusal::Transfer(crate::utils::TransferBlock::SameDirectory))
        );
    }

    /// A folder made inside the folder being copied is inside it all the same.
    #[test]
    fn a_folder_cannot_go_inside_itself_under_any_name() {
        let (_tmp, _, folder) = tree();
        let inside = Destination::IntoNew(folder.path.join("new"));
        assert_eq!(
            check(&inside, std::slice::from_ref(&folder), false, &gfile::never()),
            Err(Refusal::Transfer(crate::utils::TransferBlock::IntoOwnSubtree))
        );
        let renamed = named(folder.path.to_str().unwrap(), "copy", false);
        assert_eq!(
            check(&renamed, &[folder], false, &gfile::never()),
            Err(Refusal::Transfer(crate::utils::TransferBlock::IntoOwnSubtree))
        );
    }

    #[test]
    fn the_disk_is_asked_through_the_same_rules() {
        let (tmp, file, folder) = tree();
        assert_eq!(
            judge(
                &folder.path.join("a-copy.txt"),
                false,
                std::slice::from_ref(&file),
                false,
                &gfile::never()
            ),
            Ok(named(folder.path.to_str().unwrap(), "a-copy.txt", false))
        );
        assert_eq!(
            judge(&folder.path, false, std::slice::from_ref(&file), false, &gfile::never()),
            Ok(Destination::Into(folder.path.clone()))
        );
        assert_eq!(
            judge(&tmp.path().join("new"), true, &[file], false, &gfile::never()),
            Ok(Destination::IntoNew(tmp.path().join("new")))
        );
    }

    /// The dialog judges its path at every pause in the typing: two files or two hundred out of
    /// one folder, it asks the disk the same few things.
    #[test]
    fn a_verdict_asks_as_much_for_many_files_as_for_two() {
        let (tmp, _, folder) = tree();
        let asked = |count: usize| {
            let file = |n| Named {
                folder: Some(false),
                ..Named::by_path(tmp.path().join(format!("{n}.jpg")))
            };
            let sources: Vec<Named> = (0..count).map(file).collect();
            let before = gfile::asked::count();
            assert!(judge(&folder.path, false, &sources, true, &gfile::never()).is_ok());
            gfile::asked::count() - before
        };
        assert_eq!((asked(2), asked(200)), (4, 4));
    }
}
