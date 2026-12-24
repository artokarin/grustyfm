// SPDX-License-Identifier: GPL-3.0-or-later

//! File operations that run in the background — a copy, a move, the MD5 pass after a
//! copy, a deletion into the wastebasket or past it, links made, an undo of any of these — and
//! the queue they take turns in.
//!
//! An operation is started where it always was (the F5 and F6 dialogs, a drop, an undo)
//! and handed here instead of to a modal window: [`begin`] puts it in the queue, the queue
//! starts it when its disks are free, and whoever began it calls [`end`] from its
//! completion. The windows show the list ([`crate::app`]'s operations button) and are told
//! of every change through [`subscribe`].
//!
//! **Each operation has a thread of its own**, not one of the shared pool: a paused copy
//! holds its thread for as long as the user likes, and several of them on the pool would
//! leave no thread for reading a folder. The pool's sizing assumed a modal progress window,
//! which let one operation run at a time.
//!
//! **The queue goes by disks.** Two copies onto one USB stick or one spinning disk take
//! longer side by side than one after the other, and a copy to another disk has no reason
//! to wait. So an operation names the disks it reads and writes ([`Footprint`]), worked out
//! off the main thread, and starts once none of them is busy — or wanted by one queued
//! before it, or a later one would overtake it. A move that only renames writes no data
//! and takes no turn. What counts as one disk is the whole device behind a filesystem
//! ([`disk_of`]): two partitions of one stick share its head.
//!
//! Everything here lives on the main thread: the registry is a `thread_local!`, as the
//! histories are, and it is the application's, not a window's — `activate` may build a
//! second window, and the queue has to be one.

use gio::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use tr::tr;

use crate::progress_dialog::{
    MultiFileProgressReporter, OperationOutcome, RateMeter, format_rate_line, format_time_left,
    wait_line,
};

pub type Id = u64;

/// How often the running operations are looked at: their speed, the views, the dock.
const TICK: Duration = Duration::from_millis(100);

/// The dock is told no more often than this: each update is a D-Bus signal to the shell.
const DOCK_EVERY: Duration = Duration::from_millis(500);

/// The path of the dock's progress on the session bus: any path will do, the dock goes by
/// the application named in the signal.
const LAUNCHER_ENTRY_PATH: &str = "/io/github/artokarin/GrustyFM/LauncherEntry";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Copy,
    Move,
    /// Into the wastebasket: F8, and a copy or a putting back undone.
    Trash,
    /// Past the wastebasket: Shift+F8, the wastebasket emptied, a copy on a server undone,
    /// links or a new folder.
    Delete,
    /// Putting back from the wastebasket: the menu's, and F8 undone.
    Restore,
    /// Links made.
    Link,
    /// F2 undone: one entry, so its row counts nothing.
    Rename,
}

impl Kind {
    /// Whether it carries data, counted by the byte and with a window of its own: a copy or a
    /// move. The rest go by the entry, and their row in the list is all of them.
    pub fn carries_data(self) -> bool {
        matches!(self, Kind::Copy | Kind::Move)
    }
}

/// A disk operations take turns on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Disk {
    /// A block device, the whole disk: `major:minor`, as sysfs writes it.
    Device(String),
    /// A filesystem with no block device found for it: a gvfs mount (one per server or
    /// phone), tmpfs, a btrfs subvolume. Its `id::filesystem`.
    Filesystem(String),
}

/// What an operation reads and writes, for the queue. Asked about off the main thread —
/// on a server every question is a round trip — and once a folder of sources
/// ([`standing_for`]): 5000 files from a server were 5000 questions, and 5000 more for a
/// move, with the operation saying meanwhile that its disk was busy.
pub enum Footprint {
    /// Reads the sources, writes into the destination.
    Copy { sources: Vec<PathBuf>, destination: PathBuf },
    /// Each source and the folder it goes into — one for all, but for the undoing of a
    /// move, which takes each back where it came from. The same as a copy, unless every
    /// source is on its folder's filesystem and no folder is merged into one there: then
    /// it only renames, and takes no turn.
    Move { moves: Vec<(PathBuf, PathBuf)>, merges: bool },
    /// What writes no data takes no turn, as a move that only renames: a deletion, into the
    /// wastebasket or not, a putting back from it, links.
    NoData,
}

impl Footprint {
    fn disks(&self, cancellable: &gio::Cancellable) -> Vec<Disk> {
        let mounts = crate::mounts::all(&crate::mounts::table());
        let paths: Vec<&Path> = match self {
            Footprint::Copy { sources, destination } => sources
                .iter()
                .map(|source| standing_for(source, &mounts))
                .chain(std::iter::once(destination.as_path()))
                .collect(),
            Footprint::Move { moves, merges } => {
                if Self::only_renames(moves, *merges, &mounts, cancellable) {
                    return Vec::new();
                }
                moves
                    .iter()
                    .flat_map(|(source, folder)| [standing_for(source, &mounts), folder.as_path()])
                    .collect()
            }
            Footprint::NoData => return Vec::new(),
        };
        let mut asked = HashSet::new();
        let mut disks = Vec::new();
        for path in paths {
            if asked.insert(path)
                && let Some(disk) = disk_of(path, cancellable)
                && !disks.contains(&disk)
            {
                disks.push(disk);
            }
        }
        disks
    }

    /// Whether a move writes no data: every source is on its folder's filesystem, and no
    /// folder is merged into — a merge copies even there. Asked once a folder of sources
    /// and a folder they go to.
    fn only_renames(
        moves: &[(PathBuf, PathBuf)],
        merges: bool,
        mounts: &HashSet<PathBuf>,
        cancellable: &gio::Cancellable,
    ) -> bool {
        if merges {
            return false;
        }
        let pairs: HashSet<(&Path, &Path)> = moves
            .iter()
            .map(|(source, folder)| (standing_for(source, mounts), folder.as_path()))
            .collect();
        pairs
            .into_iter()
            .all(|(source, folder)| crate::gfile::same_filesystem(source, folder, cancellable))
    }
}

