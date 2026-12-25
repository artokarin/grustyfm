// SPDX-License-Identifier: GPL-3.0-or-later

//! Watching the folder a panel stands in, so that what other programs do there shows: a
//! download arriving, a file another manager took away — dragged out of this one, say.
//!
//! A change is not met by reading the folder into the list afresh, as a navigation is:
//! that replaces every row, the scroll goes, and the cursor is put back by path and the
//! list scrolled to it — a download under way would do that once a second. The new listing is merged instead
//! ([`changes`]): a row whose entry is the same in every detail stays in the store, the
//! very object it was, so GTK has nothing to move; only the rows that went or changed are
//! taken out and the new ones put in.
//!
//! Nothing under gvfs is watched. Making a monitor there is a synchronous D-Bus call to the
//! mount's backend, which a hung server leaves waiting, and nothing here waits on a server on
//! the main thread. A folder of a server the system mounted (NFS) is watched, and only once the
//! server has answered: see [`FilePanel::watch_folder`].

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tr::tr;
use tracing::warn;

use crate::file_entry::{EntryData, FileEntry};
use crate::gfile::{self, Kind};

use super::FilePanel;
use super::directory::{DirectoryListing, Unanswered, read_listing};

/// How long after a change the folder is read: a file being saved is several events.
const SETTLE: Duration = Duration::from_millis(300);
/// How often, at most, while the events keep coming — a download writes for minutes.
const AT_MOST_EVERY: Duration = Duration::from_secs(1);

/// What a fresh listing of the same folder changes in the rows the store holds.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Changes {
    /// Store positions of the rows that go, ascending: gone from the folder, or no longer
    /// the same in some detail.
    pub gone: Vec<u32>,
    /// The listing's entries that come in, by index: new to the folder, or changed.
    pub new: Vec<usize>,
}

impl Changes {
    fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.new.is_empty()
    }
}

/// `old` is the store's rows in its order, `None` for "..", which a reading of the same
/// folder leaves as it is. A row stays only while the listing has its path with every
/// detail equal; a changed one goes and comes back as a new entry.
pub(super) fn changes(old: &[Option<&EntryData>], new: &[EntryData]) -> Changes {
    let by_path: HashMap<&Path, usize> =
        new.iter().enumerate().map(|(i, entry)| (entry.path.as_path(), i)).collect();
    let mut kept = vec![false; new.len()];
    let mut gone = Vec::new();
    for (position, row) in old.iter().enumerate() {
        let Some(row) = row else { continue };
        match by_path.get(row.path.as_path()) {
            Some(&i) if !kept[i] && new[i] == **row => kept[i] = true,
            _ => gone.push(position as u32),
        }
    }
    Changes { gone, new: (0..new.len()).filter(|&i| !kept[i]).collect() }
}

