// SPDX-License-Identifier: GPL-3.0-or-later

//! Deleting inside a tree, and changing permissions there, without being led out of it.
//!
//! Both walk a tree first and then go down the list of what was in it, by path; between the two
//! minutes may pass. Whoever may write into a folder of the tree could put a link in the place
//! of a folder inside it meanwhile: with `uploads/zz` a link to `/etc`, the turn of
//! `uploads/zz/shadow` came, and `/etc/shadow` was deleted — in an administrator's place, by
//! root. So nothing is reached here through a link that is in the tree ([`Within`]).
//!
//! **On what the system has mounted** the way down goes by open folders, as `rm -rf` and
//! `chmod -R` go: each opened in the one before it, never through a link (`openat` with
//! `O_NOFOLLOW`), and the entry itself taken by its name in the last (`unlinkat`). What is
//! put in the place of a folder that is open changes nothing for what is being done in it.
//!
//! **gvfs has no open folders to give**, a server's or an administrator's: there each folder on
//! the way is asked what it is before what is in it is touched. That leaves the moment between
//! the answer and the call, and a link put there in just that moment is followed. For an
//! administrator's place, where root would follow it, the way is asked about before every entry;
//! on a server, where each question is a round trip, an answer is good for a second
//! ([`ANSWER_LASTS`]).
//!
//! **What is deleted is what was seen there, and nothing else** ([`Within::delete`]): by path alone,
//! a file somebody had put in the place of an emptied folder went for that folder. It is looked at
//! in the open folder, right before it goes. On a server a folder's listing says it of all that
//! is in the folder ([`Within::by_listings`]), or each entry is asked about — and there, too, is
//! the moment between the answer and the call.
//!
//! **Nor is anything deleted on another disk** mounted inside the tree: each folder on the way down
//! is to be on the mount the tree is on, by the kernel's number for it. Its device would not do:
//! a folder mounted a second time elsewhere (`mount --bind`) has the same one.
//!
//! The folder the tree is in — the panel's own — may be reached through links, and is. It is held
//! open from the beginning; where it cannot be, it is noted which one it is, by its number, and
//! it is to be that one still. The number alone would not do for every disk: FAT gives a folder
//! another once the kernel has let go of it.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use gio::prelude::*;
use tr::tr;

use crate::gfile::{self, Info, Kind, Modified, Thing};

/// How long a server's word that a folder is a folder is taken for true.
const ANSWER_LASTS: Duration = Duration::from_secs(1);

/// How long what a server listed in a folder is taken for what is there: this, or ten times what
/// the listing took, so that a big folder is not read over and over.
const LISTING_LASTS: Duration = Duration::from_secs(5);

/// How many things picked in one folder of a server are asked about one by one, before that
/// folder is listed for them: there may be a thousand others in it.
const ONE_BY_ONE: usize = 32;

/// How many folders are held open at most on the way down. In a tree deeper than that the way
/// is gone down again now and then: a process has about a thousand descriptors for everything.
const HELD_OPEN: usize = 32;

/// The entries of one folder and all that is under them, to be worked on one by one.
pub struct Within {
    base: PathBuf,
    way: Way,
    /// What is mounted in there is not reached.
    on_one_mount: bool,
}

enum Way {
    /// By open folders. `None` once closed, and while a call that was let go has them.
    Open { id: Option<Id>, folders: Option<Folders> },
    /// By asking. The folders on the way to the entry before, each with when it said it was one;
    /// and what those folders were listed as holding, if by that.
    Asked {
        id: Option<String>,
        lasts: Duration,
        seen: Vec<(PathBuf, Instant)>,
        listed: Option<Listed>,
    },
}

/// What a server's folders were listed as holding: those on the way to the entry before.
#[derive(Default)]
struct Listed {
    folders: Vec<Told>,
    /// How many entries right in the base were asked about.
    in_base: usize,
}

struct Told {
    folder: PathBuf,
    until: Instant,
    entries: HashMap<OsString, Info>,
}

/// A folder's own number: its device and inode.
type Id = (u64, u64);

impl Within {
    /// What is in `base`, whichever folder that is now, what is mounted in it included. Blocking.
    pub fn new(base: &Path, cancellable: &gio::Cancellable) -> io::Result<Self> {
        Self::begin(base, false, cancellable)
    }

    /// What is in `base`, to be deleted from there. Blocking.
    pub fn to_delete_in(base: &Path, cancellable: &gio::Cancellable) -> io::Result<Self> {
        Self::begin(base, true, cancellable)
    }

    /// What is around `path`, for deleting it and what is under it.
    pub fn around(path: &Path, cancellable: &gio::Cancellable) -> io::Result<Self> {
        Self::to_delete_in(path.parent().ok_or_else(nowhere)?, cancellable)
    }

