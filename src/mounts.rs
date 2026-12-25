// SPDX-License-Identifier: GPL-3.0-or-later

//! What `/proc/self/mounts` says: the mount points, and which of them are far away.
//!
//! A search asks it: it does not go into a far one unless it starts there — a `stat` on a
//! mount whose server has gone waits for it. And every file operation does ([`is_far`]): a call
//! to a far place is one that may never be answered ([`crate::aside`]). And a deletion asks what is
//! mounted inside a folder it is to delete ([`inside`]): what is on another disk is not deleted.
//!
//! The table is bytes, as paths are: read as text, one mount point not in UTF-8 — a stick
//! named in another encoding — made the whole of it unreadable, and a search went into
//! every FUSE and network mount there was.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// The mount table as the kernel gives it, read now; empty if it cannot be read.
pub fn table() -> Vec<u8> {
    std::fs::read("/proc/self/mounts").unwrap_or_default()
}

/// Whether a filesystem of `kind` is far away: every FUSE filesystem (rclone, sshfs, a
/// monorepo fetched on demand), the network's own, and autofs, which mounts whatever is
/// entered. A search from the home folder went into a FUSE mount there and did not come
/// back; `find -xdev` had not gone in.
fn far_kind(kind: &[u8]) -> bool {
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
        Some((point, far_kind(kind)))
    })
}

/// Every mount point in `mounts`.
pub fn all(mounts: &[u8]) -> HashSet<PathBuf> {
    points(mounts).map(|(point, _)| point).collect()
}

/// The mount points in `mounts` whose files are far away.
pub fn far(mounts: &[u8]) -> Vec<PathBuf> {
    points(mounts).filter(|(_, far)| *far).map(|(point, _)| point).collect()
}

/// How long the table is taken for the one there is: a copy asks about every file of it.
const KEPT: Duration = Duration::from_secs(2);

/// The table as it was read last.
struct Known {
    read: Instant,
    /// The far away mount points: see [`standing`].
    far: Vec<PathBuf>,
    /// Every mount point.
    points: Vec<PathBuf>,
}

impl Known {
    fn of(mounts: &[u8]) -> Self {
        let last = standing(mounts);
        let far = last.iter().filter(|(_, far)| **far).map(|(point, _)| point.clone()).collect();
        Self { read: Instant::now(), far, points: last.into_keys().collect() }
    }
}

/// The mount points in `mounts` that are there to be entered, each with whether it is far away: of
/// several mounts at one place, the last is — autofs stays under what it has mounted.
fn standing(mounts: &[u8]) -> HashMap<PathBuf, bool> {
    points(mounts).collect()
}

/// The table, read now or no longer ago than `kept`.
fn known_for(kept: Duration) -> Arc<Known> {
    #[cfg(test)]
    if let Some(known) = pretended::table() {
        return known;
    }
    static KNOWN: Mutex<Option<Arc<Known>>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    match &*known {
        Some(known) if known.read.elapsed() < kept => known.clone(),
        _ => {
            let mut now = Known::of(&table());
            now.points.extend(crate::utils::test_hook(TEST_DISK_VARIABLE).map(PathBuf::from));
            now.points.extend(test_server().map(Path::to_path_buf));
            now.far.extend(test_server().map(Path::to_path_buf));
            known.insert(Arc::new(now)).clone()
        }
    }
}

/// The environment variable that names a folder taken for a disk mounted there — for the GUI tests,
/// and nothing else sets it: to mount one takes a right they have not.
const TEST_DISK_VARIABLE: &str = "GRUSTYFM_TEST_DISK";

/// The environment variable that names a folder taken for a server's mounted there — for the GUI
/// tests, and nothing else sets it. The server says nothing for as long as there is a file of the
/// folder's name with `.silent` after it ([`test_server_answers`]).
const TEST_SERVER_VARIABLE: &str = "GRUSTYFM_TEST_SERVER";

fn test_server() -> Option<&'static Path> {
    static SERVER: OnceLock<Option<PathBuf>> = OnceLock::new();
    let named = || crate::utils::test_hook(TEST_SERVER_VARIABLE).map(PathBuf::from);
    SERVER.get_or_init(named).as_deref()
}