/// Whether there is no folder at `path` any more, by an answer: a folder that would not be looked
/// at — no permission, a server that says nothing — is not one that is gone.
fn no_longer_there(path: &Path, cancellable: &gio::Cancellable) -> bool {
    match gfile::query(path, true, cancellable) {
        Ok(found) => found.kind != Kind::Dir,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The nearest folder above `path` that is there.
fn nearest_there(path: &Path, cancellable: &gio::Cancellable) -> Option<PathBuf> {
    let above = path.ancestors().skip(1);
    above.map(Path::to_path_buf).find(|folder| gfile::leads_to_dir(folder, cancellable))
}

impl FilePanel {
    /// Watches `path`, the folder the panel now stands in — or stops watching, for one
    /// under gvfs. Nothing to do for the folder already watched.
    ///
    /// Called only once `path` has been read: a monitor looks its folder up here, on the main
    /// thread, and on a server that lookup is one it has just answered.
    pub(super) fn watch_folder(&self, path: &Path) {
        let imp = self.imp();
        if imp.watch.borrow().as_ref().is_some_and(|(watched, _)| watched == path) {
            return;
        }
        self.stop_watching();
        if path.starts_with(crate::remote::gvfs_root()) {
            return;
        }
        // The wastebasket's top is every trash's, and what tells of all of them is
        // gvfsd-trash: `trash:///`, which a disk's own trash going in and out reaches too.
        // A monitor there is a call to that daemon, which is local.
        let watched = if crate::trash::is_top(path) {
            gio::File::for_uri(crate::trash::ADDRESS)
        } else {
            gio::File::for_path(path)
        };
        let monitor =
            watched.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE);
        match monitor {
            Ok(monitor) => {
                monitor.connect_changed(glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    move |_, _, _, _| panel.folder_changed()
                ));
                imp.watch.replace(Some((path.to_path_buf(), monitor)));
            }
            // Out of inotify watches, say: the panel goes on as it did before it watched.
            Err(error) => warn!("Not watching {}: {error}", path.display()),
        }
    }

    pub(super) fn stop_watching(&self) {
        let imp = self.imp();
        if let Some((_, monitor)) = imp.watch.take() {
            monitor.cancel();
        }
        if let Some(timer) = imp.watch_timer.take() {
            timer.remove();
        }
        if let Some(reading) = imp.watch_reading.take() {
            reading.cancel();
        }
        imp.watch_again.set(false);
    }

    /// Something changed in the folder: it is read a moment later, and not more often
    /// than once a second however fast the events come.
    fn folder_changed(&self) {
        let imp = self.imp();
        if imp.watch_timer.borrow().is_some() {
            return;
        }
        let since = imp.watch_read_at.get().map_or(AT_MOST_EVERY, |at| at.elapsed());
        let delay = SETTLE.max(AT_MOST_EVERY.saturating_sub(since));
        let timer = glib::timeout_add_local_once(
            delay,
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move || {
                    // Fired: the id is spent, and only dropped.
                    panel.imp().watch_timer.take();
                    panel.reread_quietly();
                }
            ),
        );
        imp.watch_timer.replace(Some(timer));
    }

    /// Reads the folder and merges what it finds into the list: no spinner, no visit to
    /// remember.
    ///
    /// The generation is not bumped — that would call off a navigation under way — but
    /// read: a navigation or a refresh started since, or one still running, makes this
    /// reading moot, and it is dropped.
    fn reread_quietly(&self) {
        let imp = self.imp();
        // One at a time: a folder on a slow share that changes all the while is read as often
        // as it can be, and one that does not answer holds one thread, not one more with every
        // change — and not even that once the panel leaves.
        if imp.watch_reading.borrow().is_some() {
            imp.watch_again.set(true);
            return;
        }
        imp.watch_read_at.set(Some(Instant::now()));
        let generation = imp.listing_generation.get();
        if imp.finished_generation.get() != generation {
            return;
        }
        let path = self.current_path();
        let show_hidden = imp.show_hidden.get();
        let order = imp.sort_order.get();
        let panel = glib::SendWeakRef::from(self.downgrade());
        let cancellable = gio::Cancellable::new();
        imp.watch_reading.replace(Some(cancellable.clone()));

        crate::thread_pool::spawn_for(&path.clone(), "listing", move || {
            let mut listing = read_listing(&path, show_hidden, order, &cancellable);
            // Asked here, not on the main thread: what cannot be read may be a server's that
            // has stopped answering.
            let gone = listing.error.is_some() && no_longer_there(&path, &cancellable);
            let go_to = gone.then(|| nearest_there(&path, &cancellable)).flatten();
            glib::idle_add_once(move || {
                // The panel has left the folder: nobody waits for this.
                if cancellable.is_cancelled() {
                    return;
                }
                let Some(panel) = panel.upgrade() else { return };
                let imp = panel.imp();
                imp.watch_reading.take();
                if imp.watch_again.take() {
                    panel.folder_changed();
                }
                // The results of a search stand where the folder did, and are no reading of it.
                let moot = imp.listing_generation.get() != generation
                    || imp.finished_generation.get() != generation
                    || panel.current_path() != path
                    || panel.showing_results();
                if moot {
                    return;
                }
                if gone {
                    panel.folder_gone(&path, go_to.as_deref());
                    return;
                }
                if let Some(message) = &listing.error {
                    panel.report_error(message);
                    return;
                }
                let sniff = listing.sniff;
                panel.keep_known(&mut listing);
                panel.expect_answers(listing.unanswered);
                panel.merge_entries(listing.entries, |_| true);
                if sniff {
                    panel.learn_unclaimed_types();
                }
            });
        });
    }

    /// Has the entries of `listing` nothing was heard of stay as their rows have them.
    pub(super) fn keep_known(&self, listing: &mut DirectoryListing) {
        let store = self.imp().store();
        let rows =
            || (0..store.n_items()).filter_map(|i| store.item(i).and_downcast::<FileEntry>());
        listing.keep_known(|path| {
            rows()
                .find(|row| !row.is_parent() && row.data().path == path)
                .map(|row| row.data().clone())
        });
    }

    /// Takes what is far away in the folder and has not answered into its rows once it does.
    /// What was asked for the reading before is no longer waited for.
    pub(super) fn expect_answers(&self, unanswered: Vec<Unanswered>) {
        let folder = self.current_path();
        for one in &unanswered {
            let panel = glib::SendWeakRef::from(self.downgrade());
            let (folder, paths) = (folder.clone(), one.paths.clone());
            one.asked.later(move |entries| {
                glib::idle_add_once(move || {
                    if let Some(panel) = panel.upgrade() {
                        panel.take_answers(&folder, &paths, entries);
                    }
                });
            });
        }
        self.imp().unanswered.replace(unanswered);
    }

    /// `entries` are what those at `paths` in `folder` turned out to be. Only their rows change:
    /// one not listed any more — hidden since, gone — does not come back.
    fn take_answers(&self, folder: &Path, paths: &HashSet<PathBuf>, entries: Vec<EntryData>) {
        if self.current_path() != folder || self.showing_results() {
            return;
        }
        let store = self.imp().store();
        let listed: HashSet<PathBuf> = (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<FileEntry>())
            .map(|row| row.path())
            .filter(|path| paths.contains(path))
            .collect();
        let entries = entries.into_iter().filter(|entry| listed.contains(&entry.path)).collect();
        self.merge_entries(entries, |row| listed.contains(&row.data().path));
    }

    /// The folder is gone — deleted, or moved away: the panel says so, and goes up to the
    /// nearest folder still there.
    fn folder_gone(&self, path: &Path, still_there: Option<&Path>) {
        let name = path
            .file_name()
            .map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned());
        self.report_error(&tr!("The folder \"{}\" is no longer there", name));
        if let Some(still_there) = still_there {
            self.navigate_to(still_there);
        }
    }

    /// Puts fresh `entries` into the list, row by row: see the module's notes. Only the rows
    /// `fresh` was read for take part — all of them for a reading of the folder, those in
    /// the folders read again for the results of a search, whose other rows may have come
    /// in since. A row replaced because it changed stays marked if it was, and keeps the
    /// cursor if it had it — GTK would move that to a neighbour.
    pub(super) fn merge_entries(
        &self,
        entries: Vec<EntryData>,
        fresh: impl Fn(&FileEntry) -> bool,
    ) {
        let imp = self.imp();
        let store = imp.store();
        let rows: Vec<FileEntry> = (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<FileEntry>())
            .collect();
        let old: Vec<Option<&EntryData>> =
            rows.iter().map(|row| (!row.is_parent() && fresh(row)).then(|| row.data())).collect();
        let change = changes(&old, &entries);
        if change.is_empty() {
            return;
        }

        // A row replaced because it changed is a new object: its mark and the cursor are
        // put back by path once the new ones are in.
        let kept = self.keep_place();

        // From the end, a run of neighbours at a time: positions before a run stay put.
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for &position in change.gone.iter().rev() {
            match runs.last_mut() {
                Some((start, length)) if *start == position + 1 => {
                    *start = position;
                    *length += 1;
                }
                _ => runs.push((position, 1)),
            }
        }
        for (start, length) in runs {
            store.splice(start, length, &[] as &[FileEntry]);
        }
        let mut entries = entries;
        let arrivals: Vec<FileEntry> = change
            .new
            .iter()
            .map(|&i| FileEntry::from_data(std::mem::take(&mut entries[i])))
            .collect();
        store.extend_from_slice(&arrivals);

        self.restore_place(kept);
        self.sync_wastebasket_bar();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_entry::Details;
    use std::path::PathBuf;

    fn entry(name: &str, size: u64) -> EntryData {
        EntryData {
            name: name.to_string(),
            path: PathBuf::from("/d").join(name),
            details: Details { size: Some(size), ..Details::default() },
            ..EntryData::default()
        }
    }

    fn rows(entries: &[EntryData]) -> Vec<Option<&EntryData>> {
        std::iter::once(None).chain(entries.iter().map(Some)).collect()
    }

    /// A folder is gone by an answer only. The panel went up out of one on a mount that had
    /// stopped answering, saying it was no longer there.
    #[test]
    fn a_folder_that_does_not_answer_is_not_gone() {
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = tmp.path().join("a/b");
        std::fs::create_dir_all(&folder).unwrap();
        let nowhere = folder.join("c/d");
        let never = gfile::never();
        assert!(!no_longer_there(&folder, &never));
        assert!(no_longer_there(&nowhere, &never));
        assert_eq!(nearest_there(&nowhere, &never), Some(folder.clone()));
        std::fs::write(folder.join("file"), "").unwrap();
        assert!(no_longer_there(&folder.join("file"), &never), "a file in its place");

        let cancelled = gio::Cancellable::new();
        cancelled.cancel();
        assert!(!no_longer_there(&nowhere, &cancelled));
        assert_eq!(nearest_there(&nowhere, &cancelled), None);
    }

    #[test]
    fn the_same_listing_changes_nothing() {
        let before = [entry("a", 1), entry("b", 2)];
        let after = [entry("b", 2), entry("a", 1)];
        assert_eq!(changes(&rows(&before), &after), Changes::default());
    }

    #[test]
    fn a_new_file_comes_in_and_a_deleted_one_goes() {
        let before = [entry("a", 1), entry("b", 2)];
        let after = [entry("b", 2), entry("c", 3)];
        // Position 0 is "..", which stays.
        assert_eq!(changes(&rows(&before), &after), Changes { gone: vec![1], new: vec![1] });
    }

    #[test]
    fn a_changed_file_goes_and_comes_back() {
        let before = [entry("a", 1), entry("growing", 10)];
        let after = [entry("a", 1), entry("growing", 20)];
        assert_eq!(changes(&rows(&before), &after), Changes { gone: vec![2], new: vec![1] });
    }

    #[test]
    fn an_emptied_folder_loses_everything_but_the_parent() {
        let before = [entry("a", 1), entry("b", 2)];
        assert_eq!(changes(&rows(&before), &[]), Changes { gone: vec![1, 2], new: vec![] });
    }

    #[test]
    fn a_row_twice_in_the_store_is_kept_once() {
        let before = [entry("a", 1), entry("a", 1)];
        assert_eq!(
            changes(&rows(&before), &[entry("a", 1)]),
            Changes { gone: vec![2], new: vec![] }
        );
    }
}