    fn begin(base: &Path, on_one_mount: bool, cancellable: &gio::Cancellable) -> io::Result<Self> {
        let way = if gfile::file(base).is_native() {
            // A server mounted by the system, as sshfs and rclone do, may number its files anew
            // whenever it likes.
            let far = crate::mounts::is_far(base);
            let mut folders = Folders::of(base, None, on_one_mount);
            if !far {
                folders.hold_base().map_err(|error| gfile::in_gios_words(error, None))?;
            }
            Way::Open { id: folders.id, folders: Some(folders) }
        } else if crate::admin::is_admin(base) {
            let id = gfile::query(base, true, cancellable)?.file_id;
            Way::Asked { id, lasts: Duration::ZERO, seen: Vec::new(), listed: None }
        } else {
            Way::Asked { id: None, lasts: ANSWER_LASTS, seen: Vec::new(), listed: None }
        };
        Ok(Self { base: base.to_path_buf(), way, on_one_mount })
    }

    /// Goes by what a server lists in a folder once the first entry of it has its turn, instead
    /// of asking about each: a round trip a folder, not a file. For a deletion that is to know a
    /// thing for the one it was, and not whether anything has been written to it a moment ago.
    ///
    /// Not in an administrator's place, where an answer lasts no time at all.
    pub fn by_listings(mut self) -> Self {
        if let Way::Asked { lasts, listed, .. } = &mut self.way
            && !lasts.is_zero()
        {
            *listed = Some(Listed::default());
        }
        self
    }

    /// Closes what is open, the base too, until it is wanted again.
    pub fn close(&mut self) {
        if let Way::Open { folders, .. } = &mut self.way {
            *folders = None;
        }
    }

    /// Deletes `entry` — a file, a link as the link, or a folder with nothing in it — if what is
    /// there now `is_it`, looked at right before. If not, that stays, and [`is_another`] says so
    /// of the error.
    pub fn delete(
        &mut self,
        entry: &Path,
        is_it: impl FnOnce(&Info) -> bool + Send + 'static,
        cancellable: &gio::Cancellable,
    ) -> io::Result<()> {
        let is_top = entry.parent() == Some(&self.base);
        let another = Another((!is_top).then(|| entry.to_path_buf()));
        let Way::Open { .. } = self.way else {
            self.ask_the_way(entry, cancellable)?;
            if !is_it(&self.ask_about(entry, cancellable)?) {
                return Err(another.into());
            }
            return gfile::delete(entry, cancellable);
        };
        let whole = c_string(entry.as_os_str())?;
        self.in_its_folder(entry, cancellable, move |folder, name| {
            let there = look_at(folder, name)?;
            if !is_it(&there) {
                return Err(another.into());
            }
            unlink(folder, name, there.kind == Kind::Dir)?;
            if is_top {
                forget_metadata(&whole);
            }
            Ok(())
        })
    }

    /// What `entry` is now, looked at the way a deletion looks at it — but for the folders on the way,
    /// which nothing is asked about where that takes asking.
    pub fn look(&mut self, entry: &Path, cancellable: &gio::Cancellable) -> io::Result<Info> {
        let Way::Open { .. } = self.way else { return self.ask_about(entry, cancellable) };
        self.in_its_folder(entry, cancellable, look_at)
    }

    /// Gives `entry` the permissions `mode`; a link is refused.
    pub fn set_mode(
        &mut self,
        entry: &Path,
        mode: u32,
        cancellable: &gio::Cancellable,
    ) -> io::Result<()> {
        let Way::Open { .. } = self.way else {
            self.ask_the_way(entry, cancellable)?;
            return gfile::set_mode(entry, mode, cancellable);
        };
        self.in_its_folder(entry, cancellable, move |folder, name| {
            let flags = libc::AT_SYMLINK_NOFOLLOW;
            // SAFETY: an open folder and a name that ends in a zero, both alive for the call.
            done(unsafe { libc::fchmodat(folder.as_raw_fd(), name.as_ptr(), mode & 0o7777, flags) })
        })
    }

