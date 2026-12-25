// SPDX-License-Identifier: GPL-3.0-or-later

//! The journal of file operations: what F5, F6, F8, F2 and F7 did, and the links made — for the history window
//! to show, and for undoing.
//!
//! An operation is what the user asked for in one go, and its items are what they picked:
//! the top level, never every file inside a folder. Each item says where it was and where
//! it is now, which is all undoing needs:
//!
//! | Kind         | `from`    | `to`                                                  |
//! |--------------|-----------|-------------------------------------------------------|
//! | Copy         | the source| the copy — `fresh` when nothing was there before it,  |
//! |              |           | and then `made`, what it was like ([`crate::fingerprint`]) |
//! | Move         | where it was | where it went — `merged` when into a folder there  |
//! | Trash, Delete| the path  | —                                                     |
//! | Rename       | the old path | the new one                                        |
//! | CreateFolder | —         | the folder                                            |
//! | Symlink, HardLink | what it leads to | the link                                     |
//!
//! **A copy loses its undoing to whatever is put in its place later**, above it or in it
//! ([`Item::taken_by`]). A folder copied somewhere and then moved there, over the copy, is the same to
//! the last date in every file, and by what it is like ([`crate::fingerprint`]) it is the copy: undoing
//! that deleted what had been moved, which was nowhere else. So with what was put back from the
//! wastebasket.
//!
//! `items` holds what was really done and `asked` how much was picked, which is where "3 of
//! 5" comes from. Paths are kept as bytes: a path need not be UTF-8, and undoing has to find
//! the very file.
//!
//! It is kept in `$XDG_STATE_HOME/grustyfm/operations` (see [`crate::state_file`]), the last
//! [`MAX_OPERATIONS`], under the same setting as the history of folders. The operations of
//! this session are kept for undoing whatever the setting says: with it off, or after the
//! history has been cleared, they stay in memory, *hidden* — not shown, not written — and
//! go at exit.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{debug, warn};

use crate::places::SAVE_KEY;

/// The file the journal is kept in, under [`crate::state_file`].
const FILE_NAME: &str = "operations";

/// How many operations are kept.
const MAX_OPERATIONS: usize = 500;

/// What the file holds: its format's version, then per operation `(id, kind, began, ended,
/// items, asked, outcome, its message, undone at or 0, undone only in part, more)`, an item
/// being `(from, to, from's title, to's title, flag, more)`.
///
/// The flag is a copy's `fresh` and a move's `merged` — one place for the two, rather than a
/// new version of the file: a build that cannot read the file starts the journal afresh and
/// loses every operation in it at its next write, and an installed build older than the
/// one being tried reads this file too. An earlier build ignores the flag on a move.
///
/// "More" is a dictionary, for what was added later: a copy's `made` (`t`, see
/// [`crate::fingerprint`]) in an item's. A key a build does not know it leaves alone, so a
/// field added there needs no new version. Adding the dictionaries did, the second: a build
/// before it cannot read this file, and starts the journal afresh at its next write.
const FILE_TYPE: &str = "(ua(tsxxa(ayayssba{sv})ussxba{sv}))";
const FILE_VERSION: u32 = 2;

/// The first version, before the dictionaries: still read.
const FILE_TYPE_1: &str = "(ua(tsxxa(ayayssb)ussxb))";

/// The key of a copy's [`Item::made`] in an item's dictionary.
const MADE: &str = "made";

/// The key of [`Item::taken_by`] there: `at`.
const TAKEN: &str = "taken";

/// What an operation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Copy,
    Move,
    /// Deleted into the wastebasket.
    Trash,
    /// Deleted for good.
    Delete,
    Rename,
    CreateFolder,
    /// A symbolic link made.
    Symlink,
    /// A hard link made.
    HardLink,
    /// Put back from the wastebasket: `from` where it was in there, `to` where it went.
    Restore,
}

impl Kind {
    const NAMES: [(Kind, &'static str); 9] = [
        (Kind::Copy, "copy"),
        (Kind::Move, "move"),
        (Kind::Trash, "trash"),
        (Kind::Delete, "delete"),
        (Kind::Rename, "rename"),
        (Kind::CreateFolder, "create-folder"),
        (Kind::Symlink, "symlink"),
        (Kind::HardLink, "hard-link"),
        (Kind::Restore, "restore"),
    ];

    fn name(self) -> &'static str {
        Self::NAMES.iter().find(|(kind, _)| *kind == self).map_or("", |(_, name)| name)
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::NAMES.iter().find(|(_, known)| *known == name).map(|(kind, _)| *kind)
    }
}

