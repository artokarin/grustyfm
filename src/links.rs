// SPDX-License-Identifier: GPL-3.0-or-later

//! Links made from the menu of files: where one may be made, and what a symbolic one holds.
//!
//! A link goes where the F5 dialog would put a copy ([`crate::destination`]): the other
//! panel's folder under the item's own name, or a path edited there. It is then held to
//! rules of its own — [`block`], a pure function of where things are ([`Situation`]):
//!
//! - **Nothing is replaced.** A name already taken refuses the link ([`taken`]): a link put
//!   in a file's place would lose the file.
//! - **No archive, either way.** Nothing can be written inside one, and a link into one
//!   leads through a FUSE path that goes when the archive's mount does.
//! - **A hard link is `link(2)`.** GIO has no call for it, so it is made on this computer's
//!   own disks only — not on a server or a phone, not in an administrator's place — and
//!   within one filesystem, which the kernel insists on. Never of a folder: the menu does
//!   not offer it.
//! - **A symbolic link on a mount leads within that mount**, and one on this computer does
//!   not lead onto a mount: it would lead through a path under the runtime directory, which
//!   is there only while the mount is.
//!
//! What a symbolic link holds is [`link_text`]: the target's path, or with `relative` the
//! way to it from the link's folder. On a mount it is always the way: a path of ours means
//! nothing to the server. An administrator's place is written as the path it stands for.

use std::io;
use std::path::{Component, Path, PathBuf};

use tr::tr;

use crate::destination::{self, Arrival, Destination, Facts, Refusal};
use crate::file_entry::{self, Named};
use crate::gfile;

/// Which link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Symbolic,
    Hard,
}

/// Where a path is, as far as links go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// On this computer, by its own path.
    Here,
    /// An administrator's place: the path on this computer it stands for.
    Admin(PathBuf),
    /// On a gvfs mount — a server, a phone: the directory the mount appears under.
    Mount(PathBuf),
    /// Inside an archive.
    Archive,
}

impl Place {
    pub fn of(path: &Path) -> Place {
        Self::of_under(path, &crate::remote::gvfs_root())
    }

    fn of_under(path: &Path, gvfs_root: &Path) -> Place {
        // First: the administrator's mount is a gvfs mount too.
        if let Some(local) = crate::admin::local_under(path, gvfs_root) {
            return Place::Admin(local);
        }
        match (
            crate::remote::scheme_under(path, gvfs_root),
            crate::remote::mount_root_under(path, gvfs_root),
        ) {
            (Some(crate::remote::ARCHIVE_SCHEME), _) => Place::Archive,
            (Some(_), Some(mount)) => Place::Mount(mount),
            _ => Place::Here,
        }
    }
}

/// Why a link is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkBlock {
    /// Made inside an archive, or leading into one.
    Archive,
    /// A hard link off this computer's own disks.
    HardNotHere,
    /// A hard link onto another filesystem than its file's.
    HardAcrossDisks,
    /// A symbolic link on a mount, leading off it.
    OffTheMount,
    /// A symbolic link on this computer, leading onto a mount.
    OntoAMount,
    /// Names the links would take are in the folder already: the first, and how many.
    Taken { first: String, count: usize },
}

impl LinkBlock {
    pub fn message(&self) -> String {
        match self {
            LinkBlock::Archive => {
                tr!("A link cannot be made in an archive, and cannot lead into one")
            }
            LinkBlock::HardNotHere => tr!(
                "A hard link can only be made on this computer's own disks: not on a server and not as the administrator"
            ),
            LinkBlock::HardAcrossDisks => {
                tr!("A hard link can only be made on the same disk as the file")
            }
            LinkBlock::OffTheMount => {
                tr!("A link on a server can only lead to a file on the same server")
            }
            LinkBlock::OntoAMount => tr!(
                "A link on this computer cannot lead to a server: it would work only while the server is connected"
            ),
            LinkBlock::Taken { first, count: 1 } => tr!("\"{}\" is already in this folder", first),
            LinkBlock::Taken { count, .. } => tr!("{n} of these names is already in this folder"
                | "{n} of these names are already in this folder" % *count),
        }
    }
}

