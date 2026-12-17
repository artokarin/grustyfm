// SPDX-License-Identifier: GPL-3.0-or-later

//! The panel's navigation history: folders, and the results of searches.

use std::path::PathBuf;
use std::rc::Rc;

use super::search::Run;

/// The maximum number of entries; the oldest ones are evicted.
pub(super) const MAX_HISTORY_ENTRIES: usize = 100;

/// A step of the panel's history.
#[derive(Clone)]
pub(super) enum Place {
    Folder(PathBuf),
    /// The results of a search, kept as they were: going back shows them again rather than
    /// searching again, and a search still going goes on while the panel is elsewhere. The
    /// entry is the last to hold it, once the panel has left — so the search stops when the
    /// entry goes.
    Results(Rc<Run>),
}

/// The same folder, or the very same search: searching the same again is a step of its own.
impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Place::Folder(a), Place::Folder(b)) => a == b,
            (Place::Results(a), Place::Results(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Default for Place {
    fn default() -> Self {
        Place::Folder(PathBuf::new())
    }
}

/// Navigation history over places — folders and searches in the panel, any `P` in the
/// tests, which need no search to run.
#[derive(Clone)]
pub(super) struct NavigationHistory<P = Place> {
    entries: Vec<P>,
    current_index: usize,
}

/// The list is never empty — the arithmetic in `add` relies on that, so the default
/// value also holds one (empty) entry.
impl<P: Default + Clone + PartialEq> Default for NavigationHistory<P> {
    fn default() -> Self {
        Self::new(P::default())
    }
}

impl<P: Clone + PartialEq> NavigationHistory<P> {
    pub(super) fn new(initial: P) -> Self {
        Self { entries: vec![initial], current_index: 0 }
    }

    pub(super) fn add(&mut self, place: P) {
        // Drop everything after the current entry
        if self.current_index < self.entries.len() - 1 {
            self.entries.drain((self.current_index + 1)..);
        }
        // Do not add a duplicate
        if self.entries.last().is_none_or(|last| *last != place) {
            self.entries.push(place);
            self.current_index = self.entries.len() - 1;
            // Keep the history bounded
            if self.entries.len() > MAX_HISTORY_ENTRIES {
                self.entries.remove(0);
                self.current_index -= 1;
            }
        }
    }

    pub(super) fn back(&mut self) -> Option<P> {
        if self.current_index > 0 {
            self.current_index -= 1;
            Some(self.entries[self.current_index].clone())
        } else {
            None
        }
    }

    pub(super) fn forward(&mut self) -> Option<P> {
        if self.current_index < self.entries.len() - 1 {
            self.current_index += 1;
            Some(self.entries[self.current_index].clone())
        } else {
            None
        }
    }

    /// The places behind the current one, nearest first: what the back button's menu
    /// offers. The first is one step back, the second two, and so on.
    pub(super) fn back_entries(&self) -> impl Iterator<Item = &P> {
        self.entries[..self.current_index].iter().rev()
    }

    /// The places ahead of the current one, nearest first.
    pub(super) fn forward_entries(&self) -> impl Iterator<Item = &P> {
        self.entries[self.current_index + 1..].iter()
    }

    /// Every place it holds, the current one too.
    pub(super) fn entries(&self) -> impl Iterator<Item = &P> {
        self.entries.iter()
    }

    /// Moves `offset` steps through the history — back when negative — as that many
    /// presses of back or forward would. `None`, and no move, past either end.
    pub(super) fn jump(&mut self, offset: isize) -> Option<P> {
        let index = self.current_index.checked_add_signed(offset)?;
        let place = self.entries.get(index)?.clone();
        self.current_index = index;
        Some(place)
    }

    /// Leaves out `place` wherever it is but where the history stands: a folder that would
    /// not open, which back and forward would only lead to again.
    pub(super) fn forget(&mut self, place: &P) {
        let mut index = 0;
        let current = self.current_index;
        self.entries.retain(|entry| {
            let keep = index == current || entry != place;
            if !keep && index < current {
                self.current_index -= 1;
            }
            index += 1;
            keep
        });
    }

    pub(super) fn can_go_back(&self) -> bool {
        self.current_index > 0
    }

    pub(super) fn can_go_forward(&self) -> bool {
        self.current_index < self.entries.len() - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn nav_new_has_initial_path() {
        let h = NavigationHistory::<PathBuf>::new(PathBuf::from("/home"));
        assert!(!h.can_go_back());
        assert!(!h.can_go_forward());
    }

    #[test]
    fn nav_add_enables_back() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/home"));
        h.add(PathBuf::from("/tmp"));
        assert!(h.can_go_back());
        assert!(!h.can_go_forward());
    }

    #[test]
    fn nav_add_duplicate_ignored() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/home"));
        h.add(PathBuf::from("/home"));
        assert!(!h.can_go_back());
    }

    #[test]
    fn nav_back_returns_previous() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/a"));
        h.add(PathBuf::from("/b"));
        assert_eq!(h.back(), Some(PathBuf::from("/a")));
        assert!(h.can_go_forward());
    }

    #[test]
    fn nav_back_at_start_returns_none() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/a"));
        assert_eq!(h.back(), None);
    }

    #[test]
    fn nav_forward_returns_next() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/a"));
        h.add(PathBuf::from("/b"));
        h.back();
        assert_eq!(h.forward(), Some(PathBuf::from("/b")));
    }

    #[test]
    fn nav_forward_at_end_returns_none() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/a"));
        assert_eq!(h.forward(), None);
    }

    #[test]
    fn nav_add_after_back_truncates_forward() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/a"));
        h.add(PathBuf::from("/b"));
        h.add(PathBuf::from("/c"));
        h.back(); // -> /b
        h.add(PathBuf::from("/d"));
        assert!(!h.can_go_forward());
        assert_eq!(h.back(), Some(PathBuf::from("/b")));
    }

    #[test]
    fn nav_full_sequence() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/1"));
        h.add(PathBuf::from("/2"));
        h.add(PathBuf::from("/3"));
        assert_eq!(h.back(), Some(PathBuf::from("/2")));
        assert_eq!(h.back(), Some(PathBuf::from("/1")));
        assert_eq!(h.back(), None);
        assert_eq!(h.forward(), Some(PathBuf::from("/2")));
        assert_eq!(h.forward(), Some(PathBuf::from("/3")));
        assert_eq!(h.forward(), None);
    }

    fn history_of(paths: &[&str]) -> NavigationHistory<PathBuf> {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from(paths[0]));
        for path in &paths[1..] {
            h.add(PathBuf::from(path));
        }
        h
    }

    #[test]
    fn nav_entries_either_side_nearest_first() {
        let mut h = history_of(&["/1", "/2", "/3", "/4"]);
        h.back(); // -> /3
        assert_eq!(
            h.back_entries().map(PathBuf::as_path).collect::<Vec<_>>(),
            [Path::new("/2"), Path::new("/1")]
        );
        assert_eq!(
            h.forward_entries().map(PathBuf::as_path).collect::<Vec<_>>(),
            [Path::new("/4")]
        );
    }

    #[test]
    fn nav_jump_is_that_many_steps() {
        let mut h = history_of(&["/1", "/2", "/3", "/4"]);
        assert_eq!(h.jump(-2), Some(PathBuf::from("/2")));
        assert_eq!(h.back_entries().map(PathBuf::as_path).collect::<Vec<_>>(), [Path::new("/1")]);
        assert_eq!(h.jump(2), Some(PathBuf::from("/4")));
        assert!(!h.can_go_forward());
    }

    /// Past either end nothing moves: the menus offer only what is there, but a stale menu
    /// must not leave the index pointing outside the list.
    #[test]
    fn nav_jump_past_the_ends_goes_nowhere() {
        let mut h = history_of(&["/1", "/2"]);
        assert_eq!(h.jump(-5), None);
        assert_eq!(h.jump(1), None);
        assert_eq!(h.back(), Some(PathBuf::from("/1")));
    }

    #[test]
    fn nav_history_limit_enforced() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/start"));
        for i in 1..=110 {
            h.add(PathBuf::from(&format!("/{}", i)));
        }
        // 1 (initial) + 110 additions = 111, but the limit is 100
        assert_eq!(h.entries.len(), MAX_HISTORY_ENTRIES);
        // The first entry is /11 (/start and /1../10 were evicted)
        assert_eq!(h.entries[0], PathBuf::from("/11"));
        // The last one is /110
        assert_eq!(*h.entries.last().unwrap(), PathBuf::from("/110"));
        // Back still works
        assert!(h.can_go_back());
        assert_eq!(h.back(), Some(PathBuf::from("/109")));
    }

    #[test]
    fn nav_history_limit_after_back_and_add() {
        let mut h = NavigationHistory::<PathBuf>::new(PathBuf::from("/start"));
        // Fill up to the limit
        for i in 1..=99 {
            h.add(PathBuf::from(&format!("/{}", i)));
        }
        assert_eq!(h.entries.len(), MAX_HISTORY_ENTRIES);
        // Step back
        h.back();
        h.back();
        // Add a new path (truncates forward and re-checks the limit)
        h.add(PathBuf::from("/new"));
        assert!(h.entries.len() <= MAX_HISTORY_ENTRIES);
        assert_eq!(*h.entries.last().unwrap(), PathBuf::from("/new"));
    }

    /// A folder that would not open is left out wherever it is, and the history stays
    /// where it stood — even when the folder is where it stands.
    #[test]
    fn a_place_forgotten_goes_and_the_history_stays_where_it_stood() {
        let path = |name: &str| PathBuf::from(name);
        let mut h = NavigationHistory::<PathBuf>::new(path("/a"));
        for name in ["/dead", "/b", "/dead", "/c"] {
            h.add(path(name));
        }
        h.back(); // At the second "/dead".
        h.back(); // At "/b".
        h.forget(&path("/dead"));
        assert_eq!(h.entries().cloned().collect::<Vec<_>>(), [path("/a"), path("/b"), path("/c")]);
        assert_eq!(h.back(), Some(path("/a")));
        assert_eq!(h.forward(), Some(path("/b")));
        assert_eq!(h.forward(), Some(path("/c")));

        h.add(path("/dead"));
        h.forget(&path("/dead"));
        assert_eq!(h.entries().count(), 4, "the place it stands at went");
    }

    #[test]
    fn a_folder_is_a_folder_once_and_each_search_a_step_of_its_own() {
        let mut h = NavigationHistory::<Place>::new(Place::Folder(PathBuf::from("/a")));
        h.add(Place::Folder(PathBuf::from("/a")));
        assert!(!h.can_go_back());
        h.add(Place::Folder(PathBuf::from("/b")));
        assert!(matches!(h.back(), Some(Place::Folder(path)) if path == Path::new("/a")));
    }
}