/// One thing an operation did. See the module docs for what `from` and `to` are per kind.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub from: Option<PathBuf>,
    pub to: Option<PathBuf>,
    /// As the panel showed them then: titles on Google Drive, folders inside an archive.
    pub from_title: String,
    pub to_title: String,
    /// A copy that was made where nothing stood: the one kind of copy undoing may take away.
    pub fresh: bool,
    /// A move that poured it into a folder that was there ("Merge"): undoing leaves it
    /// where it is, since the folder holds what was there before as well — taken back
    /// whole, that went with it.
    pub merged: bool,
    /// What a `fresh` copy was like when it was made ([`crate::fingerprint`]): undoing takes
    /// it away only while it is still so. `None` where nothing was noted — a copy an earlier
    /// version recorded — and undoing asks first.
    pub made: Option<u64>,
    /// The later operations that put something where this went, above it or in it, but for
    /// those that have been undone: what is there now is theirs, or may be, and undoing this
    /// leaves it alone.
    pub taken_by: Vec<u64>,
}

impl Item {
    /// What it is called on its own — as it was before the operation where that is known.
    pub fn name(&self) -> String {
        let title = if self.from_title.is_empty() { &self.to_title } else { &self.from_title };
        let trimmed = title.trim_end_matches('/');
        trimmed.rsplit_once('/').map_or(trimmed, |(_, name)| name).to_owned()
    }

    pub fn new(from: Option<&Path>, to: Option<&Path>, fresh: bool) -> Self {
        let title = |path: Option<&Path>| {
            path.map(crate::utils::format_path_for_display).unwrap_or_default()
        };
        Self {
            from_title: title(from),
            to_title: title(to),
            from: from.map(Path::to_path_buf),
            to: to.map(Path::to_path_buf),
            fresh,
            merged: false,
            made: None,
            taken_by: Vec::new(),
        }
    }

    /// Whether undoing this would take away what is at its place.
    fn is_taken_away(&self, kind: Kind) -> bool {
        match kind {
            Kind::Copy => self.fresh,
            Kind::Restore => true,
            _ => false,
        }
    }
}

/// `path` as one of this machine's own where it is an administrator's place: the two are one.
fn place(path: &Path) -> PathBuf {
    crate::admin::local_of(path).unwrap_or_else(|| path.to_path_buf())
}

/// How an operation ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Completed,
    Cancelled,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Operation {
    pub id: u64,
    pub kind: Kind,
    /// When it began and when it ended, in unix seconds. Both, because a file deleted into
    /// the wastebasket is found there again by when it went in.
    pub began: i64,
    pub at: i64,
    pub items: Vec<Item>,
    /// How many things the user picked.
    pub asked: u32,
    pub outcome: Outcome,
    /// When it was undone.
    pub undone: Option<i64>,
    /// Undoing it did not undo all of it.
    pub undone_partly: bool,
    /// Kept for undoing within the session only: not shown, not written.
    pub hidden: bool,
}

impl Operation {
    /// An operation that ends now, having begun at `began`.
    pub fn new(kind: Kind, began: i64, items: Vec<Item>, asked: usize, outcome: Outcome) -> Self {
        Self {
            id: 0,
            kind,
            began,
            at: crate::utils::now(),
            items,
            asked: u32::try_from(asked).unwrap_or(u32::MAX),
            outcome,
            undone: None,
            undone_partly: false,
            hidden: false,
        }
    }

    /// Whether there is anything undoing could take back: not after it has been undone, never
    /// for what was deleted for good, and for a copy only what was made where nothing stood
    /// — taking away a copy that replaced or merged into something would take that too.
    pub fn undoable(&self) -> bool {
        self.why_not_undoable().is_none()
    }

    /// Why undoing it is not possible, said to the user — or `None` when it is.
    pub fn why_not_undoable(&self) -> Option<String> {
        if self.undone.is_some() {
            return Some(tr!("It has been undone already"));
        }
        let mut goes = self.items.iter().filter(|item| item.is_taken_away(self.kind)).peekable();
        if goes.peek().is_some() && goes.all(|item| !item.taken_by.is_empty()) {
            return Some(match self.kind {
                Kind::Copy => tr!(
                    "It cannot be undone: another operation has put something in the place of the copy since"
                ),
                _ => tr!(
                    "It cannot be undone: another operation has put something in the place of what was restored since"
                ),
            });
        }
        match self.kind {
            Kind::Delete => Some(tr!("It cannot be undone: the files were deleted permanently")),
            Kind::Copy if self.items.iter().any(|item| item.fresh) => None,
            Kind::Copy if !self.items.is_empty() => {
                Some(tr!("It cannot be undone: the copy replaced or merged into what was there"))
            }
            Kind::Move if !self.items.is_empty() && self.items.iter().all(|item| item.merged) => {
                Some(tr!("It cannot be undone: the move merged into what was there"))
            }
            _ if self.items.is_empty() => {
                Some(tr!("Nothing of it was done, so there is nothing to undo"))
            }
            _ => None,
        }
    }
}

/// Whether an operation is one of the user's, to be journalled, or the undoing of one that
/// is — which is not journalled again, but marks that one undone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Journalled {
    New,
    UndoOf(u64),
}

/// The dictionary at the end of an operation and of an item: `a{sv}`.
type More = std::collections::HashMap<String, glib::Variant>;

/// One item as the file holds it.
type ItemRow = (Vec<u8>, Vec<u8>, String, String, bool, More);

