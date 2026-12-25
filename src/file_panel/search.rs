// SPDX-License-Identifier: GPL-3.0-or-later

//! Searching the tree under a folder, and showing what is found in the panel as it is found.
//!
//! **The walk** reads a folder at a time and builds a row only for what answers by name: on
//! this machine the names and kinds come from `readdir` alone and only a match costs a
//! `lstat` (`directory::read_entry`, the listing's own); on a server each folder is one
//! enumeration through GIO, as a listing is. Links are not walked into — a link to `/` would
//! search the disk — and neither are `/proc`, `/sys`, `/dev` and the runtime directory, where
//! gvfs mounts every server and the document portal its files, unless the search starts
//! there. It runs on a thread of its own rather than the shared pool: over a server a search
//! can take minutes, and the pool is what copies and listings wait for.
//!
//! **The results** stand in the panel where a folder's listing would, with ".." leading back
//! to the folder the search started in. `current_path` stays that folder, so the path entry,
//! the breadcrumbs and F9 are about it; what tells the two apart is [`FilePanel::showing_results`].
//! What the thread finds is taken into the list ten times a second while the panel shows the
//! search. A refresh — after an operation on what was found — reads again the folders the
//! rows are in, each on its own, and merges the answer as the folder's watch does, so the
//! selection and the cursor stay.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tr::tr;
use tracing::warn;

use crate::file_entry::{EntryData, FileEntry};
use crate::file_panel::sorting::name_key;
use crate::search::{self, Fields, Query, TextMatcher};
use crate::utils;

use super::FilePanel;
use super::directory::{self, Owners};
use super::history::Place;
use super::lists::Listing;

/// How often what the search found is taken into the list.
const TAKE_EVERY: Duration = Duration::from_millis(100);
/// How much of it at a time: a walk over a warm disk finds tens of thousands a second, and
/// taking them in costs the main thread ~20 µs a row — the window would stop for a second.
const TAKE_AT_MOST: usize = 2000;

/// How long the search waits for what is far away in a folder of this machine's. Longer than a
/// panel does: nobody looks at an empty list meanwhile, and by its name alone an entry answers no
/// question about its size or its date.
const FAR_ENTRY_WAIT: Duration = Duration::from_secs(2);

/// Where a search does not go unless it starts there: the kernel's own trees; the runtime
/// directory, which holds every gvfs mount — servers — and the document portal's; and
/// `mounts` of a kind that is far away (see [`crate::mounts::far`]). A search in an administrator's
/// place skips the same places, as the administrator's.
fn skipped_places(root: &Path, runtime_dir: Option<&Path>, mounts: &[PathBuf]) -> Vec<PathBuf> {
    if let Some(local) = crate::admin::local_of(root) {
        return skipped_places(&local, runtime_dir, mounts)
            .iter()
            .filter_map(|place| crate::admin::path_of(place))
            .collect();
    }
    ["/proc", "/sys", "/dev"]
        .into_iter()
        .map(PathBuf::from)
        .chain(runtime_dir.map(Path::to_path_buf))
        .chain(mounts.iter().cloned())
        .filter(|place| !root.starts_with(place))
        .collect()
}

/// What a search has found so far: written by the thread that walks, read by the panel.
#[derive(Default)]
pub(super) struct Progress {
    /// What the panel's list holds first, in as many entries as it has taken, then what it has
    /// yet to take. See [`Progress::take`] and [`Progress::keep`].
    found: Mutex<Vec<EntryData>>,
    /// Rows a refresh brought into the list while the walk went on: the walk comes to some of
    /// them itself, later, and they are in the list already.
    ahead: Mutex<Ahead>,
    /// The folder being read.
    at: Mutex<PathBuf>,
    /// Folders that could not be listed.
    unreadable: AtomicU64,
    /// Folders of the rows that the last refresh could not read: their rows stay as they were.
    not_read_again: AtomicU64,
    done: AtomicBool,
}

/// See [`Progress::ahead`].
#[derive(Default)]
struct Ahead {
    paths: HashSet<PathBuf>,
    /// How many entries the record began with then, those rows themselves: only what comes after
    /// them may be one of them again. A list built anew takes the record from its start.
    from: usize,
}

impl Progress {
    /// The next entries for a list that has `taken` so far, `at_most` of them, and how many are
    /// left after them. One the list holds already goes from the record instead.
    fn take(&self, taken: usize, at_most: usize) -> (Vec<EntryData>, usize) {
        let ahead = self.ahead.lock().unwrap();
        let mut found = self.found.lock().unwrap();
        let start = taken.min(found.len());
        let end = (start + at_most).min(found.len());
        if ahead.paths.is_empty() {
            return (found[start..end].to_vec(), found.len() - end);
        }
        let mut next = found.split_off(start);
        let left = next.split_off(end - start);
        let mut at = start..end;
        next.retain(|entry| {
            at.next().is_some_and(|at| at < ahead.from) || !ahead.paths.contains(&entry.path)
        });
        found.extend(next.iter().cloned());
        let more = left.len();
        found.extend(left);
        (next, more)
    }

    /// Makes `rows`, what the list holds after a refresh, the record of what it has `taken` so
    /// far, so that the list built from it again is the list as it is now. What it has yet to
    /// take stays to be taken, but for what the refresh has brought into it already.
    fn keep(&self, taken: usize, rows: Vec<EntryData>, more_to_come: bool) {
        let shown: HashSet<PathBuf> = rows.iter().map(|row| row.path.clone()).collect();
        let mut ahead = self.ahead.lock().unwrap();
        let mut found = self.found.lock().unwrap();
        let start = taken.min(found.len());
        let mut left = found.split_off(start);
        left.retain(|entry| !shown.contains(&entry.path));
        let from = rows.len();
        *found = rows;
        found.append(&mut left);
        *ahead = if more_to_come { Ahead { paths: shown, from } } else { Ahead::default() };
    }
}

/// One walk's rules, and what it keeps from one folder to the next.
struct Walk<'a> {
    query: &'a Query,
    matcher: Option<TextMatcher>,
    skipped: Vec<PathBuf>,
    owners: Owners,
    cancellable: &'a gio::Cancellable,
    /// Rows known to hold the text already, as they were: what a refresh need not read.
    known: Option<&'a HashMap<PathBuf, EntryData>>,
    unreadable: u64,
}

/// What came of looking through one folder.
#[derive(Default)]
struct Looked {
    subfolders: Vec<PathBuf>,
    /// Why it could not be read, or not to its end.
    failed: Option<std::io::Error>,
}

impl Looked {
    fn failed(error: std::io::Error) -> Self {
        Looked { subfolders: Vec::new(), failed: Some(error) }
    }

    /// Whether what stood in the folder may stand there yet, unseen: it could not be read, for
    /// any reason but its being there no more.
    fn may_hold_more(&self) -> bool {
        self.failed.as_ref().is_some_and(|error| !is_gone(error))
    }
}

/// Whether the error says there is no such file or folder — rather than that it could not be
/// reached or read.
fn is_gone(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(error.kind(), NotFound | NotADirectory)
}

impl<'a> Walk<'a> {
    fn new(
        query: &'a Query,
        cancellable: &'a gio::Cancellable,
        known: Option<&'a HashMap<PathBuf, EntryData>>,
    ) -> Self {
        Walk {
            query,
            matcher: query.text.as_ref().map(TextMatcher::new),
            skipped: skipped_places(
                &query.root,
                Some(&glib::user_runtime_dir()),
                &crate::mounts::far(&crate::mounts::table()),
            ),
            owners: Owners::default(),
            cancellable,
            known,
            unreadable: 0,
        }
    }