    /// Does `work` with the folder `entry` is in, opened, and its name there: aside, where the
    /// place is far away ([`gfile::reach`]).
    fn in_its_folder<T: Send + 'static>(
        &mut self,
        entry: &Path,
        cancellable: &gio::Cancellable,
        work: impl FnOnce(BorrowedFd, &CStr) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        if cancellable.is_cancelled() {
            return Err(gfile::let_go());
        }
        let (folder, name) = self.split(entry)?;
        // The caller names what it began with; which of the files under that it is, only this says.
        let below = (!folder.is_empty()).then(|| entry.strip_prefix(&self.base).unwrap_or(entry));
        let Way::Open { id, folders } = &mut self.way else { return Err(nowhere()) };
        let (base, id) = (&self.base, *id);
        let on_one_mount = self.on_one_mount;
        let mut open = folders.take().unwrap_or_else(|| Folders::of(base, id, on_one_mount));
        let far = crate::mounts::is_far_itself(entry);
        let (open, came) = gfile::reach(far, cancellable, move |until| {
            let came = open.go_to(&folder, until).and_then(|folder| {
                // The way may have taken a server minutes, and nobody waits for it by now: what
                // was not begun before the cancellation is not to be.
                if until.is_cancelled() { Err(gfile::let_go()) } else { work(folder, &name) }
            });
            Ok((open, came))
        })?;
        *folders = Some(open);
        came.map_err(|error| gfile::in_gios_words(error, below))
    }

    /// Sees that every folder from the base down to the one `entry` is in is a folder and no
    /// link: the way for want of open folders.
    fn ask_the_way(&mut self, entry: &Path, cancellable: &gio::Cancellable) -> io::Result<()> {
        let (below, _) = self.split(entry)?;
        let Way::Asked { id, lasts, seen, .. } = &mut self.way else { return Err(nowhere()) };
        if id.is_some() && *id != gfile::query(&self.base, true, cancellable)?.file_id {
            return Err(another_in_place_of(&self.base));
        }
        let mut folder = self.base.clone();
        for (depth, name) in below.iter().enumerate() {
            folder.push(name);
            if let Some((known, at)) = seen.get(depth)
                && *known == folder
                && at.elapsed() < *lasts
            {
                continue;
            }
            seen.truncate(depth);
            if gfile::query(&folder, false, cancellable)?.kind != Kind::Dir {
                return Err(another_in_place_of(&folder));
            }
            seen.push((folder.clone(), Instant::now()));
        }
        seen.truncate(below.len());
        Ok(())
    }

    /// What `entry` is now: by its folder's listing, where that is how it goes.
    fn ask_about(&mut self, entry: &Path, cancellable: &gio::Cancellable) -> io::Result<Info> {
        let (Some(folder), Some(name)) = (entry.parent(), entry.file_name()) else {
            return Err(nowhere());
        };
        let Way::Asked { listed: Some(listed), .. } = &mut self.way else {
            return gfile::query(entry, false, cancellable);
        };
        if folder == self.base {
            listed.in_base += 1;
            if listed.in_base <= ONE_BY_ONE {
                return gfile::query(entry, false, cancellable);
            }
        }
        let now = Instant::now();
        while let Some(last) = listed.folders.last()
            && (!folder.starts_with(&last.folder) || (folder == last.folder && last.until <= now))
        {
            listed.folders.pop();
        }
        if listed.folders.last().is_none_or(|last| last.folder != folder) {
            // One that cannot be listed says nothing of what is in it: each is asked about.
            let children = gfile::list_children(folder, cancellable).unwrap_or_default().entries;
            if cancellable.is_cancelled() {
                return Err(gfile::let_go());
            }
            listed.folders.push(Told {
                folder: folder.to_path_buf(),
                until: Instant::now() + LISTING_LASTS.max(now.elapsed() * 10),
                entries: children.into_iter().filter_map(|it| Some((it.name, it.info?))).collect(),
            });
        }
        match listed.folders.last().and_then(|told| told.entries.get(name)) {
            Some(info) => Ok(info.clone()),
            None => gfile::query(entry, false, cancellable),
        }
    }

    /// The names of the folders from the base down to `entry`, and its own.
    fn split(&self, entry: &Path) -> io::Result<(Vec<OsString>, CString)> {
        let below = entry.strip_prefix(&self.base).map_err(|_| nowhere())?;
        let mut names = below
            .components()
            .map(|part| match part {
                Component::Normal(name) => Ok(name.to_owned()),
                _ => Err(nowhere()),
            })
            .collect::<io::Result<Vec<OsString>>>()?;
        let name = c_string(&names.pop().ok_or_else(nowhere)?)?;
        Ok((names, name))
    }
}

/// Deletes `path` and everything under it, `remove_dir_all` style, in the order
/// [`gfile::contents_first`] gives — the whole tree read before anything goes, so that one that
/// cannot be read is left whole. What was not there then stays, and the folders it is in. `heard`
/// is told of every answer on the way. With another disk mounted in it, nothing of it goes.
pub fn delete_tree(
    path: &Path,
    cancellable: &gio::Cancellable,
    heard: impl Fn(),
) -> io::Result<()> {
    let go_on = || {
        heard();
        true
    };
    if let Some(disk) = crate::mounts::inside([path]).concat().first() {
        return Err(another_disk_at(disk));
    }
    let mut around = Within::around(path, cancellable)?.by_listings();
    for (entry, seen) in gfile::contents_first(path, None, cancellable, go_on)? {
        around.delete(&entry, is(seen), cancellable)?;
        heard();
    }
    Ok(())
}

/// What a deletion goes by as a rule: that it is the thing `seen` before, changed or not.
pub fn is(seen: Thing) -> impl FnOnce(&Info) -> bool + Send + 'static {
    move |now| now.is(&seen)
}

/// The folders open on the way down from the base.
struct Folders {
    base: PathBuf,
    id: Option<Id>,
    top: Option<OwnedFd>,
    /// The way to where it stands, by name from the base.
    names: Vec<OsString>,
    /// The folders at the end of that way, the last of them where it stands: the ones before
    /// them have been closed. None, and it stands nowhere below the base.
    held: VecDeque<OwnedFd>,
    on_one_mount: bool,
    /// The mount the base is on, once that is open and where the kernel says it (5.8).
    mount: Option<u64>,
}