/// One operation as the file holds it.
type Row = (u64, String, i64, i64, Vec<ItemRow>, u32, String, String, i64, bool, More);

/// One operation as the first version held it, with no dictionaries.
type Row1 = (
    u64,
    String,
    i64,
    i64,
    Vec<(Vec<u8>, Vec<u8>, String, String, bool)>,
    u32,
    String,
    String,
    i64,
    bool,
);

/// The operations, oldest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Journal {
    ops: Vec<Operation>,
    /// The ids of this session's operations, in the order they were done: what Ctrl+Z walks.
    session: Vec<u64>,
    next_id: u64,
}

impl Journal {
    /// Adds an operation, as one of this session's. Returns its id.
    ///
    /// One that did nothing — with no items — is not added, and has no id: there is nothing
    /// in it to undo, and Ctrl+Z stopped at it for good, never coming to what was done before.
    /// Decided here for every kind: a copy knew it, and a move of which every item failed, a
    /// deletion of which nothing went, and links not made did not.
    pub fn record(&mut self, mut op: Operation, hidden: bool) -> Option<u64> {
        if op.items.is_empty() {
            debug!(kind = op.kind.name(), "The operation did nothing; not journalled");
            return None;
        }
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        op.id = id;
        op.hidden = hidden;
        self.take_places(&op);
        self.ops.push(op);
        self.session.push(id);

        while self.ops.len() > MAX_OPERATIONS {
            // The oldest that is not this session's: those are wanted for undoing.
            match self.ops.iter().position(|op| !self.session.contains(&op.id)) {
                Some(oldest) => {
                    self.ops.remove(oldest);
                }
                None => break,
            }
        }
        Some(id)
    }

    /// Notes of what earlier operations put somewhere that `op`, the latest, has put something
    /// there, above it or in it ([`Item::taken_by`]). Not of a folder made or a link: those are
    /// never all there is of anything.
    fn take_places(&mut self, op: &Operation) {
        use std::collections::HashSet;
        if !matches!(op.kind, Kind::Copy | Kind::Move | Kind::Rename | Kind::Restore) {
            return;
        }
        let taken: HashSet<PathBuf> =
            op.items.iter().filter_map(|item| item.to.as_deref()).map(place).collect();
        let above: HashSet<&Path> = taken.iter().flat_map(|place| place.ancestors()).collect();
        for earlier in self.ops.iter_mut().filter(|op| op.undone.is_none()) {
            for item in &mut earlier.items {
                let Some(to) = item.to.as_deref().filter(|_| item.is_taken_away(earlier.kind))
                else {
                    continue;
                };
                let to = place(to);
                if above.contains(&*to) || to.ancestors().any(|above| taken.contains(above)) {
                    item.taken_by.push(op.id);
                }
            }
        }
    }

    pub fn get(&self, id: u64) -> Option<&Operation> {
        self.ops.iter().find(|op| op.id == id)
    }

    pub fn mark_undone(&mut self, id: u64, at: i64, partly: bool) {
        if let Some(op) = self.ops.iter_mut().find(|op| op.id == id) {
            op.undone = Some(at);
            op.undone_partly = partly;
        }
        // What it put there is gone from there, all of it.
        if !partly {
            for item in self.ops.iter_mut().flat_map(|op| &mut op.items) {
                item.taken_by.retain(|taken| *taken != id);
            }
        }
    }

    /// What Ctrl+Z is about: the latest operation of this session not yet undone — whether
    /// or not it can be, which is for the caller to say.
    pub fn latest_in_session(&self) -> Option<&Operation> {
        self.session.iter().rev().filter_map(|id| self.get(*id)).find(|op| op.undone.is_none())
    }

    /// The operations to show, oldest first.
    pub fn shown(&self) -> impl Iterator<Item = &Operation> {
        self.ops.iter().filter(|op| !op.hidden)
    }

    /// Takes one out of the journal. One of this session's stays, hidden, for undoing.
    pub fn forget(&mut self, id: u64) -> bool {
        if self.session.contains(&id) {
            match self.ops.iter_mut().find(|op| op.id == id && !op.hidden) {
                Some(op) => {
                    op.hidden = true;
                    true
                }
                None => false,
            }
        } else {
            let before = self.ops.len();
            self.ops.retain(|op| op.id != id);
            self.ops.len() != before
        }
    }

    /// Takes everything out of the journal, keeping this session's hidden.
    pub fn hide_all(&mut self) {
        let session = &self.session;
        self.ops.retain(|op| session.contains(&op.id));
        for op in &mut self.ops {
            op.hidden = true;
        }
    }

