//! История навигации по директориям панели.

use std::path::{Path, PathBuf};

/// Максимум записей в истории; самые старые вытесняются.
pub(super) const MAX_HISTORY_ENTRIES: usize = 100;

/// История навигации по директориям
pub(super) struct NavigationHistory {
    entries: Vec<PathBuf>,
    current_index: usize,
}

/// Список никогда не пуст — на этом держится арифметика в `add`, поэтому
/// значение по умолчанию тоже содержит одну (пустую) запись.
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
        // Удаляем все элементы после текущего
        if self.current_index < self.entries.len() - 1 {
            self.entries.drain((self.current_index + 1)..);
        }
        // Не добавляем дубликат
        if self.entries.last().is_none_or(|last| last != path) {
            self.entries.push(path.to_path_buf());
            self.current_index = self.entries.len() - 1;
            // Ограничиваем размер истории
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

    #[test]
    fn nav_history_limit_enforced() {
        let mut h = NavigationHistory::new(PathBuf::from("/start"));
        for i in 1..=110 {
            h.add(Path::new(&format!("/{}", i)));
        }
        // 1 (initial) + 110 добавлений = 111, но лимит 100
        assert_eq!(h.entries.len(), MAX_HISTORY_ENTRIES);
        // Первый элемент — /11 (удалены /start и /1../10)
        assert_eq!(h.entries[0], PathBuf::from("/11"));
        // Последний — /110
        assert_eq!(*h.entries.last().unwrap(), PathBuf::from("/110"));
        // Back работает
        assert!(h.can_go_back());
        assert_eq!(h.back(), Some(PathBuf::from("/109")));
    }

    #[test]
    fn nav_history_limit_after_back_and_add() {
        let mut h = NavigationHistory::new(PathBuf::from("/start"));
        // Набиваем до лимита
        for i in 1..=99 {
            h.add(Path::new(&format!("/{}", i)));
        }
        assert_eq!(h.entries.len(), MAX_HISTORY_ENTRIES);
        // Идём назад
        h.back();
        h.back();
        // Добавляем новый путь (обрезает forward + проверяет лимит)
        h.add(Path::new("/new"));
        assert!(h.entries.len() <= MAX_HISTORY_ENTRIES);
        assert_eq!(*h.entries.last().unwrap(), PathBuf::from("/new"));
    }
}
