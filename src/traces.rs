// SPDX-License-Identifier: GPL-3.0-or-later

//! How a copy left each thing it made, for telling that thing later from whatever else has come
//! to its place.
//!
//! A copy may last for hours, and what it has done by its end is gone by after that: a move deletes
//! the originals of what has been copied, a copy given up clears away what it had written, and the
//! journal keeps what the copy was like for undoing it. By the path alone each of them took for the
//! copy's own whatever stood there by then. The original went though its copy had been deleted
//! meanwhile; a file of somebody else's that had taken the name of a half-written one went for
//! that one; and what another program had put into the new folder was deleted with it by Ctrl+Z.
//!
//! **On this machine's disks** each thing is looked at once it is done with, one call of the
//! system's ([`within::look_near`]), and is that thing for as long as nothing has been written to it
//! ([`Info::is_unchanged`]). That what stands at its place then is the very file that was written is
//! told by its number, the file being held on to ([`Data`]).
//!
//! **On a server** a look at each would be one round trip more a file, and there is nothing to hold
//! on to. So a file is known there by how much of it was sent. Not by its date: there are places
//! that say they have set one and show another a moment later — a mount of rclone's, for what is
//! behind it — and every copy made there would pass for somebody else's.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::gfile::{self, Info, Kind, Thing};
use crate::within::{self, Within};

/// How one thing was left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trace {
    /// As it was seen in its place, on a disk of this machine's.
    Seen(Thing),
    /// As it was sent to a server: a file of so many bytes, a link leading there, a folder.
    File(u64),
    Link(PathBuf),
    Folder,
}

impl Trace {
    /// How a folder or a link just made at `place` was left, `sent` being what it is on a server.
    /// `None` where it is gone already.
    pub fn at(place: &Path, sent: Trace) -> Option<Self> {
        if gfile::is_far_itself(place) {
            return Some(sent);
        }
        let there = within::look_near(place).ok()?;
        let kind = if sent == Trace::Folder { Kind::Dir } else { Kind::Symlink };
        (there.kind == kind).then(|| Trace::Seen(there.thing()))
    }

    /// Whether what is there `now` is what was left.
    pub fn is(&self, now: &Info) -> bool {
        match self {
            Trace::Seen(thing) => now.is_unchanged(thing),
            Trace::File(size) => now.kind == Kind::File && now.size == *size,
            Trace::Link(target) => {
                now.kind == Kind::Symlink && now.symlink_target.as_ref() == Some(target)
            }
            Trace::Folder => now.kind == Kind::Dir,
        }
    }
}

/// How a copy left everything it made or wrote over, by the places.
#[derive(Debug, Default)]
pub struct Traces(HashMap<PathBuf, Trace>);

impl Traces {
    pub fn note(&mut self, place: &Path, trace: Trace) {
        self.0.insert(place.to_path_buf(), trace);
    }

    pub fn of(&self, place: &Path) -> Option<&Trace> {
        self.0.get(place)
    }

    /// Whether what is at `place` `now` is what the copy left there.
    pub fn left(&self, place: &Path, now: &Info) -> bool {
        self.of(place).is_some_and(|trace| trace.is(now))
    }

    /// Whether what the copy left at `place`, on a disk of this machine's, is there still.
    pub fn still_at(&self, place: &Path) -> bool {
        within::look_near(place).is_ok_and(|now| self.left(place, &now))
    }

    /// Everything at `path` and under it, as if a copy had just left it so.
    #[cfg(test)]
    pub fn of_all_at(path: &Path) -> Self {
        let mut traces = Self::default();
        let mut stack = vec![path.to_path_buf()];
        while let Some(path) = stack.pop() {
            let there = within::look_near(&path).unwrap();
            if there.kind == Kind::Dir {
                stack.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
            }
            traces.note(&path, Trace::Seen(there.thing()));
        }
        traces
    }
}

/// Whether what was copied into a folder is there still, asked of one thing after another: before
/// the original of each goes.
///
/// On a server each folder is listed for all that is in it, as for a deletion
/// ([`Within::by_listings`]): a look at each file would be a round trip more for every one.
pub struct Copies<'a> {
    traces: &'a Traces,
    /// `None`, where the folder copied into is there no more.
    around: Option<Within>,
    until: &'a gio::Cancellable,
}

impl<'a> Copies<'a> {
    pub fn in_folder(
        folder: &Path,
        traces: &'a Traces,
        until: &'a gio::Cancellable,
    ) -> io::Result<Self> {
        let around = match Within::new(folder, until) {
            // By their numbers a listing of Google Drive's calls them, and a copy by titles.
            Ok(around) if crate::remote::names_by_id(folder) => Some(around),
            Ok(around) => Some(around.by_listings()),
            Err(error) if is_absence(&error) => None,
            Err(error) => return Err(error),
        };
        Ok(Self { traces, around, until })
    }

