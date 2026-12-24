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
//! The folder the tree is in — the panel's own — may be reached through links, and is. It is held
//! open from the beginning; where it cannot be, it is noted which one it is, by its number, and
//! it is to be that one still. The number alone would not do for every disk: FAT gives a folder
//! another once the kernel has let go of it.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use gio::prelude::*;
use tr::tr;

use crate::gfile::{self, Kind};

/// How long a server's word that a folder is a folder is taken for true.
const ANSWER_LASTS: Duration = Duration::from_secs(1);

/// How many folders are held open at most on the way down. In a tree deeper than that the way
/// is gone down again now and then: a process has about a thousand descriptors for everything.
const HELD_OPEN: usize = 32;

/// The entries of one folder and all that is under them, to be worked on one by one.
pub struct Within {
    base: PathBuf,
    way: Way,
}

enum Way {
    /// By open folders. `None` once closed, and while a call that was let go has them.
    Open { id: Option<Id>, folders: Option<Folders> },
    /// By asking. The folders on the way to the entry before, each with when it said it was one.
    Asked { id: Option<String>, lasts: Duration, seen: Vec<(PathBuf, Instant)> },
}

/// A folder's own number: its device and inode.
type Id = (u64, u64);

impl Within {
    /// What is in `base`, whichever folder that is now. Blocking.
    pub fn new(base: &Path, cancellable: &gio::Cancellable) -> io::Result<Self> {
        let way = if gfile::file(base).is_native() {
            // A server mounted by the system, as sshfs and rclone do, may number its files anew
            // whenever it likes.
            let far = crate::mounts::is_far(base);
            let mut folders = Folders::of(base, None);
            if !far {
                folders.hold_base().map_err(|error| gfile::in_gios_words(error, None))?;
            }
            Way::Open { id: folders.id, folders: Some(folders) }
        } else if crate::admin::is_admin(base) {
            let id = gfile::query(base, true, cancellable)?.file_id;
            Way::Asked { id, lasts: Duration::ZERO, seen: Vec::new() }
        } else {
            Way::Asked { id: None, lasts: ANSWER_LASTS, seen: Vec::new() }
        };
        Ok(Self { base: base.to_path_buf(), way })
    }

    /// What is around `path`, for work on it and on what is under it.
    pub fn around(path: &Path, cancellable: &gio::Cancellable) -> io::Result<Self> {
        Self::new(path.parent().ok_or_else(nowhere)?, cancellable)
    }

    /// Closes what is open, the base too, until it is wanted again.
    pub fn close(&mut self) {
        if let Way::Open { folders, .. } = &mut self.way {
            *folders = None;
        }
    }