/// Returns once the tests' server would answer about `path`, which is at once anywhere else:
/// called where a folder that is far away is read.
pub fn test_server_answers(path: &Path) {
    let Some(server) = test_server().filter(|server| path.starts_with(server)) else { return };
    let silent = server.with_added_extension("silent");
    while silent.exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn known() -> Arc<Known> {
    known_for(KEPT)
}

/// The folders asked about last on this thread, each with where it really is, by the table
/// there was: a copy goes on in one folder and into another.
#[derive(Default)]
struct Folders {
    by: Option<Arc<Known>>,
    folders: Vec<(PathBuf, Led)>,
}

const FOLDERS_KEPT: usize = 4;

impl Folders {
    /// Where `folder` leads, by `known`: gone to from the nearest folder asked about already. A
    /// walk goes down a level at a time, and back up; gone to from the root for each of them,
    /// a deep tree took more asking than everything else done to it — a tree of some thousand
    /// levels half a minute, where it had taken a third of a second.
    fn lead(&mut self, folder: &Path, known: &Arc<Known>) -> Led {
        if !self.by.as_ref().is_some_and(|by| Arc::ptr_eq(by, known)) {
            *self = Folders { by: Some(known.clone()), folders: Vec::new() };
        }
        // The same folder again, as a rule: a file of it is asked about at every step.
        let same = |(place, _): &&(PathBuf, Led)| place.as_os_str() == folder.as_os_str();
        if let Some((_, led)) = self.folders.iter().find(same) {
            return led.clone();
        }
        let above = self
            .folders
            .iter()
            .filter_map(|(place, led)| Some((folder.strip_prefix(place).ok()?, led)))
            .min_by_key(|(below, _)| below.as_os_str().len());
        // A folder found where its path says has no link on the way, nor has any above it.
        let over_a_known_one = || {
            self.folders.iter().any(|(place, led)| {
                place.starts_with(folder) && matches!(led, Led::Here(real) if real == place)
            })
        };
        let led = match above {
            Some((below, led)) if below.as_os_str().is_empty() => return led.clone(),
            _ if over_a_known_one() => Led::Here(folder.to_path_buf()),
            Some((below, Led::Here(place))) => lead(place, below, &known.far),
            Some((_, far)) => far.clone(),
            None => lead(Path::new("/"), folder, &known.far),
        };
        self.folders.truncate(FOLDERS_KEPT - 1);
        self.folders.insert(0, (folder.to_path_buf(), led.clone()));
        led
    }
}

thread_local! {
    static FOLDERS: RefCell<Folders> = RefCell::default();
}

/// Where a path leads.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Led {
    /// Into the far away place mounted here.
    Far(PathBuf),
    /// To this place on a disk of this machine.
    Here(PathBuf),
}

/// Whether what `path` leads to lies in a far away place, a link on the way and at the end of it
/// followed.
///
/// Nothing far away is asked, whatever the answer: the way is gone down from the root, and
/// stops at the first far mount point, before anything in it is looked at. So the main thread
/// may ask. `statfs`, which answered this before, goes to the server itself, and a search that
/// ended in a folder whose server had gone froze the window.
pub fn is_far(path: &Path) -> bool {
    far_point(path, true).is_some()
}

/// Whether what is at `path` itself lies in one: a link there not followed, wherever it leads.
/// What asks nothing of the disk, once the folder is known: a copy asks it of a file at every
/// step, and the `readlink` that following takes was a third of the time a small file took.
pub fn is_far_itself(path: &Path) -> bool {
    far_point(path, false).is_some()
}

/// The mount point of the far away place `path` lies in — `None` for one on this machine's disks.
/// `follow` as in [`is_far`], or not, as in [`is_far_itself`]; asks as little.
pub fn far_point(path: &Path, follow: bool) -> Option<PathBuf> {
    let known = known();
    let led = match (path.parent(), path.file_name()) {
        (Some(folder), Some(name)) => {
            match FOLDERS.with_borrow_mut(|asked| asked.lead(folder, &known)) {
                Led::Here(folder) if !follow => {
                    let place = folder.join(name);
                    if known.far.iter().any(|point| point.as_os_str() == place.as_os_str()) {
                        Led::Far(place)
                    } else {
                        Led::Here(place)
                    }
                }
                Led::Here(folder) => lead(&folder, Path::new(name), &known.far),
                far => far,
            }
        }
        _ => lead(Path::new("/"), path, &known.far),
    };
    match led {
        Led::Far(point) => Some(point),
        Led::Here(_) => None,
    }
}