/// What [`block`] decides by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Situation {
    /// Where the links are made.
    pub folder: Place,
    /// Where each item they lead to is.
    pub sources: Vec<Place>,
    /// Every item is on the folder's filesystem. Asked for hard links on this computer
    /// only; `false` otherwise.
    pub one_disk: bool,
}

impl Situation {
    /// Asks the disk: off the main thread.
    pub fn look(
        kind: LinkKind,
        folder: &Path,
        sources: &[PathBuf],
        cancellable: &gio::Cancellable,
    ) -> Situation {
        let folder_place = Place::of(folder);
        let source_places: Vec<Place> = sources.iter().map(|source| Place::of(source)).collect();
        let all_here =
            folder_place == Place::Here && source_places.iter().all(|place| *place == Place::Here);
        let one_disk = kind == LinkKind::Hard && all_here && {
            // A folder still to be made will be on the disk of the nearest one above it.
            let there = folder
                .ancestors()
                .find(|above| gfile::exists(above, cancellable))
                .unwrap_or(folder);
            sources.iter().all(|source| gfile::same_filesystem(source, there, cancellable))
        };
        Situation { folder: folder_place, sources: source_places, one_disk }
    }
}

/// Why links of `kind` may not be made as `situation` has it, if they may not.
pub fn block(kind: LinkKind, situation: &Situation) -> Option<LinkBlock> {
    let Situation { folder, sources, one_disk } = situation;
    if *folder == Place::Archive || sources.contains(&Place::Archive) {
        return Some(LinkBlock::Archive);
    }
    match kind {
        LinkKind::Hard => {
            if *folder != Place::Here || sources.iter().any(|source| *source != Place::Here) {
                Some(LinkBlock::HardNotHere)
            } else {
                (!one_disk).then_some(LinkBlock::HardAcrossDisks)
            }
        }
        LinkKind::Symbolic => match folder {
            Place::Mount(_) => {
                sources.iter().any(|source| source != folder).then_some(LinkBlock::OffTheMount)
            }
            _ => sources
                .iter()
                .any(|source| matches!(source, Place::Mount(_)))
                .then_some(LinkBlock::OntoAMount),
        },
    }
}

/// The names the links would take that are in their folder already. Asks the disk.
pub fn taken(
    arrival: &Arrival,
    sources: &[PathBuf],
    cancellable: &gio::Cancellable,
) -> Option<LinkBlock> {
    let names: Vec<String> = sources
        .iter()
        .filter_map(|source| arrival.name_of(source, cancellable))
        .filter(|name| gfile::exists(&arrival.folder.join(name), cancellable))
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    let first = names.first()?.clone();
    Some(LinkBlock::Taken { first, count: names.len() })
}

/// The dialog's verdict on a path for links of `kind` to `sources`: where the F5 dialog
/// would put a copy ([`destination::resolve`]), held to the links' rules, then to the
/// refusals of every transfer, then to the names taken. Asks the disk.
pub fn judge(
    kind: LinkKind,
    path: &Path,
    folder_meant: bool,
    sources: &[Named],
    cancellable: &gio::Cancellable,
) -> Result<Destination, Refusal> {
    let destination = destination::resolve(&Facts::look(path, folder_meant, sources, cancellable))?;
    let arrival = destination.arrival();
    let paths = file_entry::paths_of(sources);
    if let Some(block) = block(kind, &Situation::look(kind, &arrival.folder, &paths, cancellable)) {
        return Err(Refusal::Link(block));
    }
    destination::check(&destination, sources, false, cancellable)?;
    match taken(&arrival, &paths, cancellable) {
        Some(block) => Err(Refusal::Link(block)),
        None => Ok(destination),
    }
}