/// What a source's disk is asked about: its folder, which answers once for everything in
/// it — but the source itself where that may be a filesystem of its own: a mount point, or
/// what stands at the top of one, as each server does in gvfs's FUSE mount, which is no
/// mount of the table's.
fn standing_for<'a>(source: &'a Path, mounts: &HashSet<PathBuf>) -> &'a Path {
    match source.parent() {
        Some(folder) if !mounts.contains(source) && !mounts.contains(folder) => folder,
        _ => source,
    }
}

/// The disk `path` is on; `None` where it cannot be asked — such an operation waits for
/// nothing.
pub fn disk_of(path: &Path, cancellable: &gio::Cancellable) -> Option<Disk> {
    let fs_id = crate::gfile::query(path, false, cancellable).ok()?.fs_id?;
    Some(disk_for(&fs_id, Path::new("/sys/dev/block")))
}

/// The disk behind a filesystem's `id::filesystem`. GIO writes a local one as `l` and the
/// device number; sysfs then says which disk that device is part of.
fn disk_for(fs_id: &str, sysfs: &Path) -> Disk {
    if let Some(dev) = fs_id.strip_prefix('l').and_then(|number| number.parse::<u64>().ok()) {
        let (major, minor) = split_dev(dev);
        if let Some(whole) = whole_disk(sysfs, &format!("{major}:{minor}"), 0) {
            return Disk::Device(whole);
        }
    }
    Disk::Filesystem(fs_id.to_string())
}

/// A device number's major and minor, as glibc's `gnu_dev_major` and `gnu_dev_minor`
/// split it.
fn split_dev(dev: u64) -> (u64, u64) {
    let major = ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0000_0fff);
    let minor = ((dev >> 12) & 0xffff_ff00) | (dev & 0x0000_00ff);
    (major, minor)
}

/// The whole disk a block device is part of, by its `major:minor`: a partition leads to
/// its disk, a device-mapper or md device standing on one device alone — an encrypted
/// partition, a logical volume on one disk — to what is under it. `None` for a number
/// sysfs does not know: tmpfs, a btrfs subvolume.
fn whole_disk(sysfs: &Path, device: &str, depth: u32) -> Option<String> {
    let dir = std::fs::canonicalize(sysfs.join(device)).ok()?;
    if depth < 4
        && let Ok(entries) = std::fs::read_dir(dir.join("slaves"))
    {
        let under: Vec<_> = entries.flatten().collect();
        if let [only] = under.as_slice()
            && let Ok(number) = std::fs::read_to_string(only.path().join("dev"))
        {
            return whole_disk(sysfs, number.trim(), depth + 1);
        }
    }
    if dir.join("partition").exists() {
        return std::fs::read_to_string(dir.parent()?.join("dev"))
            .ok()
            .map(|number| number.trim().to_string());
    }
    Some(device.to_string())
}

/// Where an operation stands, for [`startable`].
#[derive(Debug, Clone, Copy)]
pub enum Place<'a> {
    Running(Option<&'a [Disk]>),
    /// `disks` is `None` until they have been worked out.
    Waiting {
        disks: Option<&'a [Disk]>,
        start_now: bool,
    },
    Ended,
}

/// Which of the waiting operations may start, by their positions. In the order they were
/// queued: one starts when none of its disks is taken by a running one or by a waiting
/// one before it — otherwise a later operation would overtake an earlier one on the same
/// disk. "Start now" starts it whatever is busy; one whose disks are not known yet waits
/// for them.
pub fn startable(places: &[Place]) -> Vec<usize> {
    let mut taken: HashSet<&Disk> = places
        .iter()
        .filter_map(|place| match place {
            Place::Running(disks) => *disks,
            _ => None,
        })
        .flatten()
        .collect();
    let mut start = Vec::new();
    for (position, place) in places.iter().enumerate() {
        let Place::Waiting { disks, start_now } = place else { continue };
        match disks {
            Some(disks) => {
                if *start_now || disks.iter().all(|disk| !taken.contains(disk)) {
                    start.push(position);
                }
                taken.extend(disks.iter());
            }
            None if *start_now => start.push(position),
            None => {}
        }
    }
    start
}

/// Where an operation is.
#[derive(Debug, Clone)]
pub enum State {
    Waiting,
    Running { since: Instant },
    Ended(OperationOutcome),
}

type Starter = Box<dyn FnOnce(Id, MultiFileProgressReporter)>;

/// One operation, from the queue to its end.
pub struct Operation {
    pub id: Id,
    pub kind: Kind,
    /// "Copying "ubuntu.iso"", "Moving 12 items".
    pub title: String,
    /// The counters the engine writes and the views read; cancelling and pausing too.
    pub progress: MultiFileProgressReporter,
    disks: RefCell<Option<Vec<Disk>>>,
    state: RefCell<State>,
    start_now: Cell<bool>,
    starter: RefCell<Option<Starter>>,
    /// The speed, sampled by the registry's tick; begun afresh after a pause, and when the
    /// MD5 pass after a copy begins.
    meter: RefCell<RateMeter>,
    /// Whether the meter's samples are of the MD5 pass: what tells the tick it has begun.
    metering_checksums: Cell<bool>,
    /// The detailed window, while it is open: "Details" brings it forward rather than
    /// opening a second.
    pub window: RefCell<Option<glib::WeakRef<gtk::Window>>>,
}

impl Operation {
    pub fn state(&self) -> State {
        self.state.borrow().clone()
    }