/// The names in `folder` a far away place is mounted at: entries of a folder of this machine's
/// that are to be asked about as one asks a server. None, for a folder that is far away itself.
/// Asks as little as [`is_far`].
pub fn far_in(folder: &Path) -> Vec<OsString> {
    let known = known();
    match FOLDERS.with_borrow_mut(|asked| asked.lead(folder, &known)) {
        Led::Here(folder) => known
            .far
            .iter()
            .filter(|point| point.parent() == Some(&folder))
            .filter_map(|point| point.file_name().map(ToOwned::to_owned))
            .collect(),
        Led::Far(_) => Vec::new(),
    }
}

/// What is mounted in each of the things at `paths`, by the table there is now: the thing itself,
/// if something is mounted at it, and else every place inside it where something is — but for
/// those inside one another, which come with the outer. Each as a path that begins as the one
/// asked about does, an administrator's included. A link is itself, wherever it leads.
///
/// Asks as little as [`is_far`], and so the main thread may ask.
pub fn inside<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<Vec<PathBuf>> {
    let known = known_for(Duration::ZERO);
    // The folder the things are in, which is one as a rule, and the mount points under it.
    let mut under: HashMap<&Path, (PathBuf, Vec<&PathBuf>)> = HashMap::new();
    let mut inside_one = |path: &'a Path| {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return vec![path.to_path_buf()];
        };
        let (place, points) = under.entry(folder).or_insert_with(|| {
            let local = crate::admin::local_of(folder).unwrap_or_else(|| folder.to_path_buf());
            let place = match FOLDERS.with_borrow_mut(|asked| asked.lead(&local, &known)) {
                Led::Here(place) => place,
                // What is mounted in there again has its place in the table by the server's own.
                Led::Far(_) => local,
            };
            let points = known.points.iter().filter(|point| point.starts_with(&place)).collect();
            (place, points)
        });
        let place = place.join(name);
        let below = points.iter().filter_map(|point| point.strip_prefix(&place).ok());
        let mut found: Vec<PathBuf> = below
            // `join` of nothing would leave a slash at the end.
            .map(|below| path.components().chain(below.components()).collect())
            .collect();
        // A folder comes right before what is in it.
        found.sort();
        found.dedup_by(|inner, outer| inner.starts_with(outer));
        found
    };
    paths.into_iter().map(&mut inside_one).collect()
}

/// A folder of this machine's taken for a far away place mounted there, so that a test needs no
/// server for what is done about one.
#[cfg(test)]
pub mod pretended {
    use super::*;

    thread_local! {
        static TABLE: RefCell<Option<Arc<Known>>> = const { RefCell::new(None) };
    }

    /// `folder` is a far away mount point for this thread, until what this gives is dropped.
    pub fn mounted_at(folder: &Path) -> Pretended {
        let far = vec![folder.canonicalize().unwrap()];
        TABLE.set(Some(Arc::new(Known { read: Instant::now(), points: far.clone(), far })));
        Pretended
    }

    /// Another disk of this machine's is mounted at each of `folders`, as [`mounted_at`] has it.
    pub fn disks_at(folders: &[&Path]) -> Pretended {
        let points = folders.iter().map(|folder| folder.canonicalize().unwrap()).collect();
        TABLE.set(Some(Arc::new(Known { read: Instant::now(), far: Vec::new(), points })));
        Pretended
    }

    pub struct Pretended;

    impl Drop for Pretended {
        fn drop(&mut self) {
            TABLE.take();
        }
    }

    /// The folders whose server says nothing, for every thread: a far away place is asked on
    /// another.
    static SILENT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// [`mounted_at`], and whoever asks something of it ([`answers`]) waits, until what this
    /// gives is dropped.
    pub fn silent_at(folder: &Path) -> Silent {
        let folder = folder.canonicalize().unwrap();
        SILENT.lock().unwrap().push(folder.clone());
        Silent { _mounted: mounted_at(&folder), folder }
    }

    pub struct Silent {
        _mounted: Pretended,
        folder: PathBuf,
    }