impl Folders {
    fn of(base: &Path, id: Option<Id>, on_one_mount: bool) -> Self {
        Self {
            base: base.to_path_buf(),
            id,
            top: None,
            names: Vec::new(),
            held: VecDeque::new(),
            on_one_mount,
            mount: None,
        }
    }

    /// Opens the folder that `way` leads to from the base, going on from where it stands, and no
    /// further once it is called off.
    fn go_to(
        &mut self,
        way: &[OsString],
        cancellable: &gio::Cancellable,
    ) -> io::Result<BorrowedFd<'_>> {
        self.hold_base()?;
        let Some(top) = &self.top else { return Err(nowhere()) };
        let common = self.names.iter().zip(way).take_while(|(a, b)| a == b).count();
        while self.names.len() > common {
            self.names.pop();
            self.held.pop_back();
        }
        if self.held.is_empty() {
            self.names.clear();
        }
        for name in &way[self.names.len()..] {
            if cancellable.is_cancelled() {
                return Err(gfile::let_go());
            }
            let from = self.held.back().unwrap_or(top).as_raw_fd();
            let place = || self.base.join(self.names.iter().collect::<PathBuf>()).join(name);
            // A link is no folder to `O_NOFOLLOW`, whatever it leads to.
            let next =
                open(from, name, libc::O_NOFOLLOW).map_err(|error| match error.raw_os_error() {
                    Some(libc::ENOTDIR | libc::ELOOP) => another_in_place_of(&place()),
                    _ => error,
                })?;
            if self.on_one_mount && mount_of(&next)? != self.mount {
                return Err(another_disk_at(&place()));
            }
            self.names.push(name.clone());
            self.held.push_back(next);
            if self.held.len() > HELD_OPEN {
                self.held.pop_front();
            }
        }
        Ok(self.held.back().unwrap_or(top).as_fd())
    }

    /// Opens the base, unless it is open: the one noted, if one was.
    fn hold_base(&mut self) -> io::Result<()> {
        if self.top.is_none() {
            #[cfg(test)]
            crate::mounts::pretended::answers(&self.base);
            let base = open(libc::AT_FDCWD, self.base.as_os_str(), 0)?;
            let id = id_of(&base)?;
            if self.id.is_some_and(|noted| noted != id) {
                return Err(another_in_place_of(&self.base));
            }
            self.id = Some(id);
            if self.on_one_mount {
                self.mount = mount_of(&base)?;
            }
            self.top = Some(base);
        }
        Ok(())
    }
}

/// Opens the folder called `name` in `folder`, as a place to work in and no more: `O_PATH` asks
/// for no right to list it, as neither deleting in it nor going through it does.
fn open(folder: RawFd, name: &OsStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    let name = c_string(name)?;
    let flags = flags | libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC;
    // SAFETY: a name that ends in a zero, alive for the call; what comes back is a descriptor
    // nobody else has.
    unsafe {
        let opened = libc::openat(folder, name.as_ptr(), flags);
        done(opened)?;
        Ok(OwnedFd::from_raw_fd(opened))
    }
}

/// Deletes `name` in `folder`: a folder, once it is empty, only as a folder, and anything else only
/// as what is no folder. As `remove(3)` has it, which GIO calls, whichever of the two is there
/// goes.
fn unlink(folder: BorrowedFd, name: &CStr, is_folder: bool) -> io::Result<()> {
    let flags = if is_folder { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: an open folder and a name that ends in a zero, both alive for the call.
    done(unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), flags) })
}

/// What is at `path`, on a disk of this machine's, a link not followed: what [`gfile::query`] says
/// of it, for a tenth of the time. For what is asked of every file of a copy.
pub fn look_near(path: &Path) -> io::Result<Info> {
    // SAFETY: not a descriptor but the word for the folder the program is in, which the system's
    // calls take in the place of one, and which a full path has no need of.
    let nowhere = unsafe { BorrowedFd::borrow_raw(libc::AT_FDCWD) };
    look_at(nowhere, &c_string(path.as_os_str())?)
}

/// What a descriptor is of, whatever its name is by now.
pub fn look_held(held: BorrowedFd) -> io::Result<Info> {
    look(held, c"", libc::AT_EMPTY_PATH)
}

/// What `name` in `folder` is, a link not followed: what [`gfile::query`] says of it.
fn look_at(folder: BorrowedFd, name: &CStr) -> io::Result<Info> {
    look(folder, name, libc::AT_SYMLINK_NOFOLLOW)
}