    /// Looks through one folder: what in it answers goes to `found`, and its subfolders
    /// come back to be looked through. One that would not be read is counted — not one the
    /// search was stopped in.
    fn folder(&mut self, dir: &Path, found: &mut dyn FnMut(EntryData)) -> Looked {
        let looked = if crate::remote::is_remote(dir) {
            self.remote_folder(dir, found)
        } else {
            self.local_folder(dir, found)
        };
        let failed = looked.failed.as_ref();
        self.unreadable +=
            u64::from(failed.is_some_and(|error| !crate::gfile::is_cancelled(error)));
        looked
    }

    /// The row of `path` as it was, for a refresh that could learn nothing of the file now:
    /// `None` for one that is gone, and for a file no row stood for.
    fn as_it_was(&self, path: &Path, error: &std::io::Error) -> Option<EntryData> {
        if is_gone(error) {
            return None;
        }
        self.known?.get(path).cloned()
    }

    /// A folder the system has mounted. One that is far away — the search began in a folder of
    /// NFS's, sshfs's, rclone's — is read so that it can be let go: "Stop" ends a search there
    /// whether the server answers or not.
    fn local_folder(&mut self, dir: &Path, found: &mut dyn FnMut(EntryData)) -> Looked {
        let far = crate::gfile::is_far(dir);
        let folder = dir.to_path_buf();
        let read = crate::gfile::reach(far, self.cancellable, move |cancellable| {
            let mut entries = Vec::new();
            for entry in std::fs::read_dir(folder)? {
                if cancellable.is_cancelled() {
                    break;
                }
                match entry {
                    // The kind readdir gives, with no stat: a link to a folder is a link, and
                    // is not walked into.
                    Ok(entry) => entries.push((entry.file_type(), entry)),
                    Err(error) => return Ok((entries, Some(error))),
                }
            }
            Ok((entries, None))
        });
        let (entries, failed) = match read {
            Ok(read) => read,
            Err(error) => return Looked::failed(error),
        };
        let points = if far { Vec::new() } else { crate::mounts::far_in(dir) };
        let mut subfolders = Vec::new();
        for (kind, dir_entry) in entries {
            if self.cancellable.is_cancelled() {
                break;
            }
            let name = dir_entry.file_name();
            let name = name.to_string_lossy();
            if !self.query.hidden && utils::is_hidden_name(&name) {
                continue;
            }
            let path = dir_entry.path();
            let kind = match kind {
                Ok(kind) => kind,
                Err(error) => {
                    self.as_it_was(&path, &error).map(&mut *found);
                    continue;
                }
            };
            if kind.is_dir() && !self.skipped.contains(&path) {
                subfolders.push(path.clone());
            }
            if !self.query.matches_name(&name_key(&name)) {
                continue;
            }
            let entry = if far {
                directory::entry_of(&path, self.cancellable)
            } else if let Some((point, is_link)) = directory::far_point_of(&dir_entry, &points) {
                self.far_entry(path.clone(), is_link, &point)
            } else {
                directory::read_entry(&dir_entry, &mut self.owners)
            };
            match entry {
                Ok(entry) if self.answers(&entry) => found(entry),
                Ok(_) => {}
                Err(error) => {
                    self.as_it_was(&path, &error).map(&mut *found);
                }
            }
        }
        Looked { subfolders, failed }
    }

    /// An entry of a folder of this machine's that is far away: a server's mount point, a link
    /// to what is on one. A server that says nothing held the search there, with no way to stop
    /// it; now the entry is as it was, or by its name, and the search goes on.
    fn far_entry(&self, path: PathBuf, is_link: bool, point: &Path) -> std::io::Result<EntryData> {
        let place = path.clone();
        let asked = crate::in_turn::ask(point, move || directory::read_far_entry(&place));
        asked.wait(FAR_ENTRY_WAIT).unwrap_or_else(|| {
            let before = self.known.and_then(|known| known.get(&path)).cloned();
            Ok(before.unwrap_or_else(|| directory::far_entry_by_name(path, is_link)))
        })
    }

    /// A folder on a server, in one enumeration. Asked without following links, so that a
    /// link to a folder is not walked into; a link that answers by name is asked again,
    /// following, for what it stands for — one round trip, for a match only.
    fn remote_folder(&mut self, dir: &Path, found: &mut dyn FnMut(EntryData)) -> Looked {
        let mut listing = match crate::gfile::listing(
            &crate::gfile::file(dir),
            directory::REMOTE_ATTRIBUTES,
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            self.cancellable,
        ) {
            Ok(listing) => listing,
            Err(error) => return Looked::failed(crate::gfile::to_io(error)),
        };
        let mut looked = Looked::default();
        let mut titles = Vec::new();
        for info in &mut listing {
            let info = match info {
                Ok(info) => info,
                Err(error) => {
                    looked.failed = Some(crate::gfile::to_io(error));
                    break;
                }
            };
            let name = info.name();
            let display_name = info.display_name().to_string();
            let path = dir.join(&name);
            // So that the folder column and the path entry name Drive's folders by title.
            if name.to_str() != Some(display_name.as_str()) {
                titles.push((path.clone(), display_name.clone()));
            }
            if !self.query.hidden && utils::is_hidden_name(&display_name) {
                continue;
            }
            let kind = info.file_type();
            if kind == gio::FileType::Directory && !self.skipped.contains(&path) {
                looked.subfolders.push(path.clone());
            }
            if !self.query.matches_name(&name_key(&display_name)) {
                continue;
            }
            let entry = if kind == gio::FileType::SymbolicLink {
                directory::entry_of(&path, self.cancellable)
                    .unwrap_or_else(|_| directory::entry_from_info(path, &info))
            } else {
                directory::entry_from_info(path, &info)
            };
            if self.answers(&entry) {
                found(entry);
            }
        }
        // An archive's `..` is not walked into, nor is anything else no file could be
        // called: it is counted with what could not be read.
        self.unreadable += listing.passed_over().len() as u64;
        crate::remote::learn_titles(titles);
        looked
    }

    /// Whether an entry the name let through answers the rest: its kind, size and date,
    /// then what it holds — read only for a file that is new, or not as it was.
    fn answers(&self, entry: &EntryData) -> bool {
        if !self.query.accepts(entry) {
            return false;
        }
        let Some(matcher) = &self.matcher else {
            return true;
        };
        if self.known.and_then(|known| known.get(&entry.path)).is_some_and(|before| before == entry)
        {
            return true;
        }
        search::file_contains(&entry.path, matcher, self.cancellable)
    }
}

/// Walks the tree under the query's root, depth first, into `progress`, and marks it done
/// at the end — whatever the end.
fn walk(query: &Query, progress: &Progress, cancellable: &gio::Cancellable) {
    let _over = crate::thread_pool::Over(&progress.done);
    let mut walk = Walk::new(query, cancellable, None);
    let mut stack = vec![query.root.clone()];
    while let Some(dir) = stack.pop() {
        if cancellable.is_cancelled() {
            break;
        }
        progress.at.lock().unwrap().clone_from(&dir);
        let looked = walk.folder(&dir, &mut |entry| progress.found.lock().unwrap().push(entry));
        progress.unreadable.store(walk.unreadable, Ordering::Relaxed);
        // Reversed, so the first comes off the stack first.
        stack.extend(looked.subfolders.into_iter().rev());
    }
}