/// What a symbolic link made in `folder` to `target` holds. Asks the disk, for the real
/// folders a relative path is counted between.
pub fn link_text(
    folder: &Path,
    target: &Path,
    relative: bool,
    cancellable: &gio::Cancellable,
) -> PathBuf {
    link_text_under(folder, target, relative, &crate::remote::gvfs_root(), cancellable)
}

fn link_text_under(
    folder: &Path,
    target: &Path,
    relative: bool,
    gvfs_root: &Path,
    cancellable: &gio::Cancellable,
) -> PathBuf {
    let local = |path: &Path| {
        crate::admin::local_under(path, gvfs_root).unwrap_or_else(|| path.to_path_buf())
    };
    match Place::of_under(folder, gvfs_root) {
        // A path of ours means nothing to the server: the way there, as the mount shows it.
        Place::Mount(_) => relative_path(folder, target),
        _ => link_text_here(&local(folder), &local(target), relative, cancellable),
    }
}

fn link_text_here(
    folder: &Path,
    target: &Path,
    relative: bool,
    cancellable: &gio::Cancellable,
) -> PathBuf {
    if !relative {
        return target.to_path_buf();
    }
    // Both folders as they really are: through a folder that is a link, `..` leads up from
    // where it points, not from where the path came by. The target itself is not resolved
    // — a link to a link leads to that link, as `ln -s` makes it.
    let target = match (target.parent(), target.file_name()) {
        (Some(parent), Some(name)) => real(parent, cancellable).join(name),
        _ => target.to_path_buf(),
    };
    relative_path(&real(folder, cancellable), &target)
}

