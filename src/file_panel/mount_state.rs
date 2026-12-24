// SPDX-License-Identifier: GPL-3.0-or-later

//! Tracking the volumes and the archives this panel is mounting right now.

use std::borrow::Borrow;
use std::cell::Cell;
use std::collections::HashMap;
use std::hash::Hash;
use std::rc::Rc;

/// Which of the panel's journeys (`FilePanel::next_address_generation`) a mounting ends in.
/// The same picked again while it is being mounted makes it a later one.
pub(super) type Waiting = Rc<Cell<u64>>;

/// What is being mounted by this panel — volumes and archives, the latter by their paths — and
/// what waits for each: so that we navigate into one only in response to the user's own action
/// here.
///
/// A volume is itself the key, not its name: two sticks without labels are both "16 GB Volume",
/// and the second picked while the first was being mounted was taken for the first.
pub(super) struct MountState<K> {
    in_progress: HashMap<K, Waiting>,
}

impl<K> Default for MountState<K> {
    fn default() -> Self {
        MountState { in_progress: HashMap::new() }
    }
}

impl<K: Hash + Eq> MountState<K> {
    pub(super) fn start_mounting(&mut self, what: K, generation: u64) -> Waiting {
        let waiting = Waiting::new(Cell::new(generation));
        self.in_progress.insert(what, Rc::clone(&waiting));
        waiting
    }

    /// `None` for what this panel is not mounting.
    pub(super) fn finish_mounting<Q>(&mut self, what: &Q) -> Option<Waiting>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.in_progress.remove(what)
    }

    pub(super) fn waiting_for<Q>(&self, what: &Q) -> Option<Waiting>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.in_progress.get(what).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_new_is_empty() {
        let ms = MountState::<String>::default();
        assert!(ms.waiting_for("vol1").is_none());
    }

    #[test]
    fn a_volume_is_mounted_until_it_is_finished_and_no_other_with_it() {
        let mut ms = MountState::default();
        ms.start_mounting("usb1".to_string(), 1);
        ms.start_mounting("usb2".to_string(), 2);
        assert_eq!(ms.finish_mounting("usb1").map(|waiting| waiting.get()), Some(1));
        assert!(ms.waiting_for("usb1").is_none());
        assert!(ms.waiting_for("usb2").is_some());
        // Another panel's, or finished already.
        assert!(ms.finish_mounting("usb1").is_none());
    }

    /// Picked again after the panel had gone elsewhere: it goes to the volume after all.
    #[test]
    fn a_volume_picked_again_is_waited_for_anew() {
        let mut ms = MountState::default();
        let waiting = ms.start_mounting("usb1".to_string(), 1);
        ms.waiting_for("usb1").unwrap().set(7);
        assert_eq!(waiting.get(), 7);
    }
}
