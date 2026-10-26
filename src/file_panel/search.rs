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
use std::collections::{BTreeSet, HashMap};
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

use super::directory::{self, Owners};
use super::history::Place;
use super::FilePanel;

/// How often what the search found is taken into the list.
const TAKE_EVERY: Duration = Duration::from_millis(100);
/// How much of it at a time: a walk over a warm disk finds tens of thousands a second, and
/// taking them in costs the main thread ~20 µs a row — the window would stop for a second.
const TAKE_AT_MOST: usize = 2000;

/// Where a search does not go unless it starts there: the kernel's own trees; the runtime
/// directory, which holds every gvfs mount — servers — and the document portal's; and
/// `mounts` of a kind that is far away (see [`far_mounts`]). A search in an administrator's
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

/// The mount points in `mounts` — `/proc/self/mounts` — whose files are far away: every
/// FUSE filesystem (rclone, sshfs, a monorepo fetched on demand), the network's own, and
/// autofs, which mounts whatever is entered. A search from the home folder went into an
/// FUSE mount there and did not come back; `find -xdev` had not gone in.
fn far_mounts(mounts: &str) -> Vec<PathBuf> {
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let (_device, point, kind) = (fields.next()?, fields.next()?, fields.next()?);
            let far = kind == "fuse"
                || kind.starts_with("fuse.")
                || matches!(
                    kind,
                    "nfs"
                        | "nfs4"
                        | "cifs"
                        | "smb3"
                        | "smbfs"
                        | "autofs"
                        | "9p"
                        | "ceph"
                        | "glusterfs"
                        | "afs"
                );
            far.then(|| PathBuf::from(unescape_mount_field(point)))
        })
        .collect()
}