    /// The text of the file: what is shown, and only that.
    ///
    /// A path is written with a NUL after it, which is what makes GVariant print it as a
    /// bytestring — `b'/home/u/a.txt'` — rather than as a list of numbers.
    pub fn serialize(&self) -> String {
        let bytes = |path: &Option<PathBuf>| {
            path.as_deref().map_or_else(Vec::new, |path| {
                let mut bytes = path.as_os_str().as_bytes().to_vec();
                bytes.push(0);
                bytes
            })
        };
        let ops: Vec<Row> = self
            .shown()
            .map(|op| {
                let (outcome, message) = match &op.outcome {
                    Outcome::Completed => ("completed", String::new()),
                    Outcome::Cancelled => ("cancelled", String::new()),
                    Outcome::Failed(message) => ("failed", message.clone()),
                };
                (
                    op.id,
                    op.kind.name().to_owned(),
                    op.began,
                    op.at,
                    op.items
                        .iter()
                        .map(|item| {
                            let mut more = More::new();
                            if let Some(made) = item.made {
                                more.insert(MADE.to_owned(), made.to_variant());
                            }
                            if !item.taken_by.is_empty() {
                                more.insert(TAKEN.to_owned(), item.taken_by.to_variant());
                            }
                            (
                                bytes(&item.from),
                                bytes(&item.to),
                                item.from_title.clone(),
                                item.to_title.clone(),
                                if op.kind == Kind::Move { item.merged } else { item.fresh },
                                more,
                            )
                        })
                        .collect(),
                    op.asked,
                    outcome.to_owned(),
                    message,
                    op.undone.unwrap_or(0),
                    op.undone_partly,
                    More::new(),
                )
            })
            .collect();
        (FILE_VERSION, ops).to_variant().print(false).to_string()
    }