    pub fn is_unfinished(&self) -> bool {
        !matches!(*self.state.borrow(), State::Ended(_))
    }

    pub fn is_waiting(&self) -> bool {
        matches!(*self.state.borrow(), State::Waiting)
    }

    pub fn is_paused(&self) -> bool {
        self.progress.pause.is_paused()
    }

    /// Whether it waits for an answer: whether to go on without what it could not read.
    pub fn is_asking(&self) -> bool {
        self.is_unfinished() && self.progress.questions.is_waiting()
    }

    pub fn set_paused(&self, paused: bool) {
        self.progress.pause.set_paused(paused);
    }

    /// Stops it. A waiting operation is started with the cancellation already in it, so it
    /// ends through the very path a running one does — whoever began it gets the answer,
    /// and nothing it holds (an undo's turn, say) is left taken.
    pub fn cancel(&self) {
        self.progress.cancel();
        if self.is_waiting() {
            self.start_now();
        }
    }

    /// Starts a waiting operation whatever is busy.
    pub fn start_now(&self) {
        self.start_now.set(true);
        schedule();
    }

    /// How much is done and how much there is, in the operation's own measure: bytes for a
    /// copy or a move, entries for the rest — a deletion's time goes by the entry, not the
    /// byte: a file of gigabytes goes as fast as one of a few bytes.
    fn units(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let progress = &self.progress;
        if !self.kind.carries_data() {
            return (progress.files_done.load(Relaxed), progress.file_count.load(Relaxed));
        }
        // The MD5 pass after a copy reads both copies again, and takes as long as the
        // copy did: the bar goes again, by what it has read. It stood at the end.
        if progress.is_in_checksum_phase() {
            (progress.checksum_done.load(Relaxed), progress.checksum_total.load(Relaxed))
        } else {
            (progress.get_copied(), progress.total_bytes.load(Relaxed))
        }
    }

    /// How much is done, once the size is known.
    pub fn fraction(&self) -> Option<f64> {
        if !self.progress.total_known.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let (done, total) = self.units();
        Some(if total > 0 { (done as f64 / total as f64).min(1.0) } else { 1.0 })
    }

    /// What is still to come, for the speed line.
    fn remaining(&self) -> u64 {
        let (done, total) = self.units();
        total.saturating_sub(done)
    }

    /// The speed line as it stands: a call the copy has been sitting in, or the speed and
    /// the time left. Empty while there is nothing worth saying.
    pub fn rate_line(&self) -> String {
        let waiting = self
            .progress
            .waiting
            .lock()
            .ok()
            .and_then(|slot| *slot)
            .and_then(|(wait, since)| wait_line(wait, since.elapsed()));
        let remaining = self.remaining();
        waiting
            .or_else(|| {
                let rate = self.meter.borrow().bytes_per_second().filter(|_| remaining > 0)?;
                if self.kind.carries_data() {
                    Some(format_rate_line(rate, remaining))
                } else {
                    // Entries a second say nothing worth reading; the time left does.
                    format_time_left(rate, remaining)
                }
            })
            .unwrap_or_default()
    }

    /// What a queued operation says it is waiting for: its disks to be worked out — on a
    /// server, a question a folder — and then for them to be free. It said the disk was
    /// busy all along, with nothing on it.
    pub fn waiting_line(&self) -> String {
        if self.disks.borrow().is_none() {
            tr!("Preparing...")
        } else {
            tr!("Waiting: the disk is busy")
        }
    }

    /// The line under the operation's bar, and whether it says something went wrong.
    pub fn status_line(&self) -> (String, bool) {
        match self.state() {
            State::Waiting => (self.waiting_line(), false),
            State::Ended(OperationOutcome::Failed(message)) => (message, true),
            State::Ended(OperationOutcome::Cancelled) => (tr!("Cancelled"), false),
            State::Ended(OperationOutcome::Completed) => (tr!("Done"), false),
            State::Running { .. } if self.progress.is_cancelled() => (tr!("Cancelling..."), false),
            State::Running { .. } if self.is_asking() => (tr!("Waiting for your answer"), false),
            State::Running { .. } if self.is_paused() => (tr!("Paused"), false),
            State::Running { .. } if self.progress.is_in_checksum_phase() => {
                (self.checksum_line(), false)
            }
            State::Running { .. } if self.fraction().is_none() => (tr!("Preparing..."), false),
            State::Running { .. } => {
                let (done, total) = self.units();
                let amount = match self.kind {
                    Kind::Copy | Kind::Move => tr!(
                        "{} of {}",
                        crate::utils::format_file_size(done),
                        crate::utils::format_file_size(total)
                    ),
                    Kind::Trash => tr!("{} of {} in the wastebasket", done, total),
                    Kind::Delete => tr!("Deleted {} of {}", done, total),
                    Kind::Restore => tr!("Restored {} of {}", done, total),
                    Kind::Link => tr!("Made {} of {}", done, total),
                    Kind::Rename => tr!("Renaming..."),
                };
                let rate = self.rate_line();
                if rate.is_empty() {
                    (amount, false)
                } else {
                    (format!("{amount} · {rate}"), false)
                }
            }
        }
    }

    /// The MD5 pass's line: how much of both copies it has read, and the time left once
    /// there is something to go on — "Verifying checksums: 1.2 GB of 120 GB · About 6
    /// minutes left".
    pub fn checksum_line(&self) -> String {
        let (done, total) = self.units();
        let amount = tr!(
            "Verifying checksums: {} of {}",
            crate::utils::format_file_size(done),
            crate::utils::format_file_size(total)
        );
        let remaining = total.saturating_sub(done);
        let left = self
            .meter
            .borrow()
            .bytes_per_second()
            .filter(|_| remaining > 0)
            .and_then(|rate| format_time_left(rate, remaining));
        match left {
            Some(left) => format!("{amount} · {left}"),
            None => amount,
        }
    }