fn look(folder: BorrowedFd, name: &CStr, flags: libc::c_int) -> io::Result<Info> {
    let stat = statx(folder, name, flags, libc::STATX_BASIC_STATS | BTIME)?;
    let mode = u32::from(stat.stx_mode);
    let kind = match mode & libc::S_IFMT {
        libc::S_IFREG => Kind::File,
        libc::S_IFDIR => Kind::Dir,
        libc::S_IFLNK => Kind::Symlink,
        _ => Kind::Other,
    };
    let moment = |at: libc::statx_timestamp| Modified {
        // As GIO hands on a time before 1970.
        seconds: at.tv_sec as u64,
        nanos: at.tv_nsec,
    };
    let device = libc::makedev(stat.stx_dev_major, stat.stx_dev_minor);
    Ok(Info {
        kind,
        size: stat.stx_size,
        symlink_target: if kind == Kind::Symlink { Some(link_at(folder, name)?) } else { None },
        mode: Some(mode),
        owner: Some((stat.stx_uid, stat.stx_gid)),
        fs_id: Some(format!("l{device}")),
        file_id: Some(format!("l{device}:{}", stat.stx_ino)),
        modified: Some(moment(stat.stx_mtime)),
        created: (stat.stx_mask & BTIME != 0).then(|| moment(stat.stx_btime)),
        names: Some(stat.stx_nlink),
        placed: None,
    })
}

const BTIME: libc::c_uint = libc::STATX_BTIME;

/// Which of the system's mounts an open folder is on: a number that a folder mounted a second time
/// (`mount --bind`) has of its own, where its device is the same. `None` from a kernel before 5.8.
fn mount_of(folder: &OwnedFd) -> io::Result<Option<u64>> {
    let stat = statx(folder.as_fd(), c"", libc::AT_EMPTY_PATH, libc::STATX_MNT_ID)?;
    Ok((stat.stx_mask & libc::STATX_MNT_ID != 0).then_some(stat.stx_mnt_id))
}

fn statx(
    folder: BorrowedFd,
    name: &CStr,
    flags: libc::c_int,
    wanted: libc::c_uint,
) -> io::Result<libc::statx> {
    // SAFETY: zeroes are a `statx` as good as any; an open folder and a name that ends in a zero,
    // both alive for the call.
    unsafe {
        let mut stat: libc::statx = std::mem::zeroed();
        done(libc::statx(folder.as_raw_fd(), name.as_ptr(), flags, wanted, &mut stat))?;
        Ok(stat)
    }
}

/// What the link `name` in `folder` holds.
fn link_at(folder: BorrowedFd, name: &CStr) -> io::Result<PathBuf> {
    // As much as a link may hold.
    let mut text = vec![0_u8; libc::PATH_MAX as usize];
    // SAFETY: an open folder, a name that ends in a zero and room for as many bytes as is said.
    let length = unsafe {
        libc::readlinkat(folder.as_raw_fd(), name.as_ptr(), text.as_mut_ptr().cast(), text.len())
    };
    let length = usize::try_from(length).map_err(|_| io::Error::last_os_error())?;
    text.truncate(length);
    Ok(OsString::from_vec(text).into())
}

/// Has gvfs forget what it keeps of the file or the folder that was at `path` — its icon, its
/// place in a view — as `g_file_delete` does: a file made there later would have it otherwise.
/// What was under a folder goes with the folder's.
fn forget_metadata(path: &CStr) {
    use gio::ffi;
    // SAFETY: the default `GVfs` lives as long as the program, and its class begins with
    // `GVfsClass` as every subclass's does; a path that ends in a zero, alive for the call. GIO
    // makes the same call from whatever thread deletes.
    unsafe {
        let vfs = ffi::g_vfs_get_default();
        let class = (*vfs.cast::<glib::gobject_ffi::GTypeInstance>()).g_class;
        if let Some(removed) = (*class.cast::<ffi::GVfsClass>()).local_file_removed {
            removed(vfs, path.as_ptr());
        }
    }
}

fn id_of(folder: &OwnedFd) -> io::Result<Id> {
    // SAFETY: zeroes are a `stat` as good as any, and the descriptor is open.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        done(libc::fstat(folder.as_raw_fd(), &mut stat))?;
        Ok((stat.st_dev, stat.st_ino))
    }
}

/// What a system call answered: `-1` is an error.
fn done(answer: libc::c_int) -> io::Result<()> {
    if answer < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn c_string(text: &OsStr) -> io::Result<CString> {
    CString::new(text.as_bytes()).map_err(io::Error::from)
}

/// A path with no way to it from the base by names alone.
fn nowhere() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}

/// That what is at a place is not what was to be deleted there: at this one, or, of the top of the
/// tree, which the caller names, at none.
#[derive(Debug)]
struct Another(Option<PathBuf>);

impl std::fmt::Display for Another {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&match &self.0 {
            Some(path) => tr!(
                "Something else is in the place of \"{}\" now, and it was not touched",
                crate::utils::format_path_for_display(path)
            ),
            None => tr!("Something else is in its place now, and it was not touched"),
        })
    }
}

impl std::error::Error for Another {}

impl From<Another> for io::Error {
    fn from(another: Another) -> Self {
        io::Error::other(another)
    }
}

/// What there is to say of a thing the user picked, once something else is in its place.
pub fn another_here() -> io::Error {
    Another(None).into()
}

/// Whether the error of a deletion is that something else is there now: left as it is.
pub fn is_another(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Another>())
}