/// A field of `/proc/self/mounts`, where a space, a tab, a newline and a backslash are
/// written as three octal digits after a backslash.
fn unescape_mount_field(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut rest = field;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let code = rest
            .get(at + 1..at + 4)
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        match code {
            Some(byte) => {
                out.push(char::from(byte));
                rest = &rest[at + 4..];
            }
            None => {
                out.push('\\');
                rest = &rest[at + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// What a search has found so far: written by the thread that walks, read by the panel.
#[derive(Default)]
pub(super) struct Progress {
    found: Mutex<Vec<EntryData>>,
    /// The folder being read.
    at: Mutex<PathBuf>,
    /// Folders that could not be listed.
    unreadable: AtomicU64,
    done: AtomicBool,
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
                &far_mounts(&std::fs::read_to_string("/proc/self/mounts").unwrap_or_default()),
            ),
            owners: Owners::default(),
            cancellable,
            known,
            unreadable: 0,
        }
    }

    /// Looks through one folder: what in it answers goes to `found`, and its subfolders
    /// come back to be looked through.
    fn folder(&mut self, dir: &Path, found: &mut dyn FnMut(EntryData)) -> Vec<PathBuf> {
        if crate::remote::is_remote(dir) {
            self.remote_folder(dir, found)
        } else {
            self.local_folder(dir, found)
        }
    }

    fn local_folder(&mut self, dir: &Path, found: &mut dyn FnMut(EntryData)) -> Vec<PathBuf> {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            self.unreadable += 1;
            return Vec::new();
        };
        let mut subfolders = Vec::new();
        for dir_entry in read_dir.flatten() {
            if self.cancellable.is_cancelled() {
                break;
            }
            let name = dir_entry.file_name();
            let name = name.to_string_lossy();
            if !self.query.hidden && utils::is_hidden_name(&name) {
                continue;
            }
            // The kind readdir gives, with no stat: a link to a folder is a link, and is
            // not walked into.
            let Ok(kind) = dir_entry.file_type() else {
                continue;
            };
            let path = dir_entry.path();
            if kind.is_dir() && !self.skipped.contains(&path) {
                subfolders.push(path);
            }
            if !self.query.matches_name(&name_key(&name)) {
                continue;
            }
            let Ok(entry) = directory::read_entry(&dir_entry, &mut self.owners) else {
                continue;
            };
            if self.answers(&entry) {
                found(entry);
            }
        }
        subfolders
    }

    /// A folder on a server, in one enumeration. Asked without following links, so that a
    /// link to a folder is not walked into; a link that answers by name is asked again,
    /// following, for what it stands for — one round trip, for a match only.
    fn remote_folder(&mut self, dir: &Path, found: &mut dyn FnMut(EntryData)) -> Vec<PathBuf> {
        let enumerator = match crate::gfile::file(dir).enumerate_children(
            directory::REMOTE_ATTRIBUTES,
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            Some(self.cancellable),
        ) {
            Ok(enumerator) => enumerator,
            Err(_) => {
                self.unreadable += 1;
                return Vec::new();
            }
        };
        let mut subfolders = Vec::new();
        let mut titles = Vec::new();
        loop {
            let info = match enumerator.next_file(Some(self.cancellable)) {
                Ok(Some(info)) => info,
                Ok(None) => break,
                Err(_) => {
                    self.unreadable += 1;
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
            if kind == gio::FileType::Directory {
                subfolders.push(path.clone());
            }
            if !self.query.matches_name(&name_key(&display_name)) {
                continue;
            }
            let entry = if kind == gio::FileType::SymbolicLink {
                directory::entry_of(&path)
                    .unwrap_or_else(|_| directory::entry_from_info(path, &info))
            } else {
                directory::entry_from_info(path, &info)
            };
            if self.answers(&entry) {
                found(entry);
            }
        }
        crate::remote::learn_titles(titles);
        subfolders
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
        if self
            .known
            .and_then(|known| known.get(&entry.path))
            .is_some_and(|before| before == entry)
        {
            return true;
        }
        search::file_contains(&entry.path, matcher, self.cancellable)
    }
}

/// Walks the tree under the query's root, depth first, into `progress`, and marks it done
/// at the end — whatever the end.
fn walk(query: &Query, progress: &Progress, cancellable: &gio::Cancellable) {
    let mut walk = Walk::new(query, cancellable, None);
    let mut stack = vec![query.root.clone()];
    while let Some(dir) = stack.pop() {
        if cancellable.is_cancelled() {
            break;
        }
        progress.at.lock().unwrap().clone_from(&dir);
        let subfolders = walk.folder(&dir, &mut |entry| {
            progress.found.lock().unwrap().push(entry)
        });
        progress
            .unreadable
            .store(walk.unreadable, Ordering::Relaxed);
        // Reversed, so the first comes off the stack first.
        stack.extend(subfolders.into_iter().rev());
    }
    progress.done.store(true, Ordering::Release);
}

/// Looks through `folders` again, each on its own and none below it: a refresh of results.
fn search_again(
    query: &Query,
    folders: &[PathBuf],
    known: &HashMap<PathBuf, EntryData>,
    cancellable: &gio::Cancellable,
) -> Vec<EntryData> {
    let mut walk = Walk::new(query, cancellable, Some(known));
    let mut found = Vec::new();
    for folder in folders {
        walk.folder(folder, &mut |entry| found.push(entry));
    }
    found
}

/// A search started in a panel: what was asked, and what has been found.
///
/// Dropping the last handle stops the walk: a search nobody can see any more is not left
/// running.
pub struct Run {
    pub fields: Fields,
    query: Query,
    progress: Arc<Progress>,
    cancellable: gio::Cancellable,
}

impl Run {
    fn start(fields: Fields, query: Query) -> Rc<Run> {
        let progress = Arc::new(Progress::default());
        let cancellable = gio::Cancellable::new();
        let walked = (query.clone(), Arc::clone(&progress), cancellable.clone());
        let spawned = std::thread::Builder::new()
            .name("search".to_string())
            .spawn(move || {
                let (query, progress, cancellable) = walked;
                walk(&query, &progress, &cancellable);
            });
        if let Err(error) = spawned {
            warn!(%error, "The search could not start");
            progress.done.store(true, Ordering::Release);
        }
        Rc::new(Run {
            fields,
            query,
            progress,
            cancellable,
        })
    }

    pub fn root(&self) -> &Path {
        &self.query.root
    }

    fn is_running(&self) -> bool {
        !self.progress.done.load(Ordering::Acquire)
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

/// Where a found row is, as the folder column writes it: see [`below_root`].
fn folder_text(root: &Path, path: &Path) -> String {
    path.parent()
        .map_or_else(String::new, |parent| below_root(root, parent))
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
        parts.push(if at.is_empty() {
            tr!("searching…")
        } else {
            tr!("searching in {}…", at)
        });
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
                    folder_text(&panel.current_path(), &entry.path())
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
        for place in self.imp().history.borrow().entries() {
            if let Place::Results(run) = place {
                run.stop();
            }
        }
        self.show_results(Run::start(fields, query), true);
        self.grab_focus();
    }

    /// Whether the list holds the results of a search rather than a folder's contents.
    pub fn showing_results(&self) -> bool {
        self.imp().results.borrow().is_some()
    }

    /// The search the panel shows, and where it started: what the dialog opens with to
    /// change it.
    pub fn shown_search(&self) -> Option<(Fields, PathBuf)> {
        self.imp()
            .results
            .borrow()
            .as_ref()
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
        imp.address_generation
            .set(imp.address_generation.get().wrapping_add(1));
        imp.pending_focus.take();
        self.end_quick_search();
        self.leave_results();
        self.stop_watching();
        // A read still on its way would put the folder back over the results.
        let generation = imp.listing_generation.get().wrapping_add(1);
        imp.listing_generation.set(generation);
        imp.finished_generation.set(generation);
        if let Some(previous) = imp
            .listing_cancellable
            .replace(Some(gio::Cancellable::new()))
        {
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
        imp.store()
            .splice(0, imp.store().n_items(), &[FileEntry::parent_link(&root)]);
        imp.folder_column.set_visible(true);
        imp.results_bar.set_visible(true);
        self.show_resting_page();
        self.show_sort_in_header();
        let more = self.take_found();
        imp.column_view
            .scroll_to(0, None, gtk::ListScrollFlags::FOCUS, None);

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
        let (arrivals, left): (Vec<FileEntry>, usize) = {
            let found = run.progress.found.lock().unwrap();
            let start = taken.min(found.len());
            let end = (start + TAKE_AT_MOST).min(found.len());
            let arrivals = found[start..end]
                .iter()
                .cloned()
                .map(FileEntry::from_data)
                .collect();
            (arrivals, found.len() - end)
        };
        imp.results_taken.set(taken + arrivals.len());
        imp.store().extend_from_slice(&arrivals);
        self.take_pending_focus();
        let more = running || left > 0;

        let at = below_root(run.root(), &run.progress.at.lock().unwrap());
        // Where it began, the path being no longer in sight.
        let asked = tr!(
            "{} in {}",
            run.fields.describe(),
            utils::format_path_for_display(run.root())
        );
        let status = status_text(
            &asked,
            imp.results_taken.get(),
            more,
            run.cancellable.is_cancelled(),
            &at,
            run.progress.unreadable.load(Ordering::Relaxed),
        );
        imp.results_label
            .set_text(&utils::sanitize_string_for_gtk(&status));
        imp.results_spinner.set_visible(more);
        imp.results_spinner.set_spinning(more);
        imp.results_icon.set_visible(!more);
        imp.results_stop.set_visible(running);
        if !more && directory::reading_is_local(run.root()) {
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
            self.focus_row_of(&path);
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
        imp.folder_column.set_visible(false);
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
        let store = imp.store();
        let rows: Vec<EntryData> = (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<FileEntry>())
            .filter(|row| !row.is_parent())
            .map(|row| row.data().clone())
            .collect();
        let folders: BTreeSet<PathBuf> = rows
            .iter()
            .filter_map(|row| row.path.parent().map(Path::to_path_buf))
            .collect();
        let known: HashMap<PathBuf, EntryData> = rows
            .into_iter()
            .map(|row| (row.path.clone(), row))
            .collect();
        let query = run.query.clone();
        let panel = glib::thread_guard::ThreadGuard::new(self.clone());
        let weak = glib::thread_guard::ThreadGuard::new(Rc::downgrade(&run));

        crate::thread_pool::spawn(move || {
            let folders: Vec<PathBuf> = folders.into_iter().collect();
            // Not the run's cancellable: a search the user stopped is still refreshed.
            let fresh = search_again(&query, &folders, &known, &gio::Cancellable::new());
            glib::idle_add_once(move || {
                let panel = panel.get_ref();
                let shown = panel.imp().results.borrow().clone();
                let still = match (shown, weak.get_ref().upgrade()) {
                    (Some(shown), Some(run)) => Rc::ptr_eq(&shown, &run),
                    _ => false,
                };
                if !still {
                    return;
                }
                let read: BTreeSet<PathBuf> = folders.into_iter().collect();
                panel.merge_entries(fresh, |row| {
                    row.data()
                        .path
                        .parent()
                        .is_some_and(|parent| read.contains(parent))
                });
                if !panel
                    .imp()
                    .results
                    .borrow()
                    .as_ref()
                    .is_some_and(|run| run.is_running())
                {
                    // Done: what the list holds now is what the search found.
                    panel.keep_rows_as_found();
                }
            });
        });
    }

    /// Makes the rows the record of a finished search, so that the list built from it again
    /// is the list as it is now.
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
        imp.results_taken.set(rows.len());
        *run.progress.found.lock().unwrap() = rows;
    }

    /// Reads a folder typed into the search dialog against where this panel stands, as the
    /// path entry reads one, and answers with the folder or why it is not one.
    pub fn folder_for(&self, text: &str, answer: impl FnOnce(Result<PathBuf, String>) + 'static) {
        let text = text.trim();
        if text.is_empty() {
            answer(Ok(self.current_path()));
            return;
        }
        match self.interpret_typed(text) {
            None => answer(Ok(self.current_path())),
            Some(crate::location::Target::Remote { uri, .. }) => {
                answer(Err(tr!("Connect to \"{}\" first", uri)))
            }
            Some(crate::location::Target::Local(path)) => {
                glib::spawn_future_local(async move {
                    let asked = path.clone();
                    let kind = gio::spawn_blocking(move || {
                        crate::gfile::query(&asked, true, None).map(|info| info.kind)
                    })
                    .await;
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
        fields
            .query(root.to_path_buf(), &glib::DateTime::now_local().unwrap())
            .unwrap()
    }

    fn named(names: &str) -> Fields {
        Fields {
            names: names.to_string(),
            ..Fields::default()
        }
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
            .map(|entry| {
                entry
                    .path
                    .strip_prefix(&query.root)
                    .unwrap()
                    .display()
                    .to_string()
            })
            .collect();
        names.sort();
        names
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
        assert_eq!(
            found(&query(tmp.path(), named("*.rs"))),
            ["main.rs", "src/lib.rs"]
        );
        assert_eq!(found(&query(tmp.path(), named("deep"))), ["src/deep"]);
    }

    #[test]
    fn hidden_ones_are_left_out_and_not_walked_into_unless_asked_for() {
        let tmp = tree();
        let fields = Fields {
            hidden: true,
            ..named("*.rs")
        };
        assert_eq!(
            found(&query(tmp.path(), fields)),
            [".git/config.rs", ".hidden.rs", "main.rs", "src/lib.rs"]
        );
    }

    #[test]
    fn text_is_looked_for_in_files_only() {
        let tmp = tree();
        let fields = Fields {
            text: "needle".to_string(),
            ..Fields::default()
        };
        assert_eq!(
            found(&query(tmp.path(), fields)),
            ["src/deep/notes.txt", "src/lib.rs"]
        );
        let exact = Fields {
            text: "needle".to_string(),
            case_sensitive: true,
            ..Fields::default()
        };
        assert_eq!(found(&query(tmp.path(), exact)), ["src/lib.rs"]);
    }

    #[test]
    fn a_link_to_a_folder_is_found_but_not_walked_into() {
        let tmp = tree();
        std::os::unix::fs::symlink(tmp.path().join("src"), tmp.path().join("src-link")).unwrap();
        assert_eq!(
            found(&query(tmp.path(), named("*.rs"))),
            ["main.rs", "src/lib.rs"]
        );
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
        walk(
            &query(tmp.path(), named("*.rs")),
            &progress,
            &gio::Cancellable::new(),
        );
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
        let inside = skipped_places(
            Path::new("/run/user/1000/gvfs/sftp:host=a"),
            Some(runtime),
            &[],
        );
        assert!(!inside.contains(&PathBuf::from("/run/user/1000")));
        assert!(inside.contains(&PathBuf::from("/proc")));
        assert!(skipped_places(Path::new("/proc/1"), None, &[])
            .iter()
            .all(|place| place != Path::new("/proc")));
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

    #[test]
    fn far_mounts_are_left_alone_unless_the_search_starts_in_one() {
        let mounts = "/dev/nvme0n1p2 / ext4 rw 0 0\n\
            vcs /home/u/projects fuse.vcs rw 0 0\n\
            remote: /home/u/My\\040Drive fuse.rclone rw 0 0\n\
            server:/export /mnt/nfs nfs4 rw 0 0\n\
            /dev/sda1 /media/u/STICK vfat rw 0 0\n\
            systemd-1 /proc/sys/fs/binfmt_misc autofs rw 0 0\n";
        let far = far_mounts(mounts);
        assert_eq!(
            far,
            [
                "/home/u/projects",
                "/home/u/My Drive",
                "/mnt/nfs",
                "/proc/sys/fs/binfmt_misc"
            ]
            .map(PathBuf::from)
        );
        let from_home = skipped_places(Path::new("/home/u"), None, &far);
        assert!(from_home.contains(&PathBuf::from("/home/u/projects")));
        let inside = skipped_places(Path::new("/home/u/projects/project"), None, &far);
        assert!(!inside.contains(&PathBuf::from("/home/u/projects")));
        assert!(inside.contains(&PathBuf::from("/home/u/My Drive")));
    }

    #[test]
    fn a_mount_field_is_unescaped() {
        assert_eq!(unescape_mount_field("/a\\040b\\011c\\134d"), "/a b\tc\\d");
        assert_eq!(unescape_mount_field("/plain"), "/plain");
        assert_eq!(unescape_mount_field("/odd\\x"), "/odd\\x");
    }

    #[test]
    fn the_runtime_directory_is_not_walked_into_from_above() {
        let tmp = tree();
        let runtime = tmp.path().join("src");
        let query = query(tmp.path(), named("*.rs"));
        let cancellable = gio::Cancellable::new();
        let mut walk = Walk::new(&query, &cancellable, None);
        walk.skipped = skipped_places(tmp.path(), Some(&runtime), &[]);
        let subfolders = walk.folder(tmp.path(), &mut |_| {});
        assert!(!subfolders.contains(&runtime));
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
        let mut names: Vec<String> = again.iter().map(|entry| entry.name.clone()).collect();
        names.sort();
        assert_eq!(names, ["deep", "lib.rs"]);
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
        .into_iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect();
        let text = query(
            tmp.path(),
            Fields {
                text: "needle".to_string(),
                ..Fields::default()
            },
        );
        let names = |found: Vec<EntryData>| {
            let mut names: Vec<String> = found.into_iter().map(|entry| entry.name).collect();
            names.sort();
            names
        };
        assert_eq!(
            names(search_again(&text, &src, &known, &cancellable)),
            ["lib.rs", "plain.rs"]
        );
        // Changed, it is read — and does not hold it.
        fs::write(tmp.path().join("src/plain.rs"), "still nothing to see here").unwrap();
        assert_eq!(
            names(search_again(&text, &src, &known, &cancellable)),
            ["lib.rs"]
        );
    }

    #[test]
    fn the_folder_column_says_where_below_the_root() {
        let root = Path::new("/home/u/project");
        assert_eq!(folder_text(root, Path::new("/home/u/project/a.rs")), "");
        assert_eq!(
            folder_text(root, Path::new("/home/u/project/src/app/a.rs")),
            "src/app"
        );
        assert_eq!(folder_text(Path::new("/"), Path::new("/etc/hosts")), "etc");
    }

    #[test]
    fn the_status_says_what_was_found_and_how_it_ended() {
        assert_eq!(
            status_text("*.rs", 3, true, false, "src", 0),
            "*.rs · Found: 3 · searching in src…"
        );
        assert_eq!(
            status_text("*.rs", 0, true, false, "", 0),
            "*.rs · Found: 0 · searching…"
        );
        assert_eq!(
            status_text("*.rs", 3, false, true, "src", 0),
            "*.rs · Found: 3 · stopped"
        );
        assert_eq!(
            status_text("*.rs", 5, false, false, "", 2),
            "*.rs · Found: 5 · 2 folders could not be read"
        );
    }
}