    fn tick(&self, now: Instant) {
        let State::Running { since } = *self.state.borrow() else { return };
        let mut meter = self.meter.borrow_mut();
        // The pass after a copy counts from nothing again: the copy's samples would show a
        // speed that fell to none.
        let checksums = self.progress.is_in_checksum_phase();
        if self.metering_checksums.replace(checksums) != checksums {
            *meter = RateMeter::default();
        }
        if self.is_paused() || self.is_asking() {
            // Begun afresh on resuming: samples spanning the pause would show a speed that
            // falls for three seconds after the copy is back at pace.
            *meter = RateMeter::default();
        } else {
            meter.record(now.duration_since(since), self.units().0);
        }
    }
}

/// What a window hears of the operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// One came or went, or changed state: the list is to be built again.
    Changed,
    /// Ten times a second while any runs: the figures.
    Tick,
}

/// Hears of every change; answers whether it still wants to — a window's listener says
/// no once its window has gone.
type Listener = Rc<dyn Fn(Event) -> bool>;

#[derive(Default)]
struct Registry {
    operations: Vec<Rc<Operation>>,
    next_id: Id,
    listeners: Vec<Listener>,
    ticking: bool,
    /// The cookie of the inhibition of sleep and logging out, while anything is unfinished.
    inhibit: Option<u32>,
    /// What the dock was last told, and when.
    dock: Option<(Instant, Option<u32>)>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

/// Queues an operation. `footprint` says what it will read and write, and `starter` starts
/// it — on a thread of its own — once its turn comes, with its id and its counters; its
/// completion, on the main thread, calls [`end`].
pub fn begin(
    kind: Kind,
    title: String,
    footprint: Footprint,
    starter: impl FnOnce(Id, MultiFileProgressReporter) + 'static,
) -> Rc<Operation> {
    let operation = REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        registry.next_id += 1;
        let operation = Rc::new(Operation {
            id: registry.next_id,
            kind,
            title,
            progress: MultiFileProgressReporter::new(),
            disks: RefCell::new(None),
            state: RefCell::new(State::Waiting),
            start_now: Cell::new(false),
            starter: RefCell::new(Some(Box::new(starter))),
            meter: RefCell::new(RateMeter::default()),
            metering_checksums: Cell::new(false),
            window: RefCell::new(None),
        });
        registry.operations.push(operation.clone());
        operation
    });
    // The windows look for its questions (`app/skip_question.rs`).
    operation.progress.questions.listen();

    let weak = Rc::downgrade(&operation);
    let cancellable = operation.progress.cancellable.clone();
    glib::spawn_future_local(async move {
        let disks =
            gio::spawn_blocking(move || footprint.disks(&cancellable)).await.unwrap_or_default();
        if let Some(operation) = weak.upgrade() {
            tracing::debug!(id = operation.id, ?disks, "An operation's disks");
            *operation.disks.borrow_mut() = Some(disks);
            schedule();
        }
    });

    sync_unfinished();
    announce(Event::Changed);
    operation
}

/// Records how operation `id` ended: called by whoever began it, from its completion. A
/// completed or cancelled one leaves the list — the panels and a toast say the rest — and
/// a failed one stays in it, saying why, until it is dismissed.
pub fn end(id: Id, outcome: OperationOutcome) {
    let ended = REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        let position = registry.operations.iter().position(|operation| operation.id == id)?;
        let failed = matches!(outcome, OperationOutcome::Failed(_));
        *registry.operations[position].state.borrow_mut() = State::Ended(outcome.clone());
        let operation = registry.operations[position].clone();
        if !failed {
            registry.operations.remove(position);
        }
        Some(operation)
    });
    if let Some(operation) = ended {
        notify_if_unseen(&operation, &outcome);
    }
    schedule();
    sync_unfinished();
    announce(Event::Changed);
}

/// A desktop notification of how an operation ended, when no window of the application
/// is in front to show it — the user went on to something else while it ran. Its click
/// brings the window back with the list open (`app.show-operations`). A cancellation is
/// the user's own doing, and says nothing.
fn notify_if_unseen(operation: &Operation, outcome: &OperationOutcome) {
    let (title, body) = match (operation.kind, outcome) {
        (_, OperationOutcome::Cancelled) => return,
        (Kind::Copy, OperationOutcome::Completed) => {
            (tr!("Copying is done"), operation.title.clone())
        }
        (Kind::Move, OperationOutcome::Completed) => {
            (tr!("Moving is done"), operation.title.clone())
        }
        (Kind::Trash, OperationOutcome::Completed) => {
            (tr!("Moving to the wastebasket is done"), operation.title.clone())
        }
        (Kind::Delete, OperationOutcome::Completed) => {
            (tr!("Deleting is done"), operation.title.clone())
        }
        (Kind::Restore, OperationOutcome::Completed) => {
            (tr!("Restoring is done"), operation.title.clone())
        }
        (Kind::Link, OperationOutcome::Completed) => {
            (tr!("Making links is done"), operation.title.clone())
        }
        (Kind::Rename, OperationOutcome::Completed) => {
            (tr!("Renaming is done"), operation.title.clone())
        }
        (Kind::Copy, OperationOutcome::Failed(message)) => (tr!("Copying failed"), message.clone()),
        (Kind::Move, OperationOutcome::Failed(message)) => (tr!("Moving failed"), message.clone()),
        (Kind::Trash, OperationOutcome::Failed(message)) => {
            (tr!("Moving to the wastebasket failed"), message.clone())
        }
        (Kind::Delete, OperationOutcome::Failed(message)) => {
            (tr!("Deleting failed"), message.clone())
        }
        (Kind::Restore, OperationOutcome::Failed(message)) => {
            (tr!("Restoring failed"), message.clone())
        }
        (Kind::Link, OperationOutcome::Failed(message)) => {
            (tr!("Making links failed"), message.clone())
        }
        (Kind::Rename, OperationOutcome::Failed(message)) => {
            (tr!("Renaming failed"), message.clone())
        }
    };
    notify(&format!("operation-{}", operation.id), &title, &body);
}