/// What a refresh of results brings.
#[derive(Default)]
struct Again {
    found: Vec<EntryData>,
    /// The folders `found` answers for: those read to the end, and those that are gone.
    read: BTreeSet<PathBuf>,
    /// How many could not be read: nothing is known of what is in them now.
    not_read: u64,
}

/// Looks through `folders` again, each on its own and none below it: a refresh of results.
/// Called off, it stops before the next folder; what it found by then is no answer for the
/// folders it did not come to, and the caller drops it.
///
/// A folder that could not be read this time says nothing of its rows, which stay. Nor does
/// "no such folder" from a server that has been let go of or a disk taken out: every folder
/// there says that, the one that was searched too — so that one is asked before any of them
/// is believed.
fn search_again(
    query: &Query,
    folders: &[PathBuf],
    known: &HashMap<PathBuf, EntryData>,
    cancellable: &gio::Cancellable,
) -> Again {
    let mut walk = Walk::new(query, cancellable, Some(known));
    let mut again = Again::default();
    let mut gone = Vec::new();
    for folder in folders {
        if cancellable.is_cancelled() {
            break;
        }
        let mut found = Vec::new();
        let looked = walk.folder(folder, &mut |entry| found.push(entry));
        if looked.may_hold_more() {
            again.not_read += 1;
        } else if looked.failed.is_some() {
            gone.push(folder.clone());
        } else {
            again.found.append(&mut found);
            again.read.insert(folder.clone());
        }
    }
    if !gone.is_empty() {
        if crate::gfile::leads_to_dir(&query.root, cancellable) {
            again.read.extend(gone);
        } else {
            again.not_read += gone.len() as u64;
        }
    }
    again
}

/// A search started in a panel: what was asked, and what has been found.
///
/// Dropping the last handle stops the walk: a search nobody can see any more is not left
/// running.
pub struct Run {
    pub fields: Fields,
    query: Query,
    /// The recent files rather than a search: the query holds only the folder the panel
    /// was in, which ".." and the line's "×" lead back to.
    recent: bool,
    progress: Arc<Progress>,
    cancellable: gio::Cancellable,
}

impl Run {
    fn start(fields: Fields, query: Query) -> Rc<Run> {
        let progress = Arc::new(Progress::default());
        let cancellable = gio::Cancellable::new();
        let walked = (query.clone(), Arc::clone(&progress), cancellable.clone());
        let spawned = std::thread::Builder::new().name("search".to_string()).spawn(move || {
            let (query, progress, cancellable) = walked;
            walk(&query, &progress, &cancellable);
        });
        if let Err(error) = spawned {
            warn!(%error, "The search could not start");
            progress.done.store(true, Ordering::Release);
        }
        Rc::new(Run { fields, query, recent: false, progress, cancellable })
    }

    /// The recent files, read now, with `root` the folder the panel was in.
    fn recent(root: PathBuf) -> Rc<Run> {
        let progress = Arc::new(Progress::default());
        let cancellable = gio::Cancellable::new();
        let read = Arc::clone(&progress);
        read_recent(move |rows| {
            *read.found.lock().unwrap() = rows;
            read.done.store(true, Ordering::Release);
        });
        let query = Query {
            root,
            masks: Vec::new(),
            text: None,
            min_size: None,
            max_size: None,
            modified_from: None,
            modified_to: None,
            hidden: true,
        };
        Rc::new(Run { fields: Fields::default(), query, recent: true, progress, cancellable })
    }

    pub fn root(&self) -> &Path {
        &self.query.root
    }

    pub fn is_recent(&self) -> bool {
        self.recent
    }

    /// What the back button's menu calls it.
    pub fn label(&self) -> String {
        if self.recent { tr!("Recent files") } else { tr!("Search: {}", self.fields.describe()) }
    }

    fn is_running(&self) -> bool {
        !self.progress.done.load(Ordering::Acquire)
    }

    /// How many it has found, in the list already or not.
    fn found_so_far(&self) -> usize {
        self.progress.found.lock().unwrap().len()
    }

    fn stop(&self) {
        self.cancellable.cancel();
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancellable.cancel();
    }
}

/// One of GTK's recently used files: what its list knows of it, with no disk asked.
struct Used {
    path: PathBuf,
    /// When it was last opened, in unix seconds.
    at: i64,
    name: String,
    content_type: String,
}

/// The files GTK's list of recently used ones holds, on this machine, the latest opened
/// first. Read on the main thread: the manager is GTK's, and it has the list in memory.
///
/// As gvfs's `recent:///` takes them, which is what Nautilus shows: no folders, and none an
/// application marked private — kept off shared lists. When is the entry's last change: an
/// application opening a file again changes that, and leaves the "visited" date as it was —
/// on the developer's list, a file opened today was visited in March.
fn recently_used() -> Vec<Used> {
    let mut used: Vec<Used> = gtk::RecentManager::default()
        .items()
        .into_iter()
        .filter(|info| info.uri().starts_with("file://"))
        .filter(|info| !info.is_private_hint() && info.mime_type() != "inode/directory")
        .filter_map(|info| {
            Some(Used {
                path: gio::File::for_uri(&info.uri()).path()?,
                at: info.modified().to_unix(),
                name: info.display_name().to_string(),
                content_type: info.mime_type().to_string(),
            })
        })
        .collect();
    used.sort_by(|a, b| b.at.cmp(&a.at));
    used
}

/// Whether a recent file is not asked after: one in a far away place, or in the runtime
/// directory, where the document portal's are. A `stat` there waits on a daemon or a server; a
/// FUSE mount held four threads so, for good, and the list never came.
fn unasked(path: &Path) -> bool {
    path.starts_with(glib::user_runtime_dir()) || crate::gfile::is_far(path)
}

/// The rows of the recent files: on this machine's own disks those that are still there,
/// each asked after; on a far one as GTK's list knows it, unasked — no size, and perhaps
/// gone. Off the main thread: each near one is a `stat`.
fn recent_entries(used: Vec<Used>, unasked: impl Fn(&Path) -> bool) -> Vec<EntryData> {
    // Only near ones are asked after, on a thread of the reading's own.
    let nobody = gio::Cancellable::new();
    used.into_iter()
        .filter_map(|used| {
            let mut entry = if unasked(&used.path) {
                as_listed(&used)
            } else {
                // A folder its application wrote down as something else is still a folder.
                directory::entry_of(&used.path, &nobody).ok().filter(|entry| !entry.is_dir)?
            };
            entry.details.used = Some(used.at);
            Some(entry)
        })
        .collect()
}

/// A recent file's row from what GTK's list says of it.
fn as_listed(used: &Used) -> EntryData {
    EntryData {
        sort_key: crate::file_panel::sorting::SortKey::of(&used.name),
        name: used.name.clone(),
        path: used.path.clone(),
        details: crate::file_entry::Details {
            content_type: Some(used.content_type.clone()),
            ..Default::default()
        },
        ..EntryData::default()
    }
}

/// Reads the rows of the recent files on a thread of its own, not the shared pool — a disk
/// of this machine can hang too — and hands them to `done` on the main thread.
fn read_recent(done: impl FnOnce(Vec<EntryData>) + Send + 'static) {
    let used = recently_used();
    let spawned = std::thread::Builder::new().name("recent".to_string()).spawn(move || {
        let rows = recent_entries(used, unasked);
        glib::idle_add_once(move || done(rows));
    });
    if let Err(error) = spawned {
        warn!(%error, "The recent files could not be read");
    }
}