    /// Deletes `entry`: a file, a link as the link, or a folder with nothing in it.
    pub fn delete(&mut self, entry: &Path, cancellable: &gio::Cancellable) -> io::Result<()> {
        let is_top = entry.parent() == Some(&self.base);
        let Way::Open { .. } = self.way else {
            self.ask_the_way(entry, cancellable)?;
            return gfile::delete(entry, cancellable);
        };
        let whole = c_string(entry.as_os_str())?;
        self.in_its_folder(entry, cancellable, move |folder, name| {
            unlink(folder, name)?;
            if is_top {
                forget_metadata(&whole);
            }
            Ok(())
        })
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
    fn in_its_folder(
        &mut self,
        entry: &Path,
        cancellable: &gio::Cancellable,
        work: impl FnOnce(BorrowedFd, &CStr) -> io::Result<()> + Send + 'static,
    ) -> io::Result<()> {
        if cancellable.is_cancelled() {
            return Err(gfile::let_go());
        }
        let (folder, name) = self.split(entry)?;
        // The caller names what it began with; which of the files under that it is, only this says.
        let below = (!folder.is_empty()).then(|| entry.strip_prefix(&self.base).unwrap_or(entry));
        let Way::Open { id, folders } = &mut self.way else { return Err(nowhere()) };
        let (base, id) = (&self.base, *id);
        let mut open = folders.take().unwrap_or_else(|| Folders::of(base, id));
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
        let Way::Asked { id, lasts, seen } = &mut self.way else { return Err(nowhere()) };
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
/// cannot be read is left whole. `heard` is told of every answer on the way.
pub fn delete_tree(
    path: &Path,
    cancellable: &gio::Cancellable,
    heard: impl Fn(),
) -> io::Result<()> {
    let go_on = || {
        heard();
        true
    };
    let mut around = Within::around(path, cancellable)?;
    for entry in gfile::contents_first(path, None, cancellable, go_on)? {
        around.delete(&entry, cancellable)?;
        heard();
    }
    Ok(())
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
}

impl Folders {
    fn of(base: &Path, id: Option<Id>) -> Self {
        Self { base: base.to_path_buf(), id, top: None, names: Vec::new(), held: VecDeque::new() }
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
            // A link is no folder to `O_NOFOLLOW`, whatever it leads to.
            let next =
                open(from, name, libc::O_NOFOLLOW).map_err(|error| match error.raw_os_error() {
                    Some(libc::ENOTDIR | libc::ELOOP) => {
                        let above: PathBuf = self.names.iter().collect();
                        another_in_place_of(&self.base.join(above).join(name))
                    }
                    _ => error,
                })?;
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

/// Deletes `name` in `folder`, a folder too once it is empty: as `remove(3)` does, which is what
/// GIO calls.
fn unlink(folder: BorrowedFd, name: &CStr) -> io::Result<()> {
    // SAFETY: an open folder and a name that ends in a zero, both alive for the call.
    let unlink = |flags| done(unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), flags) });
    match unlink(0) {
        Err(error) if error.raw_os_error() == Some(libc::EISDIR) => unlink(libc::AT_REMOVEDIR),
        result => result,
    }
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
                Within { base: base.clone(), way: Way::Asked { id, lasts, seen: Vec::new() } }
            };
            vec![
                ("open", Within::new(&base, &never()).unwrap()),
                ("asked each time", asked(Duration::ZERO)),
            ]
        }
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

                let error = within.delete(&trees.at("base/tree/inner/file"), &never()).unwrap_err();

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
            within.delete(&trees.at("base/tree/inner/file"), &never()).unwrap();
            trees.replace("base/tree/inner", "outside/inner");

            let deleted = within.delete(&trees.at("base/tree/inner/other"), &never());

            assert!(trees.outside_is_whole(), "{name}");
            assert_eq!(deleted.is_ok(), name == "open", "{name}");
            assert_eq!(trees.at("taken away/other").exists(), name != "open", "{name}");
        }
    }

    /// What it began in is what it goes on in, and no number is asked about.
    #[test]
    fn the_folder_the_tree_is_in_is_held_from_the_beginning() {
        let trees = Trees::new();
        let mut within = Within::new(&trees.at("base"), &never()).unwrap();
        trees.replace("base", "outside");
        std::fs::create_dir(trees.at("outside/tree")).unwrap();
        std::fs::write(trees.at("outside/tree/file"), "data").unwrap();
        std::fs::write(trees.at("taken away/tree/file"), "data").unwrap();

        within.delete(&trees.at("base/tree/file"), &never()).unwrap();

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
        let mut within = Within::new(&trees.at("way in"), &never()).unwrap();

        within.delete(&trees.at("way in/tree/link"), &never()).unwrap();
        assert!(trees.outside_is_whole() && !trees.at("base/tree/link").is_symlink());

        // Which file it is about is said of one deep inside: the caller names only the top.
        for (entry, said) in [("tree", ""), ("tree/inner", "tree/inner: ")] {
            let held = within.delete(&trees.at("way in").join(entry), &never()).unwrap_err();
            assert_eq!(held.kind(), io::ErrorKind::DirectoryNotEmpty);
            assert_eq!(held.to_string(), format!("{said}Directory not empty"));
            assert_eq!(gfile::gio_code(&held), Some(gio::IOErrorEnum::NotEmpty));
        }
        for out in ["", "way in", "way in/../outside/inner/file", "outside/inner/file"] {
            assert!(within.delete(&trees.at(out), &never()).is_err(), "{out:?}");
        }
        assert!(trees.outside_is_whole());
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
        assert!(gfile::is_cancelled(&within.delete(&file, &until).unwrap_err()));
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
