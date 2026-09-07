use std::path::PathBuf;

/// Запись о файле для списка панели.
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

impl FileEntry {
    pub fn new(path: PathBuf) -> std::io::Result<Self> {
        let metadata = path.metadata()?;
        let name = path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        Ok(Self {
            name,
            path,
            is_dir: metadata.is_dir(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    // === FileEntry::new ===

    #[test]
    fn file_entry_from_temp_file() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        write!(tmp, "hello").unwrap();
        let entry = FileEntry::new(tmp.path().to_path_buf()).unwrap();
        assert!(!entry.is_dir);
        assert!(!entry.name.is_empty());
        assert_eq!(entry.path, tmp.path());
    }

    #[test]
    fn file_entry_from_temp_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let entry = FileEntry::new(dir.path().to_path_buf()).unwrap();
        assert!(entry.is_dir);
    }

    #[test]
    fn file_entry_missing_path_is_error() {
        assert!(FileEntry::new(PathBuf::from("/nonexistent_file_12345")).is_err());
    }
}