/// Takes `paths` off GTK's list of recently used files; the files stay as they are. Each
/// is looked for by its path, an application having written its URI as it pleased.
pub fn forget_recent(paths: &[PathBuf]) {
    let manager = gtk::RecentManager::default();
    for info in manager.items() {
        let path = gio::File::for_uri(&info.uri()).path();
        if path.is_some_and(|path| paths.contains(&path))
            && let Err(error) = manager.remove_item(&info.uri())
        {
            warn!(uri = %info.uri(), %error, "A recent file stayed on the list");
        }
    }
}

/// Where a found row is, as the folder column writes it: see [`below_root`].
fn folder_text(root: &Path, path: &Path) -> String {
    path.parent().map_or_else(String::new, |parent| below_root(root, parent))
}

/// A folder below the search's root, as the path entry would show it — on Drive by titles
/// — and nothing for the root itself.
fn below_root(root: &Path, folder: &Path) -> String {
    if folder == root {
        return String::new();
    }
    let shown_root = utils::format_path_for_display(root);
    let shown = utils::format_path_for_display(folder);
    match shown.strip_prefix(shown_root.as_str()) {
        Some(below) if folder.starts_with(root) => below.trim_start_matches('/').to_string(),
        _ => shown,
    }
}

/// The line under the results: what was looked for, what has been found, and where the
/// search is or how it ended.
fn status_text(
    asked: &str,
    found: usize,
    running: bool,
    stopped: bool,
    at: &str,
    unreadable: u64,
) -> String {
    let mut parts = vec![asked.to_string(), tr!("Found: {}", found)];
    if running {
        parts.push(if at.is_empty() { tr!("searching…") } else { tr!("searching in {}…", at) });
    } else if stopped {
        parts.push(tr!("stopped"));
    }
    if unreadable > 0 {
        parts.push(tr!(
            "{n} folder could not be read" | "{n} folders could not be read" % unreadable
        ));
    }
    parts.join(" · ")
}