    impl Drop for Silent {
        fn drop(&mut self) {
            SILENT.lock().unwrap().retain(|folder| *folder != self.folder);
        }
    }

    /// Returns once what `path` leads to would answer: called where a far away place is asked.
    pub fn answers(path: &Path) {
        let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        while SILENT.lock().unwrap().iter().any(|folder| real.starts_with(folder)) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub(super) fn table() -> Option<Arc<Known>> {
        TABLE.with_borrow(Clone::clone)
    }
}

/// Where `path` leads from the folder `from`, by the mount points in `far`.
fn lead(from: &Path, path: &Path, far: &[PathBuf]) -> Led {
    // As many links as the kernel follows; past that it refuses the path too.
    const LINKS: usize = 40;
    let mut links = 0;
    let mut at = from.to_path_buf();
    let mut left = Vec::new();
    let push = |left: &mut Vec<OsString>, path: &Path| {
        left.extend(path.components().rev().map(|component| component.as_os_str().to_owned()));
    };
    push(&mut left, path);
    while let Some(next) = left.pop() {
        match Path::new(&next).components().next() {
            Some(Component::RootDir) => at = PathBuf::from("/"),
            Some(Component::ParentDir) => {
                at.pop();
            }
            Some(Component::Normal(name)) => {
                at.push(name);
                if far.iter().any(|point| point.as_os_str() == at.as_os_str()) {
                    return Led::Far(at);
                }
                // One call for a link and for anything else: what is no link is refused.
                if let Ok(target) = std::fs::read_link(&at)
                    && links < LINKS
                {
                    links += 1;
                    at.pop();
                    push(&mut left, &target);
                }
            }
            _ => {}
        }
    }
    Led::Here(at)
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

    /// The way is gone down from the root, through links, and stops at a far mount point: it
    /// is never looked into. Here nothing is mounted, so whatever was asked of it would be
    /// answered, and the table alone says that it is far.
    #[test]
    fn a_path_is_far_by_the_mount_point_it_leads_through() {
        let tmp = tempfile::TempDir::new().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        for folder in ["server/deep", "disk", "plain"] {
            std::fs::create_dir_all(top.join(folder)).unwrap();
        }
        let link = |to: &str, name: &str| std::os::unix::fs::symlink(to, top.join(name)).unwrap();
        link("server/deep", "to-server");
        link("plain", "to-plain");
        link("loop", "loop");
        link("../server", "plain/up-and-over");
        let points = [top.join("server")];
        let far = |path: &str| lead(Path::new("/"), &top.join(path), &points);
        let server = Led::Far(top.join("server"));

        for path in ["server", "server/deep/a.txt", "to-server/a.txt", "plain/up-and-over/a.txt"] {
            assert_eq!(far(path), server, "{path}");
        }
        assert_eq!(far("disk/a.txt"), Led::Here(top.join("disk/a.txt")));
        assert_eq!(far("to-plain/not/there"), Led::Here(top.join("plain/not/there")));
        assert_eq!(far("disk/../plain/a.txt"), Led::Here(top.join("plain/a.txt")));
        assert!(matches!(far("loop/a.txt"), Led::Here(_)));
    }

    /// A link to a far away place is a file of this machine's, to be deleted or renamed as one;
    /// what is in the folder it leads to is far whichever way it is asked.
    #[test]
    fn a_link_into_a_far_place_is_not_in_it_itself() {
        let tmp = tempfile::TempDir::new().unwrap();
        let server = tmp.path().join("server");
        std::fs::create_dir(&server).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink("server", &link).unwrap();
        let _far = pretended::mounted_at(&server);

        assert!(is_far(&link) && !is_far_itself(&link));
        for path in [&server, &server.join("a.txt"), &link.join("a.txt")] {
            assert!(is_far(path) && is_far_itself(path), "{}", path.display());
        }
        assert!(!is_far(tmp.path()) && !is_far_itself(&tmp.path().join("server2")));
    }

    /// The mount points in a folder, reached through a link too; those deeper in it are none of
    /// its entries, and a folder far away itself has none of its own.
    #[test]
    fn the_far_entries_of_a_folder_are_the_mount_points_in_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("home/work/deep")).unwrap();
        std::os::unix::fs::symlink("home", tmp.path().join("link")).unwrap();
        let _far = pretended::mounted_at(&tmp.path().join("home/work"));
        for home in ["home", "link"] {
            assert_eq!(far_in(&tmp.path().join(home)), ["work"], "{home}");
        }
        for other in ["", "home/work", "home/work/deep"] {
            assert!(far_in(&tmp.path().join(other)).is_empty(), "{other}");
        }
    }

    /// Asked from a folder known already, below it or above it, a path leads where it does asked
    /// from the root — through a link too, and up again out of one.
    #[test]
    fn a_folder_known_already_leads_the_others_where_the_root_does() {
        let tmp = tempfile::TempDir::new().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(top.join("a/b/c")).unwrap();
        std::fs::create_dir_all(top.join("server/deep")).unwrap();
        std::fs::create_dir_all(top.join("elsewhere/in")).unwrap();
        std::os::unix::fs::symlink("../../elsewhere/in", top.join("a/b/link")).unwrap();
        std::os::unix::fs::symlink("../server/deep", top.join("a/far")).unwrap();
        let far = vec![top.join("server")];
        let known = Arc::new(Known { read: Instant::now(), points: far.clone(), far });
        let ways = ["a", "a/b", "a/b/c", "a/b/link", "a/b/link/..", "a/far", "a/far/x", "server"];
        for first in ways {
            for second in ways {
                let mut folders = Folders::default();
                folders.lead(&top.join(first), &known);
                assert_eq!(
                    folders.lead(&top.join(second), &known),
                    lead(Path::new("/"), &top.join(second), &known.far),
                    "{second} after {first}"
                );
            }
        }
    }

    /// What is mounted over an automount is what is there: autofs is far, a disk it mounted
    /// is not.
    #[test]
    fn of_two_mounts_at_one_place_the_last_is_the_one_there() {
        let mounts = b"systemd-1 /boot/efi autofs rw 0 0\n/dev/sda1 /boot/efi vfat rw 0 0\n";
        let far = |mounts| Known::of(mounts).far;
        assert_eq!(far(mounts), Vec::<PathBuf>::new());
        assert_eq!(far(&mounts[..34]), [PathBuf::from("/boot/efi")]);
    }

    /// What is mounted in a thing is known by the way there, through links on the way to it; and
    /// what a link in it leads to is not in it.
    #[test]
    fn what_is_mounted_inside_a_thing_is_known() {
        let tmp = tempfile::TempDir::new().unwrap();
        let top = tmp.path();
        for folder in ["home/a/b/server/in", "home/a/b/server-2", "home/a/disk", "home/ab"] {
            std::fs::create_dir_all(top.join(folder)).unwrap();
        }
        std::os::unix::fs::symlink("home", top.join("way")).unwrap();
        std::os::unix::fs::symlink("a/disk", top.join("home/link")).unwrap();
        let disks = ["home/a/b/server", "home/a/b/server/in", "home/a/disk"];
        let disks = disks.map(|disk| top.join(disk));
        let _disks = pretended::disks_at(&disks.each_ref().map(PathBuf::as_path));
        let found = |path: &str| {
            let found = inside([top.join(path).as_path()]).remove(0);
            let below = found.iter().map(|point| point.strip_prefix(top).unwrap());
            below.map(|point| point.to_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(found("home/a"), ["home/a/b/server", "home/a/disk"]);
        assert_eq!(found("way/a"), ["way/a/b/server", "way/a/disk"]);
        assert_eq!(found("home/a/b"), ["home/a/b/server"]);
        assert_eq!(found("home/a/disk"), ["home/a/disk"]);
        assert_eq!(found("home/a/b/server/in"), ["home/a/b/server/in"]);
        for free in ["home/ab", "home/link", "way", "home/a/b/server-2", "home/a/disk/x"] {
            assert!(found(free).is_empty(), "{free}");
        }

        let admin = crate::admin::path_of(&top.join("way/a/b")).unwrap();
        assert_eq!(inside([admin.as_path()]), [[admin.join("server")]]);
    }

    #[test]
    fn a_folder_of_this_machine_is_not_far() {
        let tmp = tempfile::TempDir::new().unwrap();
        for path in [tmp.path(), &tmp.path().join("not/there"), Path::new("/")] {
            assert!(!is_far(path), "{}", path.display());
        }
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
    }
}