/// The same of an operation that waits for an answer: until it has one, nothing goes on.
pub fn notify_of_question(operation: &Operation, about: &str) {
    let title = match operation.kind {
        Kind::Move => tr!("Moving waits for your answer"),
        _ => tr!("Copying waits for your answer"),
    };
    notify(&question_notification(operation.id), &title, about);
}

/// Takes that back: it has been answered.
pub fn withdraw_question(operation: Id) {
    if let Some(application) = gio::Application::default() {
        application.withdraw_notification(&question_notification(operation));
    }
}

fn question_notification(operation: Id) -> String {
    format!("operation-{operation}-question")
}

fn notify(id: &str, title: &str, body: &str) {
    let Some(application) = gio::Application::default().and_downcast::<gtk::Application>() else {
        return;
    };
    if application.windows().iter().any(|window| window.is_active()) {
        return;
    }
    let notification = gio::Notification::new(title);
    notification.set_body(Some(body));
    notification.set_default_action("app.show-operations");
    application.send_notification(Some(id), &notification);
}

/// Takes a failed operation off the list.
pub fn dismiss(id: Id) {
    REGISTRY.with(|registry| {
        registry
            .borrow_mut()
            .operations
            .retain(|operation| operation.id != id || operation.is_unfinished());
    });
    announce(Event::Changed);
}

/// Every operation in the list, in the order they were begun.
pub fn all() -> Vec<Rc<Operation>> {
    REGISTRY.with(|registry| registry.borrow().operations.clone())
}

/// How many are waiting or running.
pub fn unfinished() -> usize {
    all().iter().filter(|operation| operation.is_unfinished()).count()
}

/// The operations that failed, kept in the list with their reasons until taken off.
pub fn failed() -> Vec<Id> {
    all()
        .iter()
        .filter(|operation| {
            matches!(*operation.state.borrow(), State::Ended(OperationOutcome::Failed(_)))
        })
        .map(|operation| operation.id)
        .collect()
}

/// Stops everything: what closing the last window does when told to.
pub fn cancel_all() {
    for operation in all() {
        if operation.is_unfinished() {
            operation.cancel();
        }
    }
}

/// `listener` hears of every change from now on, until it answers `false`.
pub fn subscribe(listener: impl Fn(Event) -> bool + 'static) {
    REGISTRY.with(|registry| registry.borrow_mut().listeners.push(Rc::new(listener)));
}

/// Starts what may start. The starters run outside the registry's borrow: they may well
/// come back to it.
fn schedule() {
    let starting: Vec<(Id, Starter, MultiFileProgressReporter)> = REGISTRY.with(|registry| {
        let registry = registry.borrow();
        let disks: Vec<_> =
            registry.operations.iter().map(|operation| operation.disks.borrow().clone()).collect();
        let places: Vec<Place> = registry
            .operations
            .iter()
            .zip(&disks)
            .map(|(operation, disks)| match *operation.state.borrow() {
                State::Running { .. } => Place::Running(disks.as_deref()),
                State::Waiting => {
                    Place::Waiting { disks: disks.as_deref(), start_now: operation.start_now.get() }
                }
                State::Ended(_) => Place::Ended,
            })
            .collect();
        startable(&places)
            .into_iter()
            .filter_map(|position| {
                let operation = &registry.operations[position];
                let starter = operation.starter.borrow_mut().take()?;
                *operation.state.borrow_mut() = State::Running { since: Instant::now() };
                Some((operation.id, starter, operation.progress.clone()))
            })
            .collect()
    });
    if starting.is_empty() {
        return;
    }
    for (id, starter, progress) in starting {
        tracing::debug!(id, "An operation starts");
        starter(id, progress);
    }
    announce(Event::Changed);
}

/// Tells every listener, and forgets those that have gone.
fn announce(event: Event) {
    let listeners: Vec<Listener> = REGISTRY.with(|registry| registry.borrow().listeners.clone());
    let gone: Vec<Listener> = listeners.into_iter().filter(|listener| !listener(event)).collect();
    if !gone.is_empty() {
        REGISTRY.with(|registry| {
            registry
                .borrow_mut()
                .listeners
                .retain(|listener| !gone.iter().any(|gone| Rc::ptr_eq(gone, listener)));
        });
    }
}

/// Starts and stops what goes with anything being unfinished: the tick, and the
/// inhibition of sleep and of logging out — a laptop that suspended mid-copy left half a
/// file on a stick, and GNOME asks before logging out over an inhibition.
fn sync_unfinished() {
    let busy = unfinished() > 0;
    let application = gio::Application::default().and_downcast::<gtk::Application>();
    REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        if busy && !registry.ticking {
            registry.ticking = true;
            glib::timeout_add_local(TICK, tick);
        }
        match (busy, registry.inhibit, &application) {
            (true, None, Some(application)) => {
                let cookie = application.inhibit(
                    application.active_window().as_ref(),
                    gtk::ApplicationInhibitFlags::SUSPEND | gtk::ApplicationInhibitFlags::LOGOUT,
                    // One for every operation unfinished, whatever each is: a move held it as
                    // much as a copy, and was said to be copying.
                    Some(&tr!("File operations are under way")),
                );
                // Zero is no inhibition: nothing on the bus takes one (a bare session).
                registry.inhibit = (cookie != 0).then_some(cookie);
            }
            (false, Some(cookie), Some(application)) => {
                application.uninhibit(cookie);
                registry.inhibit = None;
            }
            _ => {}
        }
    });
}