impl FilePanel {
    /// The search button, the results' line and the folder column: wired once, in `setup`.
    pub(super) fn connect_results(&self) {
        let imp = self.imp();
        for button in [imp.search_button.get(), imp.results_edit.get()] {
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_| panel.ask_for_search()
            ));
        }
        imp.results_stop.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| {
                panel.stop_search();
            }
        ));
        imp.results_close.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| {
                let root = panel.current_path();
                panel.navigate_to(&root);
                panel.grab_focus();
            }
        ));

        // Something opened elsewhere, or taken off the list: the recent files show it.
        gtk::RecentManager::default().connect_changed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| {
                if panel.showing_recent() {
                    panel.refresh_results();
                }
            }
        ));

        imp.folder_factory.connect_setup(|_, item| {
            let label = gtk::Label::builder()
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .build();
            label.add_css_class("dim-label");
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                item.set_child(Some(&label));
            }
        });
        imp.folder_factory.connect_bind(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let (Some(entry), Some(label)) = (
                    item.item().and_downcast::<FileEntry>(),
                    item.child().and_downcast::<gtk::Label>(),
                ) else {
                    return;
                };
                let text = if entry.is_parent() {
                    String::new()
                } else {
                    match panel.imp().listing.get() {
                        // Where the item was, as it was put there.
                        Listing::Wastebasket => entry
                            .data()
                            .details
                            .original
                            .as_deref()
                            .and_then(Path::parent)
                            .map(utils::format_path_for_display)
                            .unwrap_or_default(),
                        // From anywhere: the whole of it.
                        Listing::Recent => entry
                            .path()
                            .parent()
                            .map(utils::format_path_for_display)
                            .unwrap_or_default(),
                        _ => folder_text(&panel.current_path(), &entry.path()),
                    }
                };
                label.set_text(&utils::sanitize_string_for_gtk(&text));
            }
        ));
    }

    /// Who opens the search dialog: the window, which this panel cannot reach.
    pub fn set_on_search_callback<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        *self.imp().on_search_callback.borrow_mut() = Some(Box::new(callback));
    }

    fn ask_for_search(&self) {
        if let Some(callback) = self.imp().on_search_callback.borrow().as_ref() {
            callback();
        }
    }

    /// Searches the tree under the query's root and shows what is found here, as it is
    /// found.
    ///
    /// One search at a time in a panel: one still going in its history — the panel having
    /// gone into a folder it found — is stopped, what it found kept.
    pub fn search(&self, fields: Fields, query: Query) {
        self.stop_every_search();
        self.show_results(Run::start(fields, query), true);
        self.grab_focus();
    }

    /// Stops the searches in the panel's history that still go on: what they found is kept.
    pub(super) fn stop_every_search(&self) {
        for place in self.imp().history.borrow().entries() {
            if let Place::Results(run) = place {
                run.stop();
            }
        }
    }

    /// Whether the list holds the results of a search, or the recent files, rather than a
    /// folder's contents.
    pub fn showing_results(&self) -> bool {
        self.imp().results.borrow().is_some()
    }

    /// Whether the list holds the recent files.
    pub fn showing_recent(&self) -> bool {
        self.imp().results.borrow().as_ref().is_some_and(|run| run.is_recent())
    }

    /// Shows the recent files, the latest opened first — or reads them again, when they are
    /// what the panel shows already. ".." and the line's "×" lead back to the folder the
    /// panel was in.
    pub fn show_recent(&self) {
        if self.showing_recent() {
            self.refresh_results();
        } else {
            self.show_results(Run::recent(self.current_path()), true);
        }
        self.grab_focus();
    }

    /// The search the panel shows, and where it started: what the dialog opens with to
    /// change it. Not the recent files: they are no search.
    pub fn shown_search(&self) -> Option<(Fields, PathBuf)> {
        self.imp()
            .results
            .borrow()
            .as_ref()
            .filter(|run| !run.is_recent())
            .map(|run| (run.fields.clone(), run.root().to_path_buf()))
    }

    /// Stops the search the panel shows, if it is still going. Says whether it was.
    pub(super) fn stop_search(&self) -> bool {
        let run = self.imp().results.borrow().clone();
        match run {
            Some(run) if run.is_running() => {
                run.stop();
                true
            }
            _ => false,
        }
    }

    /// Puts the results of `run` where the folder's listing was — a step of the history
    /// when `record`, a new search; not for one the history already holds.
    pub(super) fn show_results(&self, run: Rc<Run>, record: bool) {
        let imp = self.imp();
        self.next_address_generation();
        imp.pending_focus.take();
        imp.pending_keyboard_stays.set(false);
        imp.pending_marks.take();
        self.end_quick_search();
        self.leave_results();
        self.stop_watching();
        // A read still on its way would put the folder back over the results.
        let generation = imp.listing_generation.get().wrapping_add(1);
        imp.listing_generation.set(generation);
        imp.finished_generation.set(generation);
        if let Some(previous) = imp.listing_cancellable.replace(Some(gio::Cancellable::new())) {
            previous.cancel();
        }
        self.set_loading(false);

        let root = run.root().to_path_buf();
        if record {
            imp.history.borrow_mut().add(Place::Results(Rc::clone(&run)));
        }
        self.show_where_it_stands(&root);
        imp.results.replace(Some(Rc::clone(&run)));
        imp.results_taken.set(0);
        imp.store().splice(0, imp.store().n_items(), &[FileEntry::parent_link(&root)]);
        self.sync_listing();
        // The recent files are a place of the dropdown's, and the wastebasket's bar goes
        // with the folder the panel stood in — which may have been the wastebasket.
        self.sync_volume_selection();
        self.sync_wastebasket_bar();
        imp.results_bar.set_visible(true);
        // Read as a folder is, and shown working where a folder is: over the list, once the
        // reading has taken a moment. A search's spinner is its line's: the search goes on
        // while what it found is already in the list.
        if run.recent {
            self.show_reading_recent_after_a_moment(&run);
        }
        self.show_resting_page();
        self.show_sort_in_header();
        let more = self.take_found();
        imp.column_view.scroll_to(0, None, gtk::ListScrollFlags::FOCUS, None);

        // By what was taken, not by asking again: a walk that ended just now has left rows
        // to take and a line that still says it is searching.
        if more {
            let weak = Rc::downgrade(&run);
            let timer = glib::timeout_add_local(
                TAKE_EVERY,
                glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    #[upgrade_or]
                    glib::ControlFlow::Break,
                    move || {
                        let shown = panel.imp().results.borrow().clone();
                        let still = match (shown, weak.upgrade()) {
                            (Some(shown), Some(run)) => Rc::ptr_eq(&shown, &run),
                            _ => false,
                        };
                        if still && panel.take_found() {
                            return glib::ControlFlow::Continue;
                        }
                        // Fired for the last time: the id is spent, and only dropped.
                        if still {
                            panel.imp().results_timer.take();
                        }
                        glib::ControlFlow::Break
                    }
                ),
            );
            imp.results_timer.replace(Some(timer));
        }
    }

    /// Brings the list's spinner up if the recent files `run` is reading are still not in
    /// when the delay is out — as a folder's reading does.
    fn show_reading_recent_after_a_moment(&self, run: &Rc<Run>) {
        let weak = Rc::downgrade(run);
        glib::timeout_add_local_once(
            super::LOADING_HINT_DELAY,
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move || {
                    let shown = panel.imp().results.borrow().clone();
                    let still = match (shown, weak.upgrade()) {
                        (Some(shown), Some(run)) => Rc::ptr_eq(&shown, &run) && run.is_running(),
                        _ => false,
                    };
                    if still {
                        panel.set_loading(true);
                    }
                }
            ),
        );
    }

    /// Takes into the list what the search found since the last time — some of it, when
    /// that is a lot — and says where it is. Whether there is more to come.
    fn take_found(&self) -> bool {
        let imp = self.imp();
        let Some(run) = imp.results.borrow().clone() else {
            return false;
        };
        // Read before the rows, so that what was found just before the end is not left out.
        let running = run.is_running();
        let taken = imp.results_taken.get();
        let (arrivals, left) = run.progress.take(taken, TAKE_AT_MOST);
        let arrivals: Vec<FileEntry> = arrivals.into_iter().map(FileEntry::from_data).collect();
        imp.results_taken.set(taken + arrivals.len());
        imp.store().extend_from_slice(&arrivals);
        self.take_pending_focus();
        let more = running || left > 0;

        let status = if run.recent {
            tr!("Recent files: {}", imp.results_taken.get())
        } else {
            let at = below_root(run.root(), &run.progress.at.lock().unwrap());
            let root = utils::format_path_for_display(run.root());
            // Where it began, the path being no longer in sight.
            let asked = tr!("{} in {}", run.fields.describe(), root);
            status_text(
                &asked,
                imp.results_taken.get(),
                more,
                run.cancellable.is_cancelled(),
                &at,
                run.progress.unreadable.load(Ordering::Relaxed)
                    + run.progress.not_read_again.load(Ordering::Relaxed),
            )
        };
        imp.results_label.set_text(&utils::sanitize_string_for_gtk(&status));
        let spinning = more && !run.recent;
        imp.results_spinner.set_visible(spinning);
        imp.results_spinner.set_spinning(spinning);
        imp.results_icon.set_visible(!spinning);
        if run.recent && !more {
            self.set_loading(false);
        }
        imp.results_icon.set_icon_name(Some(if run.recent {
            "document-open-recent-symbolic"
        } else {
            "system-search-symbolic"
        }));
        imp.results_stop.set_visible(running && !run.recent);
        imp.results_edit.set_visible(!run.recent);
        if !more && !crate::gfile::is_far(run.root()) {
            self.learn_unclaimed_types();
        }
        more
    }

    /// Puts the cursor on the row the panel is waiting to, once the results hold it: the
    /// folder the panel came back from.
    pub(super) fn take_pending_focus(&self) {
        let imp = self.imp();
        let Some(path) = imp.pending_focus.borrow().clone() else {
            return;
        };
        let store = imp.store();
        let there = (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<FileEntry>())
            .any(|row| !row.is_parent() && row.path() == path);
        if there {
            imp.pending_focus.take();
            let take_keyboard = !imp.pending_keyboard_stays.replace(false);
            self.focus_row_of(&path, take_keyboard);
        }
    }

    /// Back to showing folders: the folder column and the results' line go. Called by every
    /// navigation, before it reads the folder it goes to; the search shown is handed back,
    /// for a navigation that fails to put back.
    pub(super) fn leave_results(&self) -> Option<Rc<Run>> {
        let imp = self.imp();
        let run = imp.results.take()?;
        if let Some(timer) = imp.results_timer.take() {
            timer.remove();
        }
        if let Some(refresh) = imp.results_refresh.take() {
            refresh.cancel();
        }
        self.sync_listing();
        self.set_loading(false);
        // The path back in its place first: a stack whose page is hidden picks another
        // of its own accord. Not under the hands of someone typing a path there.
        if !self.address_has_focus() {
            self.show_resting_page();
        }
        imp.results_bar.set_visible(false);
        self.show_sort_in_header();
        Some(run)
    }

    /// Reads again the folders the found rows are in, and merges what answers now: what an
    /// operation took away goes, what it renamed stays if the name still answers.
    pub(super) fn refresh_results(&self) {
        let imp = self.imp();
        let Some(run) = imp.results.borrow().clone() else {
            return;
        };
        if run.recent {
            self.refresh_recent(run);
            return;
        }
        let store = imp.store();
        let rows: Vec<EntryData> = (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<FileEntry>())
            .filter(|row| !row.is_parent())
            .map(|row| row.data().clone())
            .collect();
        let folders: BTreeSet<PathBuf> =
            rows.iter().filter_map(|row| row.path.parent().map(Path::to_path_buf)).collect();
        let known: HashMap<PathBuf, EntryData> =
            rows.into_iter().map(|row| (row.path.clone(), row)).collect();
        let query = run.query.clone();
        let panel = glib::SendWeakRef::from(self.downgrade());
        let weak = crate::thread_pool::Carried::new(Rc::downgrade(&run));
        // Not the run's cancellable: a search the user stopped is still refreshed. One of
        // its own, which the next refresh calls off, and a new search, and leaving the
        // results: a refresh nobody waits for any more is not left reading a server.
        let cancellable = gio::Cancellable::new();
        if let Some(previous) = imp.results_refresh.replace(Some(cancellable.clone())) {
            previous.cancel();
        }

        // A thread of its own, not the pool's: on a server that stopped answering, each
        // refresh — after every F8 in the results, every Ctrl+R — held a thread of the pool
        // for good, and a few of them left no folder anywhere to be read.
        crate::thread_pool::spawn_own("search", move || {
            let folders: Vec<PathBuf> = folders.into_iter().collect();
            let again = search_again(&query, &folders, &known, &cancellable);
            glib::idle_add_once(move || {
                let Some(panel) = panel.upgrade() else { return };
                let shown = panel.imp().results.borrow().clone();
                let still = match (shown, weak.get_ref().upgrade()) {
                    (Some(shown), Some(run)) => Rc::ptr_eq(&shown, &run),
                    _ => false,
                };
                // Called off since: a newer refresh brings the answer.
                if !still || cancellable.is_cancelled() {
                    return;
                }
                panel.merge_entries(again.found, |row| {
                    row.data().path.parent().is_some_and(|parent| again.read.contains(parent))
                });
                let Some(run) = panel.imp().results.borrow().clone() else {
                    return;
                };
                run.progress.not_read_again.store(again.not_read, Ordering::Relaxed);
                panel.keep_rows_as_found();
                // While some of what it found is yet to come into the list, the timer that
                // brings it says the rest.
                if !run.is_running() && panel.imp().results_taken.get() == run.found_so_far() {
                    panel.take_found();
                }
            });
        });
    }

    /// Reads the recent files again, and merges them: a file opened since comes in, one
    /// taken off the list goes, and the marks and the cursor stay.
    fn refresh_recent(&self, run: Rc<Run>) {
        let panel = glib::SendWeakRef::from(self.downgrade());
        let weak = crate::thread_pool::Carried::new(Rc::downgrade(&run));
        read_recent(move |fresh| {
            let Some(panel) = panel.upgrade() else { return };
            let shown = panel.imp().results.borrow().clone();
            let still = match (shown, weak.get_ref().upgrade()) {
                (Some(shown), Some(run)) => Rc::ptr_eq(&shown, &run),
                _ => false,
            };
            if still {
                panel.merge_entries(fresh, |_| true);
                panel.keep_rows_as_found();
                panel.take_found();
            }
        });
    }

    /// Makes the rows, which a refresh has just changed, the record of what the search found
    /// and the list has taken: see [`Progress::keep`]. While the search went on they were not,
    /// and a file deleted meanwhile was back on coming back to the results.
    fn keep_rows_as_found(&self) {
        let imp = self.imp();
        let Some(run) = imp.results.borrow().clone() else {
            return;
        };
        let store = imp.store();
        let rows: Vec<EntryData> = (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<FileEntry>())
            .filter(|row| !row.is_parent())
            .map(|row| row.data().clone())
            .collect();
        // Before the record is changed: over, the walk has written all it found.
        let running = run.is_running();
        let taken = imp.results_taken.replace(rows.len());
        run.progress.keep(taken, rows, running);
    }

    /// Reads a folder typed into the search dialog against where this panel stands, as the
    /// path entry reads one, and answers with the folder or why it is not one.
    ///
    /// Nothing is answered once `cancellable` is cancelled.
    pub fn folder_for(
        &self,
        text: &str,
        cancellable: &gio::Cancellable,
        answer: impl FnOnce(Result<PathBuf, String>) + 'static,
    ) {
        if text.trim().is_empty() {
            answer(Ok(self.current_path()));
            return;
        }
        match self.interpret_typed(text) {
            None => answer(Ok(self.current_path())),
            Some(crate::location::Target::Remote { uri, .. }) => {
                answer(Err(tr!("Connect to \"{}\" first", uri)))
            }
            Some(crate::location::Target::Local(path)) => {
                let cancellable = cancellable.clone();
                glib::spawn_future_local(async move {
                    let (asked, given) = (path.clone(), cancellable.clone());
                    let kind = gio::spawn_blocking(move || {
                        crate::gfile::query(&asked, true, &given).map(|info| info.kind)
                    })
                    .await;
                    if cancellable.is_cancelled() {
                        return;
                    }
                    let shown = utils::format_path_for_display(&path);
                    answer(match kind {
                        Ok(Ok(crate::gfile::Kind::Dir)) => Ok(path),
                        Ok(Ok(_)) => Err(tr!("Not a folder: {}", shown)),
                        _ => Err(tr!("Not found: {}", shown)),
                    });
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn query(root: &Path, fields: Fields) -> Query {
        fields.query(root.to_path_buf(), &glib::DateTime::now_local().unwrap()).unwrap()
    }

    fn named(names: &str) -> Fields {
        Fields { names: names.to_string(), ..Fields::default() }
    }

    /// The names found, below the root, sorted.
    fn found(query: &Query) -> Vec<String> {
        let progress = Progress::default();
        walk(query, &progress, &gio::Cancellable::new());
        assert!(progress.done.load(Ordering::Acquire));
        let mut names: Vec<String> = progress
            .found
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.path.strip_prefix(&query.root).unwrap().display().to_string())
            .collect();
        names.sort();
        names
    }

    /// A refresh while the search goes on: what it brought in before the search gave it is not
    /// in the list twice, what it took away does not come back, and the rest still comes.
    #[test]
    fn a_refresh_in_the_middle_of_a_search_doubles_nothing() {
        let entry = |name: &str| EntryData {
            name: name.to_owned(),
            path: Path::new("/d").join(name),
            ..EntryData::default()
        };
        let names = |entries: &[EntryData]| -> Vec<String> {
            entries.iter().map(|entry| entry.name.clone()).collect()
        };
        let progress = Progress::default();
        let find = |name: &str| progress.found.lock().unwrap().push(entry(name));
        for name in ["a", "b", "c", "d"] {
            find(name);
        }
        let (first, left) = progress.take(0, 2);
        assert_eq!((names(&first), left), (vec!["a".to_owned(), "b".to_owned()], 2));

        // "a" was deleted, and reading the folder again gave "c" and "e" with the rest of it.
        progress.keep(2, ["b", "c", "e"].map(entry).to_vec(), true);
        find("e");
        find("f");
        let (next, left) = progress.take(3, 10);
        assert_eq!((names(&next), left), (vec!["d".to_owned(), "f".to_owned()], 0));
        assert_eq!(names(&progress.found.lock().unwrap()), ["b", "c", "e", "d", "f"]);
        // Nothing found since, and the end told by the count.
        assert_eq!(progress.take(5, 10).1, 0);

        // Come back to through the history, the list takes the record from its start: all of it.
        assert_eq!(names(&progress.take(0, 10).0), ["b", "c", "e", "d", "f"]);
        // In parts too, and what the walk comes to again is still passed over.
        find("c");
        find("g");
        assert_eq!(names(&progress.take(0, 2).0), ["b", "c"]);
        assert_eq!(names(&progress.take(2, 10).0), ["e", "d", "f", "g"]);
        assert_eq!(names(&progress.found.lock().unwrap()), ["b", "c", "e", "d", "f", "g"]);

        // Over, and refreshed with not all of it taken: the rest is still to come.
        progress.keep(4, ["b", "c"].map(entry).to_vec(), false);
        assert_eq!(names(&progress.take(2, 10).0), ["f", "g"]);
    }

    fn tree() -> tempfile::TempDir {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("src/deep")).unwrap();
        fs::create_dir_all(tmp.path().join(".git")).unwrap();
        fs::write(tmp.path().join("main.rs"), "fn main() {}").unwrap();
        fs::write(tmp.path().join("src/lib.rs"), "pub fn needle() {}").unwrap();
        fs::write(tmp.path().join("src/deep/notes.txt"), "a NEEDLE in here").unwrap();
        fs::write(tmp.path().join(".git/config.rs"), "needle").unwrap();
        fs::write(tmp.path().join(".hidden.rs"), "").unwrap();
        tmp
    }

    #[test]
    fn names_are_found_at_every_depth() {
        let tmp = tree();
        assert_eq!(found(&query(tmp.path(), named("*.rs"))), ["main.rs", "src/lib.rs"]);
        assert_eq!(found(&query(tmp.path(), named("deep"))), ["src/deep"]);
    }

    #[test]
    fn hidden_ones_are_left_out_and_not_walked_into_unless_asked_for() {
        let tmp = tree();
        let fields = Fields { hidden: true, ..named("*.rs") };
        assert_eq!(
            found(&query(tmp.path(), fields)),
            [".git/config.rs", ".hidden.rs", "main.rs", "src/lib.rs"]
        );
    }

    #[test]
    fn text_is_looked_for_in_files_only() {
        let tmp = tree();
        let fields = Fields { text: "needle".to_string(), ..Fields::default() };
        assert_eq!(found(&query(tmp.path(), fields)), ["src/deep/notes.txt", "src/lib.rs"]);
        let exact =
            Fields { text: "needle".to_string(), case_sensitive: true, ..Fields::default() };
        assert_eq!(found(&query(tmp.path(), exact)), ["src/lib.rs"]);
    }

    /// A search begun in a far away place — rclone's, NFS's — reads it aside, and finds what it
    /// always does.
    #[test]
    fn a_far_folder_is_searched_as_a_near_one() {
        let tmp = tree();
        let _far = crate::mounts::pretended::mounted_at(tmp.path());
        assert_eq!(found(&query(tmp.path(), named("*.rs"))), ["main.rs", "src/lib.rs"]);
        let fields = Fields { text: "needle".to_string(), ..Fields::default() };
        assert_eq!(found(&query(tmp.path(), fields)), ["src/deep/notes.txt", "src/lib.rs"]);
    }

    /// A server mounted in the tree is found by its name and not gone into; one that says nothing
    /// used to hold the search there for good.
    #[test]
    fn a_silent_server_in_the_tree_does_not_hold_the_search() {
        let tmp = tree();
        std::fs::create_dir(tmp.path().join("src/server")).unwrap();
        std::fs::write(tmp.path().join("src/server/far.rs"), "needle").unwrap();
        std::os::unix::fs::symlink("server/far.rs", tmp.path().join("src/link.rs")).unwrap();
        let _silent = crate::mounts::pretended::silent_at(&tmp.path().join("src/server"));

        let look = |fields: Fields| {
            let (query, cancellable) = (query(tmp.path(), fields), gio::Cancellable::new());
            let mut found = Vec::new();
            Walk::new(&query, &cancellable, None)
                .folder(&tmp.path().join("src"), &mut |entry| found.push(entry.name));
            found.sort();
            found
        };
        assert_eq!(look(named("*.rs")), ["lib.rs", "link.rs"]);
        // Silent for the whole of the wait already: it is not waited for again.
        let began = std::time::Instant::now();
        assert_eq!(look(named("ser*")), ["server"]);
        assert!(began.elapsed() < FAR_ENTRY_WAIT, "{:?}", began.elapsed());
        // By its name alone it answers no question about what is in it, nor is it read.
        assert_eq!(look(Fields { text: "needle".to_owned(), ..Fields::default() }), ["lib.rs"]);
    }

    /// A FIFO among the files is passed over, not opened: `open` waited for a writer for
    /// ever, and the search with it. On a thread of its own, so that a wait fails the test.
    #[test]
    fn a_text_search_passes_a_fifo_over() {
        let tmp = tree();
        let fifo = tmp.path().join("src/pipe.txt");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid, NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
        let fields = Fields { text: "needle".to_string(), ..Fields::default() };
        let asked = query(tmp.path(), fields);
        let (done, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(found(&asked)).ok());
        let names = answer
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the search waited on the FIFO");
        assert_eq!(names, ["src/deep/notes.txt", "src/lib.rs"]);
    }

    #[test]
    fn a_link_to_a_folder_is_found_but_not_walked_into() {
        let tmp = tree();
        std::os::unix::fs::symlink(tmp.path().join("src"), tmp.path().join("src-link")).unwrap();
        assert_eq!(found(&query(tmp.path(), named("*.rs"))), ["main.rs", "src/lib.rs"]);
        let links = found(&query(tmp.path(), named("src*")));
        assert_eq!(links, ["src", "src-link"]);
    }

    #[test]
    fn a_folder_that_cannot_be_read_is_counted() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tree();
        let locked = tmp.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("inside.rs"), "").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it anyway: then there is nothing to count.
        let readable = fs::read_dir(&locked).is_ok();

        let progress = Progress::default();
        walk(&query(tmp.path(), named("*.rs")), &progress, &gio::Cancellable::new());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert_eq!(progress.unreadable.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn a_stopped_search_ends_and_is_done() {
        let tmp = tree();
        let progress = Progress::default();
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        walk(&query(tmp.path(), named("*")), &progress, &cancellable);
        assert!(progress.done.load(Ordering::Acquire));
        assert!(progress.found.lock().unwrap().is_empty());
    }

    #[test]
    fn the_kernels_trees_and_the_runtime_directory_are_left_alone_unless_the_search_starts_there() {
        let runtime = Path::new("/run/user/1000");
        let from_root = skipped_places(Path::new("/"), Some(runtime), &[]);
        for place in ["/proc", "/sys", "/dev", "/run/user/1000"] {
            assert!(from_root.contains(&PathBuf::from(place)), "{place}");
        }
        let inside =
            skipped_places(Path::new("/run/user/1000/gvfs/sftp:host=a"), Some(runtime), &[]);
        assert!(!inside.contains(&PathBuf::from("/run/user/1000")));
        assert!(inside.contains(&PathBuf::from("/proc")));
        assert!(
            skipped_places(Path::new("/proc/1"), None, &[])
                .iter()
                .all(|place| place != Path::new("/proc"))
        );
    }

    #[test]
    fn a_search_as_the_administrator_skips_the_same_places() {
        let Some(root) = crate::admin::path_of(Path::new("/")) else { return };
        let runtime = Path::new("/run/user/1000");
        let skipped = skipped_places(&root, Some(runtime), &[PathBuf::from("/home/u/projects")]);
        for place in ["/proc", "/sys", "/dev", "/run/user/1000", "/home/u/projects"] {
            assert!(skipped.contains(&crate::admin::path_of(Path::new(place)).unwrap()), "{place}");
        }
    }

    /// ...and does not walk into them: read through gvfs, a folder told only which places they
    /// were, and `/proc` was searched to its end.
    #[test]
    fn a_folder_read_through_gvfs_does_not_lead_into_the_skipped_places() {
        let tmp = tree();
        let query = query(tmp.path(), named(""));
        let cancellable = gio::Cancellable::new();
        let mut walk = Walk::new(&query, &cancellable, None);
        walk.skipped = vec![tmp.path().join("src")];

        let looked = walk.remote_folder(tmp.path(), &mut |_| {});

        assert!(looked.failed.is_none());
        assert!(!looked.subfolders.contains(&tmp.path().join("src")), "{:?}", looked.subfolders);
    }

    #[test]
    fn far_mounts_are_left_alone_unless_the_search_starts_in_one() {
        let far = ["/home/u/projects", "/home/u/My Drive", "/mnt/nfs", "/proc/sys/fs/binfmt_misc"]
            .map(PathBuf::from);
        let from_home = skipped_places(Path::new("/home/u"), None, &far);
        assert!(from_home.contains(&PathBuf::from("/home/u/projects")));
        let inside = skipped_places(Path::new("/home/u/projects/project"), None, &far);
        assert!(!inside.contains(&PathBuf::from("/home/u/projects")));
        assert!(inside.contains(&PathBuf::from("/home/u/My Drive")));
    }

    #[test]
    fn the_runtime_directory_is_not_walked_into_from_above() {
        let tmp = tree();
        let runtime = tmp.path().join("src");
        let query = query(tmp.path(), named("*.rs"));
        let cancellable = gio::Cancellable::new();
        let mut walk = Walk::new(&query, &cancellable, None);
        walk.skipped = skipped_places(tmp.path(), Some(&runtime), &[]);
        let looked = walk.folder(tmp.path(), &mut |_| {});
        assert!(!looked.subfolders.contains(&runtime));
    }

    #[test]
    fn searching_again_reads_only_the_folders_given_and_none_below() {
        let tmp = tree();
        let query = query(tmp.path(), named("*"));
        let again = search_again(
            &query,
            &[tmp.path().join("src")],
            &HashMap::new(),
            &gio::Cancellable::new(),
        );
        let mut names: Vec<String> = again.found.iter().map(|entry| entry.name.clone()).collect();
        names.sort();
        assert_eq!(names, ["deep", "lib.rs"]);
    }

    /// A refresh called off reads no further folder: the next one brings the answer.
    #[test]
    fn searching_again_called_off_reads_nothing_more() {
        let tmp = tree();
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        let again = search_again(
            &query(tmp.path(), named("*")),
            &[tmp.path().join("src")],
            &HashMap::new(),
            &cancellable,
        );
        assert!(again.found.is_empty() && again.read.is_empty(), "{:?}", again.found);
    }

    /// The rows of a search, as a refresh takes them: those known, and the folders they are in.
    fn rows_of(query: &Query) -> (HashMap<PathBuf, EntryData>, Vec<PathBuf>) {
        let progress = Progress::default();
        walk(query, &progress, &crate::gfile::never());
        let known: HashMap<PathBuf, EntryData> =
            progress.found.into_inner().unwrap().into_iter().map(|e| (e.path.clone(), e)).collect();
        let folders: BTreeSet<PathBuf> =
            known.keys().filter_map(|path| path.parent().map(Path::to_path_buf)).collect();
        (known, folders.into_iter().collect())
    }

    /// The rows of a folder that could not be read this time went from the list, though the
    /// files were there: a refresh of a search on a server just as the network came back.
    #[test]
    fn a_folder_that_could_not_be_read_again_answers_for_none_of_its_rows() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tree();
        let src = tmp.path().join("src");
        let query = query(tmp.path(), named("*.rs"));
        let (known, folders) = rows_of(&query);
        assert_eq!(folders, [tmp.path().to_path_buf(), src.clone()]);

        fs::set_permissions(&src, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it anyway: then there is nothing to see.
        let readable = fs::read_dir(&src).is_ok();
        let again = search_again(&query, &folders, &known, &crate::gfile::never());
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
        if readable {
            return;
        }
        assert_eq!(again.read.into_iter().collect::<Vec<_>>(), [tmp.path()]);
        assert_eq!(again.not_read, 1);
    }

    /// Its names could be read and nothing about the files: they are there, as they were.
    #[test]
    fn a_file_nothing_could_be_learned_of_keeps_its_row() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tree();
        let src = tmp.path().join("src");
        let query = query(tmp.path(), named("lib.rs"));
        let (known, folders) = rows_of(&query);
        fs::set_permissions(&src, fs::Permissions::from_mode(0o444)).unwrap();
        let again = search_again(&query, &folders, &known, &crate::gfile::never());
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
        let paths: Vec<PathBuf> = again.found.into_iter().map(|entry| entry.path).collect();
        assert_eq!(paths, [src.join("lib.rs")]);
    }

    /// "No such folder" is believed while the folder that was searched is there: from a server
    /// let go of, a disk taken out, every folder says so.
    #[test]
    fn a_folder_is_gone_only_while_the_one_searched_is_there() {
        let tmp = tree();
        let root = tmp.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::rename(tmp.path().join("src"), root.join("src")).unwrap();
        let query = query(&root, named("*.rs"));
        let (known, folders) = rows_of(&query);
        assert_eq!(folders, [root.join("src")]);

        fs::rename(&root, tmp.path().join("away")).unwrap();
        let again = search_again(&query, &folders, &known, &crate::gfile::never());
        assert!(again.read.is_empty(), "{:?}", again.read);
        assert_eq!(again.not_read, 1);

        fs::create_dir(&root).unwrap();
        let again = search_again(&query, &folders, &known, &crate::gfile::never());
        assert_eq!(again.read.into_iter().collect::<Vec<_>>(), folders);
        assert_eq!((again.found.len(), again.not_read), (0, 0));
    }

    #[test]
    fn a_file_known_to_hold_the_text_is_not_read_again_while_it_is_as_it_was() {
        let tmp = tree();
        fs::write(tmp.path().join("src/plain.rs"), "nothing to see").unwrap();
        let src = [tmp.path().join("src")];
        let cancellable = gio::Cancellable::new();
        // As a search that found it would have known it.
        let known: HashMap<PathBuf, EntryData> = search_again(
            &query(tmp.path(), named("plain.rs")),
            &src,
            &HashMap::new(),
            &cancellable,
        )
        .found
        .into_iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect();
        let text = query(tmp.path(), Fields { text: "needle".to_string(), ..Fields::default() });
        let names = |again: Again| {
            let mut names: Vec<String> = again.found.into_iter().map(|entry| entry.name).collect();
            names.sort();
            names
        };
        assert_eq!(names(search_again(&text, &src, &known, &cancellable)), ["lib.rs", "plain.rs"]);
        // Changed, it is read — and does not hold it.
        fs::write(tmp.path().join("src/plain.rs"), "still nothing to see here").unwrap();
        assert_eq!(names(search_again(&text, &src, &known, &cancellable)), ["lib.rs"]);
    }

    #[test]
    fn the_folder_column_says_where_below_the_root() {
        let root = Path::new("/home/u/project");
        assert_eq!(folder_text(root, Path::new("/home/u/project/a.rs")), "");
        assert_eq!(folder_text(root, Path::new("/home/u/project/src/app/a.rs")), "src/app");
        assert_eq!(folder_text(Path::new("/"), Path::new("/etc/hosts")), "etc");
    }

    #[test]
    fn the_status_says_what_was_found_and_how_it_ended() {
        assert_eq!(
            status_text("*.rs", 3, true, false, "src", 0),
            "*.rs · Found: 3 · searching in src…"
        );
        assert_eq!(status_text("*.rs", 0, true, false, "", 0), "*.rs · Found: 0 · searching…");
        assert_eq!(status_text("*.rs", 3, false, true, "src", 0), "*.rs · Found: 3 · stopped");
        assert_eq!(
            status_text("*.rs", 5, false, false, "", 2),
            "*.rs · Found: 5 · 2 folders could not be read"
        );
    }
}
