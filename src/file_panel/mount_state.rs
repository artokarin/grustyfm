//! Отслеживание томов, которые панель монтирует прямо сейчас.

use std::collections::HashSet;

/// Состояние монтирования томов
pub(super) struct MountState {
    in_progress: HashSet<String>,
    current_name: Option<String>,
}

impl MountState {
    pub(super) fn new() -> Self {
        Self {
            in_progress: HashSet::new(),
            current_name: None,
        }
    }

    pub(super) fn start_mounting(&mut self, name: &str) {
        self.in_progress.insert(name.to_string());
        self.current_name = Some(name.to_string());
    }

    pub(super) fn finish_mounting(&mut self, name: &str) {
        self.in_progress.remove(name);
        if self.current_name.as_deref() == Some(name) {
            self.current_name = None;
        }
    }

    pub(super) fn is_mounting(&self, name: &str) -> bool {
        self.in_progress.contains(name)
    }

    /// Смонтирован ли том по инициативе этой панели — чтобы перейти в него
    /// только в ответ на собственное действие пользователя.
    pub(super) fn is_our_mount(&self, name: &str) -> bool {
        self.current_name.as_deref() == Some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_new_is_empty() {
        let ms = MountState::new();
        assert!(!ms.is_mounting("vol1"));
        assert!(!ms.is_our_mount("vol1"));
    }

    #[test]
    fn mount_start_and_check() {
        let mut ms = MountState::new();
        ms.start_mounting("usb1");
        assert!(ms.is_mounting("usb1"));
        assert!(ms.is_our_mount("usb1"));
        assert!(!ms.is_mounting("usb2"));
    }

    #[test]
    fn mount_finish_clears() {
        let mut ms = MountState::new();
        ms.start_mounting("usb1");
        ms.finish_mounting("usb1");
        assert!(!ms.is_mounting("usb1"));
        assert!(!ms.is_our_mount("usb1"));
    }

    #[test]
    fn mount_multiple_simultaneous() {
        let mut ms = MountState::new();
        ms.start_mounting("usb1");
        ms.start_mounting("usb2");
        assert!(ms.is_mounting("usb1"));
        assert!(ms.is_mounting("usb2"));
        // is_our_mount отслеживает только последний
        assert!(!ms.is_our_mount("usb1"));
        assert!(ms.is_our_mount("usb2"));
    }

    #[test]
    fn mount_finish_other_keeps_current_name() {
        let mut ms = MountState::new();
        ms.start_mounting("usb1");
        ms.start_mounting("usb2");
        ms.finish_mounting("usb1");
        assert!(!ms.is_mounting("usb1"));
        assert!(ms.is_our_mount("usb2"));
    }
}