    /// Reads the text of the file back, of either version. An operation of a kind this build
    /// does not know is left out rather than failing the rest.
    pub fn parse(text: &str) -> Result<Self, String> {
        let parsed = |ty: &str| {
            let ty = glib::VariantTy::new(ty).map_err(|error| error.to_string())?;
            glib::Variant::parse(Some(ty), text).map_err(|error| error.to_string())
        };
        // An empty list reads as either type, whatever its annotation says, so the version
        // decides as well as the type.
        let (version, rows) =
            match parsed(FILE_TYPE).map(|variant| variant.get::<(u32, Vec<Row>)>()) {
                Ok(Some((version, rows))) if version != 1 => (version, rows),
                newer => {
                    let variant = parsed(FILE_TYPE_1).map_err(|error| match newer {
                        Err(newer) => newer,
                        Ok(_) => error,
                    })?;
                    let (version, rows) = variant
                        .get::<(u32, Vec<Row1>)>()
                        .ok_or_else(|| format!("not of the type {FILE_TYPE_1}"))?;
                    if version != 1 {
                        return Err(format!("version {version}, not 1 or {FILE_VERSION}"));
                    }
                    (FILE_VERSION, rows.into_iter().map(from_version_1).collect())
                }
            };
        if version != FILE_VERSION {
            return Err(format!("version {version}, not {FILE_VERSION}"));
        }

        // A bytestring ends in the NUL that `b'…'` stands for; a list of bytes need not.
        let path = |mut bytes: Vec<u8>| {
            if bytes.last() == Some(&0) {
                bytes.pop();
            }
            (!bytes.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
        };
        let ops: Vec<Operation> = rows
            .into_iter()
            .filter_map(
                |(id, kind, began, at, items, asked, outcome, message, undone, partly, _)| {
                    let kind = Kind::from_name(&kind)?;
                    Some(Operation {
                        id,
                        kind,
                        began,
                        at,
                        items: items
                            .into_iter()
                            .map(|(from, to, from_title, to_title, flag, more)| Item {
                                from: path(from),
                                to: path(to),
                                from_title,
                                to_title,
                                fresh: flag && kind != Kind::Move,
                                merged: flag && kind == Kind::Move,
                                made: more.get(MADE).and_then(glib::Variant::get::<u64>),
                                taken_by: more
                                    .get(TAKEN)
                                    .and_then(glib::Variant::get::<Vec<u64>>)
                                    .unwrap_or_default(),
                            })
                            .collect(),
                        asked,
                        outcome: match outcome.as_str() {
                            "completed" => Outcome::Completed,
                            "cancelled" => Outcome::Cancelled,
                            _ => Outcome::Failed(message),
                        },
                        undone: (undone != 0).then_some(undone),
                        undone_partly: partly,
                        hidden: false,
                    })
                },
            )
            .collect();
        // One that has been taken out of the history may be in the notes of others still.
        let noted = ops.iter().flat_map(|op| op.items.iter().flat_map(|item| &item.taken_by));
        let next_id = ops.iter().map(|op| &op.id).chain(noted).max().unwrap_or(&0) + 1;
        Ok(Self { ops, session: Vec::new(), next_id })
    }
}

/// An operation of the first version as one of this: with nothing in its dictionaries.
fn from_version_1(row: Row1) -> Row {
    let (id, kind, began, at, items, asked, outcome, message, undone, partly) = row;
    let items = items
        .into_iter()
        .map(|(from, to, from_title, to_title, flag)| {
            (from, to, from_title, to_title, flag, More::new())
        })
        .collect();
    (id, kind, began, at, items, asked, outcome, message, undone, partly, More::new())
}

// === The journal of this process ===

#[derive(Default)]
struct Store {
    journal: Journal,
    /// Whether the setting keeps a history at all.
    enabled: bool,
    pending: crate::state_file::Pending,
    /// The operation being undone, while that runs: one at a time.
    undoing: Option<u64>,
    /// Undoing it leaves part of it as it is, whatever comes of the rest: a copy changed
    /// since it was made ([`undo_in_part`]).
    undoing_in_part: bool,
    /// Told of every change: the undo action's state and the history window follow it.
    listeners: Vec<std::rc::Rc<dyn Fn()>>,
}

thread_local! {
    // Main thread only, as the history of folders is: every operation ends there.
    static STORE: RefCell<Store> = RefCell::default();
}

/// Reads the journal in, and follows the setting from now on. Once, at the
/// application's startup: every window shares what this process holds.
pub fn load(settings: &gio::Settings) {
    apply_setting(settings.boolean(SAVE_KEY), true);
    settings.connect_changed(Some(SAVE_KEY), |settings, _| {
        apply_setting(settings.boolean(SAVE_KEY), false);
    });
}

fn apply_setting(enabled: bool, starting: bool) {
    STORE.with_borrow_mut(|store| {
        store.enabled = enabled;
        if enabled {
            if starting {
                store.journal = read_file();
            }
            return;
        }
        // Not kept, nor shown: what this session did stays for undoing only.
        store.journal.hide_all();
        store.pending.cancel();
    });
    if !enabled {
        crate::state_file::remove(FILE_NAME);
    }
}

fn read_file() -> Journal {
    let Some(text) = crate::state_file::read(FILE_NAME) else {
        return Journal::default();
    };
    Journal::parse(&text).unwrap_or_else(|error| {
        warn!(%error, "The journal of operations is not readable; starting afresh");
        Journal::default()
    })
}

/// Notes what an operation did. Returns its id, for undoing — `None` for one that did nothing,
/// which is not noted ([`Journal::record`]).
pub fn record(op: Operation) -> Option<u64> {
    let id = STORE.with_borrow_mut(|store| {
        let hidden = !store.enabled;
        store.journal.record(op, hidden)
    });
    changed();
    id
}

/// Starts undoing `id`. `false` while another undo is still running.
pub fn begin_undo(id: u64) -> bool {
    STORE.with_borrow_mut(|store| {
        if store.undoing.is_some() {
            return false;
        }
        store.undoing = Some(id);
        store.undoing_in_part = false;
        true
    })
}

/// Notes that undoing the operation being undone leaves part of it as it is, whatever
/// comes of the rest: it is then marked undone in part at most.
pub fn undo_in_part() {
    STORE.with_borrow_mut(|store| store.undoing_in_part = true);
}

/// Finishes undoing it: `None` when nothing of it was undone, else whether only part was.
pub fn end_undo(id: u64, partly: Option<bool>) {
    STORE.with_borrow_mut(|store| {
        let mut in_part = false;
        if store.undoing == Some(id) {
            store.undoing = None;
            in_part = std::mem::take(&mut store.undoing_in_part);
        }
        if let Some(partly) = partly {
            store.journal.mark_undone(id, crate::utils::now(), partly || in_part);
        }
    });
    changed();
}

/// Has `listener` called after every change to the journal.
pub fn connect_changed(listener: impl Fn() + 'static) {
    STORE.with_borrow_mut(|store| store.listeners.push(std::rc::Rc::new(listener)));
}

/// Saves in a moment, and tells whoever listens — outside the borrow, so that they may ask.
fn changed() {
    save_soon();
    let listeners = STORE.with_borrow(|store| store.listeners.clone());
    for listener in listeners {
        listener();
    }
}

/// Answers a question about the journal, without copying it.
pub fn with<R>(question: impl FnOnce(&Journal) -> R) -> R {
    STORE.with_borrow(|store| question(&store.journal))
}

/// Takes an operation out of the history, because the user said to.
pub fn forget(id: u64) {
    if STORE.with_borrow_mut(|store| store.journal.forget(id)) {
        changed();
    }
}

/// Takes every operation out of the history. This session's stay for undoing.
pub fn clear() {
    STORE.with_borrow_mut(|store| store.journal.hide_all());
    changed();
}

/// Writes the journal now if a write is waiting. At exit.
pub fn flush() {
    if STORE.with_borrow_mut(|store| store.pending.cancel()) {
        save();
    }
}

fn save_soon() {
    STORE.with_borrow_mut(|store| {
        if store.enabled {
            store.pending.soon(save_now);
        }
    });
}

fn save_now() {
    STORE.with_borrow_mut(|store| store.pending.fired());
    save();
}

fn save() {
    let (enabled, text) = STORE.with_borrow(|store| {
        let text = store.journal.shown().next().is_some().then(|| store.journal.serialize());
        (store.enabled, text)
    });
    if enabled {
        crate::state_file::write(FILE_NAME, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(kind: Kind, items: Vec<Item>) -> Operation {
        let count = items.len();
        Operation::new(kind, 0, items, count, Outcome::Completed)
    }

    fn moved(from: &str, to: &str) -> Item {
        Item {
            from: Some(PathBuf::from(from)),
            to: Some(PathBuf::from(to)),
            from_title: from.to_owned(),
            to_title: to.to_owned(),
            fresh: false,
            merged: false,
            made: None,
            taken_by: Vec::new(),
        }
    }

    #[test]
    fn the_file_reads_back_as_it_was_written() {
        let mut journal = Journal::default();
        let strange = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/bad\xff\"'name"));
        journal.record(
            Operation::new(
                Kind::Move,
                1_799_999_990,
                vec![Item {
                    from: Some(strange.clone()),
                    to: Some(PathBuf::from("/home/u/Проекты")),
                    from_title: "/tmp/bad\u{FFFD}\"'name".to_owned(),
                    to_title: "/home/u/Проекты".to_owned(),
                    fresh: false,
                    merged: true,
                    made: None,
                    taken_by: Vec::new(),
                }],
                3,
                Outcome::Failed("Нет места".to_owned()),
            ),
            false,
        );
        let created = Item::new(None, Some(Path::new("/home/u/new")), false);
        let id = journal.record(op(Kind::CreateFolder, vec![created]), false).unwrap();
        journal.mark_undone(id, 1_800_000_000, true);
        let copied = Item {
            fresh: true,
            made: Some(u64::MAX - 7),
            taken_by: vec![7, 9],
            ..Item::new(Some(Path::new("/a/x")), Some(Path::new("/b/x")), true)
        };
        journal.record(op(Kind::Copy, vec![copied, moved("/a/y", "/b/y")]), false);

        let text = journal.serialize();
        assert!(text.contains("b'/home/u/new'"), "a path is not written readably: {text}");
        let back = Journal::parse(&text).unwrap();
        assert_eq!(back.ops, journal.ops);
        assert_eq!(back.ops[0].items[0].from.as_deref(), Some(strange.as_path()));
        // A session is this process's, and is not read back.
        assert!(back.session.is_empty());
        assert!(back.latest_in_session().is_none());
    }

    #[test]
    fn a_broken_or_foreign_file_is_an_error_not_a_panic() {
        assert!(Journal::parse("").is_err());
        assert!(Journal::parse("(3, @a(tsxxa(ayayssba{sv})ussxba{sv}) [])").is_err());
        // The first version's operation under another number.
        let numbered_wrong =
            "(2, [(1, 'rename', 6, 6, @a(ayayssb) [], 0, 'completed', '', 0, false)])";
        assert!(Journal::parse(numbered_wrong).is_err());
        // A kind this build does not know is left out, not the whole journal.
        let text = "(1, [(1, 'teleport', 5, 5, @a(ayayssb) [], 0, 'completed', '', 0, false), \
                    (2, 'rename', 6, 6, @a(ayayssb) [], 0, 'completed', '', 0, false)])";
        let journal = Journal::parse(text).unwrap();
        assert_eq!(journal.ops.len(), 1);
        assert_eq!(journal.ops[0].kind, Kind::Rename);
    }

    #[test]
    fn every_kind_reads_back_as_itself() {
        let mut journal = Journal::default();
        for (kind, _) in Kind::NAMES {
            journal.record(op(kind, vec![moved("/a", "/b")]), false);
        }
        let back = Journal::parse(&journal.serialize()).unwrap();
        let kinds: Vec<Kind> = back.ops.iter().map(|op| op.kind).collect();
        assert_eq!(kinds, Kind::NAMES.map(|(kind, _)| kind));
        assert!(back.ops.iter().any(|op| op.kind == Kind::HardLink));
    }

    #[test]
    fn ids_go_on_from_the_file() {
        let mut journal = Journal::default();
        journal.record(op(Kind::Rename, vec![moved("/a", "/b")]), false);
        journal.record(op(Kind::Rename, vec![moved("/b", "/c")]), false);
        let mut back = Journal::parse(&journal.serialize()).unwrap();
        assert_eq!(back.record(op(Kind::Rename, vec![moved("/c", "/d")]), false), Some(3));
    }

    #[test]
    fn ctrl_z_walks_this_sessions_operations_back() {
        let earlier = {
            let mut journal = Journal::default();
            journal.record(op(Kind::Rename, vec![moved("/x", "/y")]), false);
            journal.serialize()
        };
        let mut journal = Journal::parse(&earlier).unwrap();
        let first = journal.record(op(Kind::Rename, vec![moved("/a", "/b")]), false).unwrap();
        let second = journal.record(op(Kind::Move, vec![moved("/c", "/d/c")]), false).unwrap();

        assert_eq!(journal.latest_in_session().map(|op| op.id), Some(second));
        journal.mark_undone(second, 10, false);
        assert_eq!(journal.latest_in_session().map(|op| op.id), Some(first));
        journal.mark_undone(first, 11, false);
        // The operation from before the restart is not Ctrl+Z's.
        assert!(journal.latest_in_session().is_none());
    }

    /// A move into a folder it may not write to moved nothing, and Ctrl+Z after it answered
    /// that there was nothing to undo, each time, never coming to the rename before it.
    #[test]
    fn an_operation_that_did_nothing_is_not_in_ctrl_zs_way() {
        let mut journal = Journal::default();
        let renamed = journal.record(op(Kind::Rename, vec![moved("/a", "/b")]), false);
        for (kind, _) in Kind::NAMES {
            let failed = Operation::new(kind, 0, vec![], 2, Outcome::Failed("x".to_owned()));
            assert_eq!(journal.record(failed, false), None, "{kind:?}");
        }
        assert_eq!(journal.latest_in_session().map(|op| op.id), renamed);
        assert_eq!(journal.shown().count(), 1);
    }

    #[test]
    fn an_item_is_called_by_its_name_before() {
        assert_eq!(moved("/home/u/a.txt", "/home/u/b.txt").name(), "a.txt");
        assert_eq!(Item::new(None, Some(Path::new("/home/u/new/")), false).name(), "new");
    }

    #[test]
    fn what_can_be_undone() {
        assert!(op(Kind::Move, vec![moved("/a", "/b")]).undoable());
        assert!(!op(Kind::Move, vec![]).undoable());
        assert!(!op(Kind::Delete, vec![Item::new(Some(Path::new("/a")), None, false)]).undoable());

        let mut copy = op(Kind::Copy, vec![moved("/a", "/t/a")]);
        assert!(!copy.undoable(), "a copy over something is not to be taken away");
        copy.items[0].fresh = true;
        assert!(copy.undoable());
        copy.undone = Some(1);
        assert!(!copy.undoable());

        // A move into a folder that was there takes that folder's contents with it, undone.
        let merged = Item { merged: true, ..moved("/a/tree", "/b/tree") };
        assert!(!op(Kind::Move, vec![merged.clone()]).undoable());
        assert!(op(Kind::Move, vec![merged, moved("/a/x", "/b/x")]).undoable());
    }

    /// One flag in the file is a copy's `fresh` and a move's `merged`: each reads back as
    /// its own, and a move an earlier build wrote merged nothing.
    #[test]
    fn the_flag_is_fresh_for_a_copy_and_merged_for_a_move() {
        let text = "(1, [(7, 'move', 5, 6, [(b'/a/x', b'/b/x', '/a/x', '/b/x', false), \
                                     (b'/a/t', b'/b/t', '/a/t', '/b/t', true)], 2, 'completed', '', 0, false), \
                    (8, 'copy', 5, 6, [(b'/a/y', b'/b/y', '/a/y', '/b/y', true)], 1, 'completed', '', 0, false)])";
        let journal = Journal::parse(text).unwrap();
        let (moved, copied) = (&journal.ops[0].items, &journal.ops[1].items);
        assert_eq!((moved[0].fresh, moved[0].merged), (false, false));
        assert_eq!((moved[1].fresh, moved[1].merged), (false, true));
        assert_eq!((copied[0].fresh, copied[0].merged), (true, false));
        // The first version noted nothing of what a copy was like.
        assert_eq!(copied[0].made, None);
        assert_eq!(Journal::parse(&journal.serialize()).unwrap().ops, journal.ops);
    }

    #[test]
    fn the_oldest_goes_but_never_this_sessions() {
        let earlier = {
            let mut journal = Journal::default();
            for i in 0..MAX_OPERATIONS {
                journal.record(op(Kind::Rename, vec![moved(&format!("/{i}"), "/x")]), false);
            }
            journal.serialize()
        };
        let mut journal = Journal::parse(&earlier).unwrap();
        let new = journal.record(op(Kind::Rename, vec![moved("/new", "/x")]), false).unwrap();
        assert_eq!(journal.ops.len(), MAX_OPERATIONS);
        assert_eq!(journal.ops[0].items[0].from_title, "/1");
        assert!(journal.get(new).is_some());
    }

    #[test]
    fn hidden_operations_are_kept_for_undoing_only() {
        let earlier = {
            let mut journal = Journal::default();
            journal.record(op(Kind::Rename, vec![moved("/x", "/y")]), false);
            journal.serialize()
        };
        let mut journal = Journal::parse(&earlier).unwrap();
        let mine = journal.record(op(Kind::Rename, vec![moved("/a", "/b")]), false).unwrap();

        journal.hide_all();
        assert_eq!(journal.shown().count(), 0);
        assert_eq!(Journal::parse(&journal.serialize()).unwrap().ops.len(), 0);
        assert_eq!(journal.latest_in_session().map(|op| op.id), Some(mine));

        // Recorded with the history off: hidden from the start.
        let off = journal.record(op(Kind::Rename, vec![moved("/b", "/c")]), true).unwrap();
        assert_eq!(journal.shown().count(), 0);
        assert_eq!(journal.latest_in_session().map(|op| op.id), Some(off));
    }

    #[test]
    fn forgetting_one_of_this_session_hides_it() {
        let mut journal = Journal::default();
        let id = journal.record(op(Kind::Rename, vec![moved("/a", "/b")]), false).unwrap();
        assert!(journal.forget(id));
        assert_eq!(journal.shown().count(), 0);
        assert_eq!(journal.latest_in_session().map(|op| op.id), Some(id));
        assert!(!journal.forget(id));
    }

    /// Undoing that left part of an operation as it was marks it undone in part, whatever
    /// came of the rest; the next undo starts clean.
    /// What was put in the place of a copy later — over it, over a folder it is in, or into it — is
    /// not that copy's to take away, however like it is: a move has left nothing where it was.
    #[test]
    fn a_copy_whose_place_was_taken_later_cannot_be_undone() {
        let copied = |to: &str| Item::new(Some(Path::new("/src/x")), Some(Path::new(to)), true);
        let recorded = |kind, to: &str| {
            let mut journal = Journal::default();
            let copy = journal.record(op(Kind::Copy, vec![copied("/dst/x")]), false).unwrap();
            let later = journal.record(op(kind, vec![moved("/src/x", to)]), false).unwrap();
            (journal, copy, later)
        };
        for (kind, to, takes) in [
            (Kind::Move, "/dst/x", true),
            (Kind::Move, "/dst", true),
            (Kind::Move, "/dst/x/deep/y", true),
            (Kind::Copy, "/dst/x", true),
            (Kind::Rename, "/dst/x", true),
            (Kind::Restore, "/dst/x", true),
            (Kind::Move, "/dst/xy", false),
            (Kind::Move, "/other/x", false),
            (Kind::CreateFolder, "/dst/x/new", false),
        ] {
            let (mut journal, copy, later) = recorded(kind, to);
            let undoable = |journal: &Journal| journal.get(copy).unwrap().undoable();
            assert_eq!(undoable(&journal), !takes, "{kind:?} {to}");
            // Kept with the journal, and forgotten once the later one is undone, all of it.
            let read_back = Journal::parse(&journal.serialize()).unwrap();
            assert_eq!(undoable(&read_back), !takes, "{kind:?} {to}, read back");
            journal.mark_undone(later, 1, true);
            assert_eq!(undoable(&journal), !takes, "{kind:?} {to}, undone in part");
            journal.mark_undone(later, 2, false);
            assert!(undoable(&journal), "{kind:?} {to}, undone");
        }
    }

    /// Of several copies only that one is lost whose place was taken; and an administrator's place
    /// is the same one as the path it stands for.
    #[test]
    fn a_place_taken_is_no_matter_to_the_other_copies() {
        let copied = |to: &str| Item::new(Some(Path::new("/src")), Some(Path::new(to)), true);
        let mut journal = Journal::default();
        let copies = vec![copied("/dst/a"), copied("/dst/b")];
        let copy = journal.record(op(Kind::Copy, copies), false).unwrap();
        let restored = journal.record(op(Kind::Restore, vec![moved("/t", "/r")]), false).unwrap();
        let as_admin = crate::admin::path_of(Path::new("/dst/a")).unwrap();
        journal.record(op(Kind::Move, vec![moved("/x", as_admin.to_str().unwrap())]), false);
        journal.record(op(Kind::Move, vec![moved("/x", "/r")]), false);

        let op = journal.get(copy).unwrap();
        assert!(op.undoable());
        let taken: Vec<bool> = op.items.iter().map(|item| !item.taken_by.is_empty()).collect();
        assert_eq!(taken, [true, false]);
        assert!(!journal.get(restored).unwrap().undoable());
    }

    /// The number of one that has been taken out of the history is not given to another: undoing
    /// that would give the copy back the right to what is not its own.
    #[test]
    fn a_number_in_the_notes_is_not_given_again() {
        let copied = Item::new(Some(Path::new("/src/x")), Some(Path::new("/dst/x")), true);
        let mut journal = Journal::default();
        journal.record(op(Kind::Copy, vec![copied]), false);
        let later = journal.record(op(Kind::Move, vec![moved("/y", "/dst/x")]), false).unwrap();
        journal.forget(later);
        let mut back = Journal::parse(&journal.serialize()).unwrap();
        assert_eq!(back.ops.len(), 1);
        let next = back.record(op(Kind::Rename, vec![moved("/a", "/b")]), false);
        assert_eq!(next, Some(later + 1));
    }

    #[test]
    fn an_undo_that_left_part_is_marked_in_part() {
        let first = record(op(Kind::Copy, vec![moved("/a", "/b/a")])).unwrap();
        assert!(begin_undo(first));
        undo_in_part();
        end_undo(first, Some(false));
        assert!(with(|journal| journal.get(first).unwrap().undone_partly));

        let second = record(op(Kind::Copy, vec![moved("/c", "/b/c")])).unwrap();
        assert!(begin_undo(second));
        end_undo(second, Some(false));
        assert!(!with(|journal| journal.get(second).unwrap().undone_partly));
    }
}