    /// Whether what the copy left at `place` is there.
    pub fn has(&mut self, place: &Path) -> io::Result<bool> {
        let Some(around) = &mut self.around else { return Ok(false) };
        match around.look(place, self.until) {
            Ok(now) => Ok(self.traces.left(place, &now)),
            Err(error) if is_absence(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

/// Whether the error of a look is that nothing is there, or no folder that it could be in.
fn is_absence(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// The file a copy is writing, by which it is known whatever name it has by now.
#[derive(Debug, Default)]
pub struct Data {
    /// A file of this machine's is held on to: not open, which would put off what is done as it is
    /// closed. For as long as it is held, its number is nobody else's.
    held: Option<(OwnedFd, Option<String>)>,
    /// How much of it was taken, and how much it was given: more, while a block is on its way.
    taken: u64,
    given: u64,
}

impl Data {
    /// Of the file being written at `path`, `fd` being the descriptor under its stream, if any.
    pub fn of(path: &Path, fd: Option<RawFd>) -> Self {
        let held = fd.filter(|_| !gfile::is_far_itself(path)).and_then(|fd| {
            let itself = format!("/proc/self/fd/{fd}");
            let mut held = std::fs::OpenOptions::new();
            let held = held.read(true).custom_flags(libc::O_PATH).open(itself).ok()?;
            let number = within::look_held(held.as_fd()).ok()?.file_id;
            Some((held.into(), number))
        });
        Self { held, ..Self::default() }
    }

    /// So many bytes are about to be given to it.
    pub fn giving(&mut self, bytes: usize) {
        self.given = self.taken + bytes as u64;
    }

    /// All it was given has been taken.
    pub fn took(&mut self) {
        self.taken = self.given;
    }

    /// How the file is left at `place`, whole; `None` where something else is there, or nothing.
    pub fn left_at(&self, place: &Path) -> Option<Trace> {
        if self.held.is_none() {
            return Some(Trace::File(self.taken));
        }
        let there = within::look_near(place).ok()?;
        (self.is_it())(&there).then(|| Trace::Seen(there.thing()))
    }

    /// What tells whether something is this file, whole or not. Good for as long as this is
    /// held on to.
    pub fn is_it(&self) -> impl FnOnce(&Info) -> bool + Send + 'static {
        let number = self.held.as_ref().map(|(_, number)| number.clone());
        let sizes = self.taken..=self.given;
        move |now| match number {
            Some(number) => now.file_id == number,
            None => now.kind == Kind::File && sizes.contains(&now.size),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn a_file_is_told_from_another_of_the_same_size_and_date() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (path, moved) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::write(&path, b"data").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let data = Data::of(&path, Some(file.as_raw_fd()));
        assert!(data.held.is_some());
        let trace = data.left_at(&path).unwrap();
        assert!(trace.is(&within::look_near(&path).unwrap()));

        // Renamed away while it was being written, and another put in its place.
        std::fs::rename(&path, &moved).unwrap();
        assert_eq!(data.left_at(&path), None);
        std::fs::write(&path, b"data").unwrap();
        let date = file.metadata().unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(date).unwrap();
        assert_eq!(data.left_at(&path), None);
        assert_eq!(data.left_at(&moved), Some(trace));

        // A link to it is not it.
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        assert_eq!(data.left_at(&path), None);
    }

    /// Of a file on a server only how much of it was sent is known: all of what was taken, and
    /// of the block that was not answered for, as much as may be.
    #[test]
    fn a_file_on_a_server_is_known_by_how_much_was_sent() {
        let tmp = tempfile::TempDir::new().unwrap();
        let _far = crate::mounts::pretended::mounted_at(tmp.path());
        let path = tmp.path().join("a");
        std::fs::write(&path, b"").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let mut data = Data::of(&path, Some(file.as_raw_fd()));
        let holding = |size: usize| {
            std::fs::write(&path, vec![0; size]).unwrap();
            within::look_near(&path).unwrap()
        };

        data.giving(5);
        data.took();
        data.giving(3);
        for (size, is_it) in [(4, false), (5, true), (7, true), (8, true), (9, false)] {
            assert_eq!((data.is_it())(&holding(size)), is_it, "{size}");
        }
        data.took();
        assert_eq!(data.left_at(&path), Some(Trace::File(8)));
        assert!(Trace::File(8).is(&holding(8)) && !Trace::File(8).is(&holding(0)));
    }

    #[test]
    fn a_folder_or_a_link_in_the_place_of_the_one_made_is_another() {
        let tmp = tempfile::TempDir::new().unwrap();
        let place = tmp.path().join("a");
        let another_folder = || {
            let _ = std::fs::remove_dir(&place);
            // The clock of a disk goes by a few thousandths of a second.
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::create_dir(&place).unwrap();
            within::look_near(&place).unwrap()
        };
        another_folder();
        let made = Trace::at(&place, Trace::Folder).unwrap();
        std::fs::write(place.join("in it"), b"x").unwrap();
        assert!(made.is(&within::look_near(&place).unwrap()), "filled, it is the same folder");
        std::fs::remove_file(place.join("in it")).unwrap();
        let another = another_folder();
        assert!(another.created.is_none() || !made.is(&another));

        std::fs::remove_dir(&place).unwrap();
        assert_eq!(Trace::at(&place, Trace::Folder), None);
        std::os::unix::fs::symlink("there", &place).unwrap();
        assert_eq!(Trace::at(&place, Trace::Folder), None);
        let sent = Trace::Link("there".into());
        let link = within::look_near(&place).unwrap();
        assert!(Trace::at(&place, sent.clone()).unwrap().is(&link) && sent.is(&link));
        assert!(!Trace::Link("elsewhere".into()).is(&link) && !Trace::Folder.is(&link));
    }
}
