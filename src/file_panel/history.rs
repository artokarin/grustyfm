// SPDX-License-Identifier: GPL-3.0-or-later

//! The panel's directory navigation history.

use std::path::{Path, PathBuf};

/// The maximum number of entries; the oldest ones are evicted.
pub(super) const MAX_HISTORY_ENTRIES: usize = 100;

/// Navigation history over directories.
pub(super) struct NavigationHistory {
    entries: Vec<PathBuf>,
    current_index: usize,
}

/// The list is never empty — the arithmetic in `add` relies on that, so the default
/// value also holds one (empty) entry.
impl Default for NavigationHistory {
    fn default() -> Self {
        Self::new(PathBuf::new())
    }
}

impl NavigationHistory {
    pub(super) fn new(initial_path: PathBuf) -> Self {
        Self {
            entries: vec![initial_path],
            current_index: 0,
        }
    }

    pub(super) fn add(&mut self, path: &Path) {
        // Drop everything after the current entry
        if self.current_index < self.entries.len() - 1 {
            self.entries.drain((self.current_index + 1)..);
        }
        // Do not add a duplicate
        if self.entries.last().is_none_or(|last| last != path) {
            self.entries.push(path.to_path_buf());
            self.current_index = self.entries.len() - 1;
            // Keep the history bounded
            if self.entries.len() > MAX_HISTORY_ENTRIES {
                self.entries.remove(0);
                self.current_index -= 1;
            }
        }
    }

    pub(super) fn back(&mut self) -> Option<PathBuf> {
        if self.current_index > 0 {
            self.current_index -= 1;
            Some(self.entries[self.current_index].clone())
        } else {
            None
        }
    }

    pub(super) fn forward(&mut self) -> Option<PathBuf> {
        if self.current_index < self.entries.len() - 1 {
            self.current_index += 1;
            Some(self.entries[self.current_index].clone())
        } else {
            None
        }
    }

    /// The places behind the current one, nearest first: what the back button's menu
    /// offers. The first is one step back, the second two, and so on.
    pub(super) fn back_entries(&self) -> impl Iterator<Item = &Path> {
        self.entries[..self.current_index].iter().rev().map(PathBuf::as_path)
    }

    /// The places ahead of the current one, nearest first.
    pub(super) fn forward_entries(&self) -> impl Iterator<Item = &Path> {
        self.entries[self.current_index + 1..].iter().map(PathBuf::as_path)
    }

    /// Moves `offset` steps through the history — back when negative — as that many
    /// presses of back or forward would. `None`, and no move, past either end.
    pub(super) fn jump(&mut self, offset: isize) -> Option<PathBuf> {
        let index = self.current_index.checked_add_signed(offset)?;
        let path = self.entries.get(index)?.clone();
        self.current_index = index;
        Some(path)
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

    #[test]
    fn nav_new_has_initial_path() {
        let h = NavigationHistory::new(PathBuf::from("/home"));
        assert!(!h.can_go_back());
        assert!(!h.can_go_forward());
    }

    #[test]
    fn nav_add_enables_back() {
        let mut h = NavigationHistory::new(PathBuf::from("/home"));
        h.add(Path::new("/tmp"));
        assert!(h.can_go_back());
        assert!(!h.can_go_forward());
    }

    #[test]
    fn nav_add_duplicate_ignored() {
        let mut h = NavigationHistory::new(PathBuf::from("/home"));
        h.add(Path::new("/home"));
        assert!(!h.can_go_back());
    }

    #[test]
    fn nav_back_returns_previous() {
        let mut h = NavigationHistory::new(PathBuf::from("/a"));
        h.add(Path::new("/b"));
        assert_eq!(h.back(), Some(PathBuf::from("/a")));
        assert!(h.can_go_forward());
    }

    #[test]
    fn nav_back_at_start_returns_none() {
        let mut h = NavigationHistory::new(PathBuf::from("/a"));
        assert_eq!(h.back(), None);
    }

    #[test]
    fn nav_forward_returns_next() {
        let mut h = NavigationHistory::new(PathBuf::from("/a"));
        h.add(Path::new("/b"));
        h.back();
        assert_eq!(h.forward(), Some(PathBuf::from("/b")));
    }

    #[test]
    fn nav_forward_at_end_returns_none() {
        let mut h = NavigationHistory::new(PathBuf::from("/a"));
        assert_eq!(h.forward(), None);
    }

    #[test]
    fn nav_add_after_back_truncates_forward() {
        let mut h = NavigationHistory::new(PathBuf::from("/a"));
        h.add(Path::new("/b"));
        h.add(Path::new("/c"));
        h.back(); // -> /b
        h.add(Path::new("/d"));
        assert!(!h.can_go_forward());
        assert_eq!(h.back(), Some(PathBuf::from("/b")));
    }

    #[test]
    fn nav_full_sequence() {
        let mut h = NavigationHistory::new(PathBuf::from("/1"));
        h.add(Path::new("/2"));
        h.add(Path::new("/3"));
        assert_eq!(h.back(), Some(PathBuf::from("/2")));
        assert_eq!(h.back(), Some(PathBuf::from("/1")));
        assert_eq!(h.back(), None);
        assert_eq!(h.forward(), Some(PathBuf::from("/2")));
        assert_eq!(h.forward(), Some(PathBuf::from("/3")));
        assert_eq!(h.forward(), None);
    }

    fn history_of(paths: &[&str]) -> NavigationHistory {
        let mut h = NavigationHistory::new(PathBuf::from(paths[0]));
        for path in &paths[1..] {
            h.add(Path::new(path));
        }
        h
    }

    #[test]
    fn nav_entries_either_side_nearest_first() {
        let mut h = history_of(&["/1", "/2", "/3", "/4"]);
        h.back(); // -> /3
        assert_eq!(h.back_entries().collect::<Vec<_>>(), [Path::new("/2"), Path::new("/1")]);
        assert_eq!(h.forward_entries().collect::<Vec<_>>(), [Path::new("/4")]);
    }

    #[test]
    fn nav_jump_is_that_many_steps() {
        let mut h = history_of(&["/1", "/2", "/3", "/4"]);
        assert_eq!(h.jump(-2), Some(PathBuf::from("/2")));
        assert_eq!(h.back_entries().collect::<Vec<_>>(), [Path::new("/1")]);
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
        let mut h = NavigationHistory::new(PathBuf::from("/start"));
        for i in 1..=110 {
            h.add(Path::new(&format!("/{}", i)));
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
        let mut h = NavigationHistory::new(PathBuf::from("/start"));
        // Fill up to the limit
        for i in 1..=99 {
            h.add(Path::new(&format!("/{}", i)));
        }
        assert_eq!(h.entries.len(), MAX_HISTORY_ENTRIES);
        // Step back
        h.back();
        h.back();
        // Add a new path (truncates forward and re-checks the limit)
        h.add(Path::new("/new"));
        assert!(h.entries.len() <= MAX_HISTORY_ENTRIES);
        assert_eq!(*h.entries.last().unwrap(), PathBuf::from("/new"));
    }
}