fn tick() -> glib::ControlFlow {
    let now = Instant::now();
    let operations = all();
    for operation in &operations {
        operation.tick(now);
    }
    let running = operations.iter().any(|operation| operation.is_unfinished());
    tell_the_dock(now);
    if !running {
        REGISTRY.with(|registry| registry.borrow_mut().ticking = false);
        return glib::ControlFlow::Break;
    }
    announce(Event::Tick);
    glib::ControlFlow::Continue
}

/// How far the unfinished operations are, together. `None` while there is nothing to show.
pub fn overall_fraction() -> Option<f64> {
    let parts: Vec<(Kind, Option<(u64, u64)>)> = all()
        .iter()
        .filter(|operation| operation.is_unfinished())
        .map(|operation| (operation.kind, operation.fraction().map(|_| operation.units())))
        .collect();
    combined(&parts)
}

/// [`overall_fraction`] of the unfinished operations' kinds and, where their size is known,
/// what is done of it: bytes done of bytes to do while anything is copied or moved — a
/// deletion's entries are no measure beside them — and entries done of entries to do while
/// only deletions are.
fn combined(parts: &[(Kind, Option<(u64, u64)>)]) -> Option<f64> {
    if parts.is_empty() {
        return None;
    }
    let carrying = parts.iter().any(|(kind, _)| kind.carries_data());
    let (mut done, mut total) = (0u64, 0u64);
    for (kind, units) in parts {
        if let (true, Some((part_done, part_total))) = (kind.carries_data() == carrying, units) {
            total += part_total;
            done += (*part_done).min(*part_total);
        }
    }
    Some(if total > 0 { done as f64 / total as f64 } else { 0.0 })
}

/// The progress on the application's icon in the dock: Unity's LauncherEntry signal,
/// which Ubuntu Dock and Dash to Dock listen for from anyone on the session bus. Only a
/// change is sent, and not more often than [`DOCK_EVERY`]; the dock finds the icon by the
/// desktop file named after the application's id.
fn tell_the_dock(now: Instant) {
    let shown = overall_fraction().map(|fraction| (fraction * 100.0).round() as u32);
    let due = REGISTRY.with(|registry| match registry.borrow().dock {
        Some((at, last)) => {
            last != shown && (shown.is_none() || now.duration_since(at) >= DOCK_EVERY)
        }
        None => shown.is_some(),
    });
    if !due {
        return;
    }
    REGISTRY.with(|registry| registry.borrow_mut().dock = Some((now, shown)));
    // Not once the application has left the bus. At exit GApplication runs what is still
    // pending after it has unregistered, the last tick among them, and asking for the
    // connection then is a GLib-CRITICAL — one run in four of "Stop and Close" on Wayland.
    let Some(application) =
        gio::Application::default().filter(|application| application.is_registered())
    else {
        return;
    };
    let Some(connection) = application.dbus_connection() else {
        return;
    };
    if let Err(error) = connection.emit_signal(
        None,
        LAUNCHER_ENTRY_PATH,
        "com.canonical.Unity.LauncherEntry",
        "Update",
        Some(&launcher_entry_update(shown)),
    ) {
        tracing::debug!(%error, "The dock could not be told");
    }
}