/// `path` with every link on the way resolved, as far as it exists; the rest as it stands.
/// A folder still to be made is there by then, under the one above it.
fn real(path: &Path, cancellable: &gio::Cancellable) -> PathBuf {
    path.ancestors()
        .find_map(|above| {
            let found = gfile::real_path(above, cancellable).ok()?;
            let rest = path.strip_prefix(above).ok()?;
            Some(if rest.as_os_str().is_empty() { found } else { found.join(rest) })
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// The way from the folder `from` to `to`, both absolute: up past what they do not share,
/// then down. By the paths alone.
pub fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from: Vec<Component> = from.components().collect();
    let to: Vec<Component> = to.components().collect();
    let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut way = PathBuf::new();
    for _ in shared..from.len() {
        way.push("..");
    }
    for part in &to[shared..] {
        way.push(part);
    }
    // A link to the folder it is in.
    if way.as_os_str().is_empty() {
        way.push(".");
    }
    way
}

/// Makes one link at `link` to `source`. Blocking.
pub fn make(
    kind: LinkKind,
    source: &Path,
    link: &Path,
    relative: bool,
    cancellable: &gio::Cancellable,
) -> io::Result<()> {
    match kind {
        LinkKind::Symbolic => {
            let folder = link.parent().unwrap_or(Path::new("/"));
            let text = link_text(folder, source, relative, cancellable);
            gfile::make_symlink(link, &text, cancellable)
        }
        LinkKind::Hard => gfile::make_hard_link(source, link, cancellable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    const GVFS: &str = "/run/user/1000/gvfs";

    fn place(path: &str) -> Place {
        Place::of_under(Path::new(path), Path::new(GVFS))
    }

    #[test]
    fn a_place_is_told_by_its_mount() {
        assert_eq!(place("/home/u/a.txt"), Place::Here);
        assert_eq!(
            place("/run/user/1000/gvfs/admin:/etc/hosts"),
            Place::Admin(PathBuf::from("/etc/hosts"))
        );
        assert_eq!(
            place("/run/user/1000/gvfs/sftp:host=example-server/home/u/a.txt"),
            Place::Mount(PathBuf::from("/run/user/1000/gvfs/sftp:host=example-server"))
        );
        assert_eq!(
            place("/run/user/1000/gvfs/archive:host=file%253A%252F%252F%252Fa.zip/x"),
            Place::Archive
        );
    }

    #[test]
    fn the_way_goes_up_past_what_is_not_shared_then_down() {
        let way = |from: &str, to: &str| relative_path(Path::new(from), Path::new(to));
        assert_eq!(way("/home/u/docs", "/home/u/docs/a.txt"), PathBuf::from("a.txt"));
        assert_eq!(way("/home/u/links", "/home/u/docs/a.txt"), PathBuf::from("../docs/a.txt"));
        assert_eq!(
            way("/home/u/a/b/c", "/home/u/docs/a.txt"),
            PathBuf::from("../../../docs/a.txt")
        );
        assert_eq!(way("/home/u", "/home/u/docs/deep/a.txt"), PathBuf::from("docs/deep/a.txt"));
        assert_eq!(way("/home/u", "/etc/hosts"), PathBuf::from("../../etc/hosts"));
        assert_eq!(way("/home/u/docs/inner", "/home/u/docs"), PathBuf::from(".."));
        assert_eq!(way("/home/u", "/home/u"), PathBuf::from("."));
        assert_eq!(way("/home/u/docs/", "/home/u/docs/a.txt"), PathBuf::from("a.txt"));
    }

    fn situation(folder: Place, sources: Vec<Place>, one_disk: bool) -> Situation {
        Situation { folder, sources, one_disk }
    }

    #[test]
    fn an_archive_refuses_a_link_either_way() {
        for kind in [LinkKind::Symbolic, LinkKind::Hard] {
            assert_eq!(
                block(kind, &situation(Place::Archive, vec![Place::Here], true)),
                Some(LinkBlock::Archive)
            );
            assert_eq!(
                block(kind, &situation(Place::Here, vec![Place::Archive], true)),
                Some(LinkBlock::Archive)
            );
        }
    }

    #[test]
    fn a_hard_link_is_made_on_this_computer_within_one_disk() {
        let hard = |s: Situation| block(LinkKind::Hard, &s);
        assert_eq!(hard(situation(Place::Here, vec![Place::Here, Place::Here], true)), None);
        assert_eq!(
            hard(situation(Place::Here, vec![Place::Here], false)),
            Some(LinkBlock::HardAcrossDisks)
        );
        let mount = Place::Mount(PathBuf::from("/run/user/1000/gvfs/sftp:host=h"));
        assert_eq!(
            hard(situation(mount.clone(), vec![mount], false)),
            Some(LinkBlock::HardNotHere)
        );
        let admin = Place::Admin(PathBuf::from("/etc"));
        assert_eq!(
            hard(situation(admin.clone(), vec![Place::Here], false)),
            Some(LinkBlock::HardNotHere)
        );
        assert_eq!(hard(situation(Place::Here, vec![admin], false)), Some(LinkBlock::HardNotHere));
    }

    #[test]
    fn a_symbolic_link_on_a_mount_stays_on_it_and_one_here_stays_here() {
        let symbolic = |s: Situation| block(LinkKind::Symbolic, &s);
        let one = Place::Mount(PathBuf::from("/run/user/1000/gvfs/sftp:host=one"));
        let two = Place::Mount(PathBuf::from("/run/user/1000/gvfs/sftp:host=two"));
        assert_eq!(symbolic(situation(one.clone(), vec![one.clone()], false)), None);
        assert_eq!(
            symbolic(situation(one.clone(), vec![two.clone()], false)),
            Some(LinkBlock::OffTheMount)
        );
        assert_eq!(
            symbolic(situation(one.clone(), vec![Place::Here], false)),
            Some(LinkBlock::OffTheMount)
        );
        assert_eq!(
            symbolic(situation(Place::Here, vec![Place::Here, two], false)),
            Some(LinkBlock::OntoAMount)
        );
        // The administrator's places are this computer's: one way or the other is fine.
        let admin = Place::Admin(PathBuf::from("/etc"));
        assert_eq!(symbolic(situation(admin.clone(), vec![Place::Here], false)), None);
        assert_eq!(symbolic(situation(Place::Here, vec![admin], false)), None);
        // Another disk is no reason to refuse a symbolic link.
        assert_eq!(symbolic(situation(Place::Here, vec![Place::Here], false)), None);
    }

    #[test]
    fn a_link_on_a_mount_holds_the_way_there_whatever_is_asked() {
        let folder = Path::new("/run/user/1000/gvfs/sftp:host=h/home/u/links");
        let target = Path::new("/run/user/1000/gvfs/sftp:host=h/home/u/docs/a.txt");
        for relative in [false, true] {
            assert_eq!(
                link_text_under(folder, target, relative, Path::new(GVFS), &gfile::never()),
                PathBuf::from("../docs/a.txt")
            );
        }
    }

    #[test]
    fn an_administrators_place_is_written_as_the_path_it_stands_for() {
        let folder = Path::new("/nonexistent-grustyfm-test/links");
        let target = Path::new("/run/user/1000/gvfs/admin:/nonexistent-grustyfm-test/docs/a.txt");
        assert_eq!(
            link_text_under(folder, target, false, Path::new(GVFS), &gfile::never()),
            PathBuf::from("/nonexistent-grustyfm-test/docs/a.txt")
        );
        assert_eq!(
            link_text_under(folder, target, true, Path::new(GVFS), &gfile::never()),
            PathBuf::from("../docs/a.txt")
        );
    }

    /// Counted by the paths alone, `../docs/a.txt` from a folder reached through a link
    /// would lead from where the link points instead.
    #[test]
    fn a_relative_path_is_counted_between_the_real_folders() {
        let tmp = tempfile::TempDir::new().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(base.join("docs")).unwrap();
        std::fs::create_dir_all(base.join("deep/inner")).unwrap();
        std::os::unix::fs::symlink(base.join("deep/inner"), base.join("shortcut")).unwrap();
        let target = base.join("docs/a.txt");
        assert_eq!(
            link_text_here(&base.join("shortcut"), &target, true, &gfile::never()),
            PathBuf::from("../../docs/a.txt")
        );
        assert_eq!(link_text_here(&base.join("shortcut"), &target, false, &gfile::never()), target);
        // A folder still to be made counts from the one above it that is there.
        assert_eq!(
            link_text_here(&base.join("shortcut/new"), &target, true, &gfile::never()),
            PathBuf::from("../../../docs/a.txt")
        );
    }

    #[test]
    fn links_are_made_and_a_taken_name_is_refused() {
        let tmp = tempfile::TempDir::new().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let source = base.join("a.txt");
        std::fs::write(&source, "data").unwrap();
        std::fs::create_dir(base.join("links")).unwrap();
        let sources = [Named::by_path(source.clone())];

        let symbolic =
            judge(LinkKind::Symbolic, &base.join("links"), false, &sources, &gfile::never())
                .unwrap();
        assert_eq!(symbolic, Destination::Into(base.join("links")));
        make(LinkKind::Symbolic, &source, &base.join("links/a.txt"), true, &gfile::never())
            .unwrap();
        assert_eq!(
            std::fs::read_link(base.join("links/a.txt")).unwrap(),
            PathBuf::from("../a.txt")
        );

        assert_eq!(
            judge(LinkKind::Hard, &base.join("links"), false, &sources, &gfile::never()),
            Err(Refusal::Link(LinkBlock::Taken { first: "a.txt".to_owned(), count: 1 }))
        );
        let named =
            judge(LinkKind::Hard, &base.join("links/b.txt"), false, &sources, &gfile::never())
                .unwrap();
        let link = named.arrival().folder.join(named.arrival().rename.unwrap());
        make(LinkKind::Hard, &source, &link, false, &gfile::never()).unwrap();
        assert_eq!(
            std::fs::metadata(&link).unwrap().ino(),
            std::fs::metadata(&source).unwrap().ino()
        );

        // Beside itself under its own name is no link at all.
        assert_eq!(
            judge(LinkKind::Symbolic, &source, false, &sources, &gfile::never()),
            Err(Refusal::Itself)
        );
    }
}