/// What there is to say of a place inside a folder, once another disk or a server is mounted there.
pub fn another_disk_at(folder: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::CrossesDevices,
        tr!(
            "Another disk or a server is connected at \"{}\", and what is on it was not touched",
            crate::utils::format_path_for_display(folder)
        ),
    )
}

fn another_in_place_of(folder: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotADirectory,
        tr!(
            "The folder \"{}\" has been replaced by something else meanwhile; what is in its place was not touched",
            crate::utils::format_path_for_display(folder)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfile::never;
    use std::os::unix::fs::{PermissionsExt, symlink};

    /// `base/tree/inner/file`, and beside the base `outside/inner/file`, which is nobody's to
    /// touch.
    struct Trees {
        tmp: tempfile::TempDir,
    }

    impl Trees {
        fn new() -> Self {
            let tmp = tempfile::TempDir::new().unwrap();
            for folder in ["base/tree/inner", "outside/inner"] {
                let folder = tmp.path().join(folder);
                std::fs::create_dir_all(&folder).unwrap();
                std::fs::write(folder.join("file"), "data").unwrap();
                std::fs::write(folder.join("other"), "data").unwrap();
            }
            Self { tmp }
        }

        fn at(&self, path: &str) -> PathBuf {
            self.tmp.path().join(path)
        }

        /// Puts a link to `to` in the place of `folder`.
        fn replace(&self, folder: &str, to: &str) {
            let folder = self.at(folder);
            std::fs::rename(&folder, self.at("taken away")).unwrap();
            symlink(self.at(to), &folder).unwrap();
        }

        fn outside_is_whole(&self) -> bool {
            ["file", "other"].iter().all(|name| self.at("outside/inner").join(name).exists())
        }

        /// The base's own, going by open folders, and going by asking as on a server and as in an
        /// administrator's place.
        fn each_way(&self) -> Vec<(&'static str, Within)> {
            let base = self.at("base");
            let asked = |lasts| {
                let id = gfile::query(&base, true, &never()).unwrap().file_id;
                Within {
                    base: base.clone(),
                    way: Way::Asked { id, lasts, seen: Vec::new(), listed: None },
                    on_one_mount: true,
                }
            };
            vec![
                ("open", Within::to_delete_in(&base, &never()).unwrap()),
                ("asked each time", asked(Duration::ZERO)),
            ]
        }
    }

    /// For a test that is about the way to a thing and not about the thing.
    fn anything(_: &Info) -> bool {
        true
    }

    #[test]
    fn a_link_in_a_folders_place_leads_no_deletion_out_of_the_tree() {
        // The folder the file is in, and one above it: there what is behind the link is a folder.
        for (replaced, to) in
            [("base/tree/inner", "outside/inner"), ("base/tree", "outside"), ("base", "outside")]
        {
            for way in 0..2 {
                let trees = Trees::new();
                if replaced == "base" {
                    std::fs::rename(trees.at("outside/inner"), trees.at("outside/x")).unwrap();
                    std::fs::create_dir_all(trees.at("outside/tree")).unwrap();
                    std::fs::rename(trees.at("outside/x"), trees.at("outside/tree/inner")).unwrap();
                }
                let (name, mut within) = trees.each_way().swap_remove(way);
                trees.replace(replaced, to);
                within.close();

                let error = within
                    .delete(&trees.at("base/tree/inner/file"), anything, &never())
                    .unwrap_err();

                assert_eq!(error.kind(), io::ErrorKind::NotADirectory, "{name}, {replaced}");
                let kept = if replaced == "base" { "outside/tree/inner" } else { "outside/inner" };
                assert!(trees.at(kept).join("file").exists(), "{name}, {replaced}");
            }
        }
    }

    /// Replaced after something in it has been deleted: an open folder is the one it was, and
    /// what is asked is asked again.
    #[test]
    fn a_link_put_there_halfway_leads_nowhere_either() {
        for way in 0..2 {
            let trees = Trees::new();
            let (name, mut within) = trees.each_way().swap_remove(way);
            within.delete(&trees.at("base/tree/inner/file"), anything, &never()).unwrap();
            trees.replace("base/tree/inner", "outside/inner");

            let deleted = within.delete(&trees.at("base/tree/inner/other"), anything, &never());

            assert!(trees.outside_is_whole(), "{name}");
            assert_eq!(deleted.is_ok(), name == "open", "{name}");
            assert_eq!(trees.at("taken away/other").exists(), name != "open", "{name}");
        }
    }

    /// What it began in is what it goes on in, and no number is asked about.
    #[test]
    fn the_folder_the_tree_is_in_is_held_from_the_beginning() {
        let trees = Trees::new();
        let mut within = Within::to_delete_in(&trees.at("base"), &never()).unwrap();
        trees.replace("base", "outside");
        std::fs::create_dir(trees.at("outside/tree")).unwrap();
        std::fs::write(trees.at("outside/tree/file"), "data").unwrap();
        std::fs::write(trees.at("taken away/tree/file"), "data").unwrap();

        within.delete(&trees.at("base/tree/file"), anything, &never()).unwrap();

        assert!(trees.at("outside/tree/file").exists());
        assert!(!trees.at("taken away/tree/file").exists());
    }

    #[test]
    fn permissions_are_given_to_nothing_out_of_the_tree() {
        for way in 0..2 {
            let trees = Trees::new();
            let (name, mut within) = trees.each_way().swap_remove(way);
            let mode = |path: &str| {
                std::fs::metadata(trees.at(path)).unwrap().permissions().mode() & 0o7777
            };
            within.set_mode(&trees.at("base/tree/inner/file"), 0o600, &never()).unwrap();
            assert_eq!(mode("base/tree/inner/file"), 0o600, "{name}");

            // Through a link in the tree, and by one that is in it.
            let before = mode("outside/inner/other");
            symlink(trees.at("outside/inner/other"), trees.at("base/tree/link")).unwrap();
            trees.replace("base/tree/inner", "outside/inner");
            within.close();
            for entry in ["base/tree/inner/other", "base/tree/link"] {
                let given = within.set_mode(&trees.at(entry), 0o606, &never());
                assert!(given.is_err(), "{name}, {entry}");
            }
            assert_eq!(mode("outside/inner/other"), before, "{name}");
        }
    }

    /// The link itself in the entry's place is what is deleted, and a folder reached by a link is
    /// as good a base as any.
    #[test]
    fn a_link_goes_as_a_link_and_the_base_may_be_reached_by_one() {
        let trees = Trees::new();
        symlink(trees.at("base"), trees.at("way in")).unwrap();
        symlink(trees.at("outside"), trees.at("base/tree/link")).unwrap();
        let mut within = Within::to_delete_in(&trees.at("way in"), &never()).unwrap();

        within.delete(&trees.at("way in/tree/link"), anything, &never()).unwrap();
        assert!(trees.outside_is_whole() && !trees.at("base/tree/link").is_symlink());

        // Which file it is about is said of one deep inside: the caller names only the top.
        for (entry, said) in [("tree", ""), ("tree/inner", "tree/inner: ")] {
            let held =
                within.delete(&trees.at("way in").join(entry), anything, &never()).unwrap_err();
            assert_eq!(held.kind(), io::ErrorKind::DirectoryNotEmpty);
            assert_eq!(held.to_string(), format!("{said}Directory not empty"));
            assert_eq!(gfile::gio_code(&held), Some(gio::IOErrorEnum::NotEmpty));
        }
        for out in ["", "way in", "way in/../outside/inner/file", "outside/inner/file"] {
            assert!(within.delete(&trees.at(out), anything, &never()).is_err(), "{out:?}");
        }
        assert!(trees.outside_is_whole());
    }

    /// What is looked at right before a deletion is told as GIO tells it of the same thing when
    /// the question about it comes up: said otherwise, nothing would ever be deleted.
    #[test]
    fn a_thing_looked_at_in_its_folder_is_what_gio_says_it_is() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("file"), "data").unwrap();
        std::fs::create_dir(tmp.path().join("folder")).unwrap();
        symlink("folder", tmp.path().join("link")).unwrap();
        symlink("nowhere/\u{44f}", tmp.path().join("broken")).unwrap();
        let socket = std::os::unix::net::UnixListener::bind(tmp.path().join("socket")).unwrap();
        let old = std::time::UNIX_EPOCH - Duration::from_millis(1500);
        std::fs::File::open(tmp.path().join("file")).unwrap().set_modified(old).unwrap();

        let folder = open(libc::AT_FDCWD, tmp.path().as_os_str(), 0).unwrap();
        for name in ["file", "folder", "link", "broken", "socket"] {
            let seen = look_at(folder.as_fd(), &c_string(OsStr::new(name)).unwrap()).unwrap();
            let said = gfile::query(&tmp.path().join(name), false, &never()).unwrap();
            assert_eq!(seen, Info { placed: None, ..said }, "{name}");
            assert!(seen.created.is_some(), "this disk does not keep when a thing was made");
        }
        drop(socket);
    }

    /// The ways a deletion goes: by open folders, by a question about each entry, and by what a
    /// server lists.
    fn ways_to_delete_in(base: &Path) -> [(&'static str, Within); 3] {
        let asked = |listed| Within {
            base: base.to_path_buf(),
            way: Way::Asked { id: None, lasts: ANSWER_LASTS, seen: Vec::new(), listed },
            on_one_mount: true,
        };
        [
            ("open", Within::to_delete_in(base, &never()).unwrap()),
            ("asked", asked(None)),
            ("listed", asked(Some(Listed::default()))),
        ]
    }

    /// Between the look at a tree and the turn of a thing in it minutes may pass. What is put in
    /// its place meanwhile stays, whichever kind it is of, and what is only written to goes.
    #[test]
    fn what_has_come_in_the_place_of_a_thing_is_not_deleted_for_it() {
        for way in 0..3 {
            let tmp = tempfile::TempDir::new().unwrap();
            let tree = tmp.path().join("tree");
            for folder in ["emptied", "swapped"] {
                std::fs::create_dir_all(tree.join(folder)).unwrap();
            }
            for file in ["as it was", "log", "saved anew", "a folder now"] {
                std::fs::write(tree.join(file), "data").unwrap();
            }
            symlink("log", tree.join("link")).unwrap();
            let entries = gfile::contents_first(&tree, None, &never(), || true).unwrap();
            // Longer than the clock of a disk takes to tick.
            std::thread::sleep(Duration::from_millis(20));

            std::fs::write(tree.join("log"), "data and more").unwrap();
            std::fs::remove_dir(tree.join("emptied")).unwrap();
            std::fs::write(tree.join("emptied"), "somebody's").unwrap();
            std::fs::remove_dir(tree.join("swapped")).unwrap();
            std::fs::create_dir(tree.join("swapped")).unwrap();
            std::fs::write(tree.join("new"), "data").unwrap();
            std::fs::rename(tree.join("new"), tree.join("saved anew")).unwrap();
            std::fs::remove_file(tree.join("a folder now")).unwrap();
            std::fs::create_dir(tree.join("a folder now")).unwrap();
            std::fs::remove_file(tree.join("link")).unwrap();
            symlink("new", tree.join("link")).unwrap();

            let (name, mut within) = ways_to_delete_in(tmp.path()).into_iter().nth(way).unwrap();
            let mut stayed = Vec::new();
            for (entry, seen) in entries {
                let Err(error) = within.delete(&entry, is(seen), &never()) else { continue };
                assert!(is_another(&error) || entry == tree, "{name}, {entry:?}: {error}");
                stayed.push(entry);
            }
            let expected = ["a folder now", "emptied", "link", "saved anew", "swapped", ""];
            assert_eq!(stayed, expected.map(|it| tree.join(it).components().collect::<PathBuf>()));
            assert!(stayed.iter().all(|entry| entry.symlink_metadata().is_ok()), "{name}");
            assert!(!tree.join("log").exists() && !tree.join("as it was").exists(), "{name}");
        }
    }

    /// A server is asked once a folder and not once a file, but for things picked in a folder that
    /// may hold any number of others.
    #[test]
    fn a_server_is_asked_about_a_folder_and_not_about_each_file_in_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let asked = |files: usize| {
            let tree = tmp.path().join("tree");
            std::fs::create_dir_all(tree.join("inner")).unwrap();
            for n in 0..files {
                std::fs::write(tree.join(format!("{n}")), "").unwrap();
                std::fs::write(tree.join(format!("inner/{n}")), "").unwrap();
            }
            let entries = gfile::contents_first(&tree, None, &never(), || true).unwrap();
            let [_, _, (_, mut within)] = ways_to_delete_in(tmp.path());
            let delete = |(entry, seen): (PathBuf, Thing)| {
                within.delete(&entry, is(seen), &never()).unwrap();
            };
            let (asked, ()) = gfile::asked::by(|| entries.into_iter().for_each(delete));
            assert!(!tree.exists());
            asked
        };
        assert_eq!(asked(5), asked(50));

        let picked: Vec<PathBuf> =
            (0..ONE_BY_ONE + 20).map(|n| tmp.path().join(n.to_string())).collect();
        for path in &picked {
            std::fs::write(path, "").unwrap();
        }
        let [_, _, (_, mut within)] = ways_to_delete_in(tmp.path());
        let (asked, ()) = gfile::asked::by(|| {
            picked.iter().for_each(|path| within.delete(path, anything, &never()).unwrap())
        });
        assert_eq!(asked, ONE_BY_ONE + 1);
    }

    /// Called off while the server says nothing, the way down ends where it is: the server back,
    /// the file was deleted all the same, a minute after "Cancel".
    #[test]
    fn what_was_called_off_on_the_way_is_not_deleted_once_the_server_is_back() {
        let trees = Trees::new();
        let file = trees.at("base/tree/inner/file");
        let mut within = Within::around(&file, &never()).unwrap();
        // Closed, so that the folder is opened again, which is what is waited for.
        within.close();
        let silent = crate::mounts::pretended::silent_at(&trees.at("base"));
        let until = gio::Cancellable::new();
        let user = until.clone();
        let cancels = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            user.cancel();
        });
        assert!(gfile::is_cancelled(&within.delete(&file, anything, &until).unwrap_err()));
        cancels.join().unwrap();

        // The thread that was let go goes on now, unseen: there is nothing of it to wait for.
        drop(silent);
        std::thread::sleep(Duration::from_millis(300));
        assert!(file.exists(), "deleted after it was called off");
    }

    /// With no folder for each level open, nor a call for each on the stack.
    #[test]
    fn a_tree_of_any_depth_goes() {
        use crate::utils::deep;
        let tmp = tempfile::TempDir::new().unwrap();
        let top = deep::tree(tmp.path());
        let doomed = top.clone();
        deep::on_a_small_stack(move || delete_tree(&doomed, &never(), || {})).unwrap();
        assert!(!top.exists());
    }
}