/// The parameters of LauncherEntry's `Update`, `(sa{sv})`: the desktop file's URI and the
/// progress, `shown` in per cent or `None` to take it down. Built element by element: a
/// tuple of a string and a `Variant` would box the dictionary into a `v`, which the dock
/// (GJS's `deep_unpack`) leaves unopened and reads no property from.
fn launcher_entry_update(shown: Option<u32>) -> glib::Variant {
    let properties = glib::VariantDict::new(None);
    properties.insert("progress", f64::from(shown.unwrap_or(0)) / 100.0);
    properties.insert("progress-visible", shown.is_some());
    let uri = format!("application://{}.desktop", crate::APP_ID);
    glib::Variant::tuple_from_iter([uri.to_variant(), properties.end()])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str) -> Disk {
        Disk::Device(name.to_string())
    }

    fn waiting(disks: &[Disk]) -> Place<'_> {
        Place::Waiting { disks: Some(disks), start_now: false }
    }

    /// The dock reads the dictionary only when it is the tuple's second element itself; a
    /// tuple of a string and a `Variant` made it `(sv)`, and no progress ever showed.
    #[test]
    fn the_dock_is_sent_a_dictionary_not_a_boxed_one() {
        let update = launcher_entry_update(Some(42));
        assert_eq!(update.type_().as_str(), "(sa{sv})");
        let (uri, properties): (String, glib::VariantDict) = update.get().unwrap();
        assert_eq!(uri, format!("application://{}.desktop", crate::APP_ID));
        assert_eq!(properties.lookup::<f64>("progress").unwrap(), Some(0.42));
        assert_eq!(properties.lookup::<bool>("progress-visible").unwrap(), Some(true));
        let taken_down = glib::VariantDict::new(Some(&launcher_entry_update(None).child_value(1)));
        assert_eq!(taken_down.lookup::<bool>("progress-visible").unwrap(), Some(false));
        let old = (uri, glib::VariantDict::new(None).end()).to_variant();
        assert_eq!(old.type_().as_str(), "(sv)", "the way it went wrong");
    }

    #[test]
    fn operations_on_other_disks_start_together() {
        let (a, b) = ([device("8:0")], [device("259:0")]);
        assert_eq!(startable(&[waiting(&a), waiting(&b)]), vec![0, 1]);
    }

    #[test]
    fn an_operation_waits_for_a_disk_another_is_using() {
        let (a, ab) = ([device("8:0")], [device("8:0"), device("259:0")]);
        assert_eq!(startable(&[Place::Running(Some(&a)), waiting(&ab)]), Vec::<usize>::new());
        assert_eq!(startable(&[Place::Ended, waiting(&ab)]), vec![1]);
    }

    /// The second waits for the first, and the third — which shares a disk with the second
    /// only — must not overtake the second either.
    #[test]
    fn a_later_operation_does_not_overtake_an_earlier_one() {
        let a = [device("a")];
        let ab = [device("a"), device("b")];
        let b = [device("b")];
        let c = [device("c")];
        assert_eq!(
            startable(&[Place::Running(Some(&a)), waiting(&ab), waiting(&b), waiting(&c)]),
            vec![3]
        );
    }

    #[test]
    fn start_now_starts_whatever_is_busy() {
        let a = [device("a")];
        let places = [
            Place::Running(Some(&a)),
            Place::Waiting { disks: Some(&a), start_now: true },
            waiting(&a),
        ];
        assert_eq!(startable(&places), vec![1]);
    }

    #[test]
    fn a_move_that_only_renames_takes_no_turn() {
        let a = [device("a")];
        assert_eq!(startable(&[Place::Running(Some(&a)), waiting(&[])]), vec![1]);
    }

    /// A deletion writes no data: it waits for no disk, whatever is busy.
    #[test]
    fn what_writes_no_data_takes_no_turn() {
        assert!(Footprint::NoData.disks(&crate::gfile::never()).is_empty());
    }

    /// The disk of a source is asked of its folder, once for all in it — of the source
    /// itself where that is a mount point, or at the top of one.
    #[test]
    fn a_sources_disk_is_asked_of_its_folder_but_at_a_mount() {
        let mounts: HashSet<PathBuf> =
            ["/", "/media/u/stick", "/run/user/1000/gvfs"].into_iter().map(PathBuf::from).collect();
        let at = |path: &str| standing_for(Path::new(path), &mounts).to_path_buf();
        assert_eq!(at("/home/u/photos/a.jpg"), PathBuf::from("/home/u/photos"));
        assert_eq!(at("/media/u/stick/DCIM/a.jpg"), PathBuf::from("/media/u/stick/DCIM"));
        assert_eq!(at("/media/u/stick"), PathBuf::from("/media/u/stick"));
        assert_eq!(at("/media/u/stick/a.jpg"), PathBuf::from("/media/u/stick/a.jpg"));
        let share = "/run/user/1000/gvfs/sftp:host=example-server";
        assert_eq!(at(share), PathBuf::from(share));
        assert_eq!(at("/etc"), PathBuf::from("/etc"));
        assert_eq!(at("/"), PathBuf::from("/"));
    }

    /// Of a hundred files in one folder, the queue's disks are those of the folder and the
    /// destination, asked once each.
    #[test]
    fn the_disks_of_a_copy_are_those_of_its_folders() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sources: Vec<PathBuf> = (0..100).map(|n| tmp.path().join(format!("{n}.txt"))).collect();
        let copy = Footprint::Copy { sources, destination: tmp.path().to_path_buf() };
        assert_eq!(
            copy.disks(&crate::gfile::never()),
            disk_of(tmp.path(), &crate::gfile::never()).into_iter().collect::<Vec<_>>()
        );
    }

    /// A queued operation whose disks are still being worked out says so, not that its disk
    /// is busy.
    #[test]
    fn a_queued_operation_is_preparing_until_its_disks_are_known() {
        let copy = running(Kind::Copy);
        *copy.state.borrow_mut() = State::Waiting;
        *copy.disks.borrow_mut() = None;
        assert_eq!(copy.status_line(), ("Preparing...".to_string(), false));
        *copy.disks.borrow_mut() = Some(vec![device("a")]);
        assert_eq!(copy.status_line(), ("Waiting: the disk is busy".to_string(), false));
    }

    /// An operation running, of `kind`, as the queue holds it.
    fn running(kind: Kind) -> Operation {
        Operation {
            id: 1,
            kind,
            title: String::new(),
            progress: MultiFileProgressReporter::new(),
            disks: RefCell::new(Some(Vec::new())),
            state: RefCell::new(State::Running { since: Instant::now() }),
            start_now: Cell::new(false),
            starter: RefCell::new(None),
            meter: RefCell::new(RateMeter::default()),
            metering_checksums: Cell::new(false),
            window: RefCell::new(None),
        }
    }

    /// The MD5 pass after a copy goes by what it has read of both copies: a copy done whole
    /// and a quarter verified is a quarter, said with its amount. It stood at the end.
    #[test]
    fn the_pass_after_a_copy_is_counted_again_by_what_it_read() {
        let copy = running(Kind::Copy);
        copy.progress.set_total(1000, 1);
        copy.progress.add_copied(1000);
        assert_eq!(copy.fraction(), Some(1.0));

        copy.progress.start_checksum_phase(2000);
        copy.progress.checksum_done.fetch_add(500, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(copy.fraction(), Some(0.25));
        let (line, failed) = copy.status_line();
        assert!(line.starts_with("Verifying checksums: 500"), "{line}");
        assert!(!failed);

        copy.progress.finish_checksum_phase();
        assert_eq!(copy.fraction(), Some(1.0));
    }

    /// A deletion's time goes by the entry: three of four deleted is three quarters, however
    /// many bytes they held.
    #[test]
    fn a_deletion_is_counted_by_its_entries() {
        let deletion = running(Kind::Delete);
        deletion.progress.set_total(0, 4);
        for _ in 0..3 {
            deletion.progress.complete_current_file();
        }
        assert_eq!(deletion.fraction(), Some(0.75));
        assert_eq!(deletion.status_line(), ("Deleted 3 of 4".to_string(), false));

        let copy = running(Kind::Copy);
        copy.progress.set_total(1000, 4);
        copy.progress.add_copied(250);
        for _ in 0..3 {
            copy.progress.complete_current_file();
        }
        assert_eq!(copy.fraction(), Some(0.25));
    }

    /// The ring and the dock go by bytes while anything is copied or moved, and by entries
    /// while only deletions run.
    #[test]
    fn the_whole_goes_by_bytes_while_anything_is_carried() {
        let copy = (Kind::Copy, Some((250, 1000)));
        let deletion = (Kind::Delete, Some((3, 4)));
        assert_eq!(combined(&[copy, deletion]), Some(0.25));
        assert_eq!(combined(&[deletion]), Some(0.75));
        assert_eq!(combined(&[(Kind::Delete, None)]), Some(0.0));
        assert_eq!(combined(&[]), None);
    }

    /// A move into several folders — the undoing of a move out of a search's results —
    /// only renames while each source is on its own folder's filesystem, and nothing is
    /// merged into.
    #[test]
    fn a_move_renames_only_while_each_source_is_on_its_folders_filesystem() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let (one, two) = (a.join("one"), b.join("two"));
        std::fs::write(&one, "").unwrap();
        std::fs::write(&two, "").unwrap();

        let mounts = crate::mounts::all(&crate::mounts::table());
        let back = vec![(one.clone(), b.clone()), (two.clone(), a.clone())];
        assert!(Footprint::only_renames(&back, false, &mounts, &crate::gfile::never()));
        assert!(!Footprint::only_renames(&back, true, &mounts, &crate::gfile::never()));
        // /proc is no temporary folder's filesystem.
        let across = vec![(one, b), (two, PathBuf::from("/proc"))];
        assert!(!Footprint::only_renames(&across, false, &mounts, &crate::gfile::never()));
    }

    #[test]
    fn an_operation_whose_disks_are_not_known_waits_for_them() {
        let places = [Place::Waiting { disks: None, start_now: false }];
        assert_eq!(startable(&places), Vec::<usize>::new());
        let places = [Place::Waiting { disks: None, start_now: true }];
        assert_eq!(startable(&places), vec![0]);
    }

    #[test]
    fn a_device_number_splits_as_glibc_splits_it() {
        assert_eq!(split_dev(0x0803), (8, 3));
        assert_eq!(split_dev(66306), (259, 2));
        // Past 255 the minor's high bits sit above the major's.
        assert_eq!(split_dev((1 << 20) | (8 << 8) | 0x12), (8, 0x100 | 0x12));
    }

    /// A sysfs of its own: a disk with two partitions, an encrypted volume on the second,
    /// and a device with no partitions.
    fn fake_sysfs() -> tempfile::TempDir {
        let root = tempfile::TempDir::new().unwrap();
        let devices = root.path().join("devices");
        let disk = devices.join("sda");
        for (dir, number) in [
            (disk.clone(), "8:0"),
            (disk.join("sda1"), "8:1"),
            (disk.join("sda2"), "8:2"),
            (devices.join("dm-0"), "253:0"),
            (devices.join("loop0"), "7:0"),
        ] {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("dev"), format!("{number}\n")).unwrap();
        }
        std::fs::write(disk.join("sda1").join("partition"), "1\n").unwrap();
        std::fs::write(disk.join("sda2").join("partition"), "2\n").unwrap();
        std::fs::create_dir_all(devices.join("dm-0").join("slaves")).unwrap();
        std::os::unix::fs::symlink(
            disk.join("sda2"),
            devices.join("dm-0").join("slaves").join("sda2"),
        )
        .unwrap();
        let block = root.path().join("block");
        std::fs::create_dir_all(&block).unwrap();
        for (number, target) in [
            ("8:0", disk.clone()),
            ("8:1", disk.join("sda1")),
            ("8:2", disk.join("sda2")),
            ("253:0", devices.join("dm-0")),
            ("7:0", devices.join("loop0")),
        ] {
            std::os::unix::fs::symlink(target, block.join(number)).unwrap();
        }
        root
    }

    fn local(major: u64, minor: u64) -> String {
        format!("l{}", (major << 8) | minor)
    }

    #[test]
    fn two_partitions_of_one_disk_are_one_disk() {
        let sysfs = fake_sysfs();
        let block = sysfs.path().join("block");
        assert_eq!(disk_for(&local(8, 1), &block), device("8:0"));
        assert_eq!(disk_for(&local(8, 2), &block), device("8:0"));
        assert_eq!(disk_for(&local(8, 0), &block), device("8:0"));
    }

    #[test]
    fn an_encrypted_volume_is_the_disk_under_it() {
        let sysfs = fake_sysfs();
        assert_eq!(disk_for(&local(253, 0), &sysfs.path().join("block")), device("8:0"));
    }

    #[test]
    fn a_device_without_partitions_is_its_own_disk() {
        let sysfs = fake_sysfs();
        assert_eq!(disk_for(&local(7, 0), &sysfs.path().join("block")), device("7:0"));
    }

    /// tmpfs and a btrfs subvolume have numbers sysfs does not know; gvfs has no number.
    #[test]
    fn a_filesystem_without_a_device_is_its_own_disk() {
        let sysfs = fake_sysfs();
        let block = sysfs.path().join("block");
        assert_eq!(disk_for(&local(0, 45), &block), Disk::Filesystem(local(0, 45)));
        assert_eq!(
            disk_for("sftp:host=example-server", &block),
            Disk::Filesystem("sftp:host=example-server".to_string())
        );
    }
}
