use std::path::PathBuf;
use chrono::{DateTime, Local};

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: DateTime<Local>,
    pub permissions: String,
}

impl FileEntry {
    pub fn new(path: PathBuf) -> std::io::Result<Self> {
        let metadata = path.metadata()?;
        let name = path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        
        let is_dir = metadata.is_dir();
        let size = if is_dir { 0 } else { metadata.len() };
        
        let modified = metadata.modified()?
            .into();

        let permissions = format_permissions(&metadata);

        Ok(Self {
            name,
            path,
            is_dir,
            size,
            modified,
            permissions,
        })
    }

    pub fn format_size(&self) -> String {
        if self.is_dir {
            "<DIR>".to_string()
        } else {
            format_file_size(self.size)
        }
    }

    pub fn format_date(&self) -> String {
        self.modified.format("%d.%m.%Y %H:%M").to_string()
    }
}

pub(crate) fn format_file_size(size: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut size = size as f64;
    let mut unit_index = 0;

    while size >= 1024.0 && unit_index < UNITS.len() - 1 {
        size /= 1024.0;
        unit_index += 1;
    }

    if unit_index == 0 {
        format!("{} {}", size as u64, UNITS[unit_index])
    } else {
        format!("{:.1} {}", size, UNITS[unit_index])
    }
}

#[cfg(unix)]
pub(crate) fn format_permissions(metadata: &std::fs::Metadata) -> String {
    use std::os::unix::fs::PermissionsExt;
    let mode = metadata.permissions().mode();
    
    let mut perms = String::new();
    
    // Owner permissions
    perms.push(if mode & 0o400 != 0 { 'r' } else { '-' });
    perms.push(if mode & 0o200 != 0 { 'w' } else { '-' });
    perms.push(if mode & 0o100 != 0 { 'x' } else { '-' });
    
    // Group permissions
    perms.push(if mode & 0o040 != 0 { 'r' } else { '-' });
    perms.push(if mode & 0o020 != 0 { 'w' } else { '-' });
    perms.push(if mode & 0o010 != 0 { 'x' } else { '-' });
    
    // Other permissions
    perms.push(if mode & 0o004 != 0 { 'r' } else { '-' });
    perms.push(if mode & 0o002 != 0 { 'w' } else { '-' });
    perms.push(if mode & 0o001 != 0 { 'x' } else { '-' });
    
    perms
}

#[cfg(not(unix))]
pub(crate) fn format_permissions(metadata: &std::fs::Metadata) -> String {
    if metadata.permissions().readonly() {
        "r--r--r--".to_string()
    } else {
        "rw-rw-rw-".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    // === format_file_size ===

    #[test]
    fn size_zero_bytes() {
        assert_eq!(format_file_size(0), "0 B");
    }

    #[test]
    fn size_bytes() {
        assert_eq!(format_file_size(512), "512 B");
    }

    #[test]
    fn size_exact_kb() {
        assert_eq!(format_file_size(1024), "1.0 KB");
    }

    #[test]
    fn size_mb() {
        assert_eq!(format_file_size(1024 * 1024 + 512 * 1024), "1.5 MB");
    }

    #[test]
    fn size_gb() {
        assert_eq!(format_file_size(1024 * 1024 * 1024), "1.0 GB");
    }

    #[test]
    fn size_tb() {
        assert_eq!(format_file_size(1024u64 * 1024 * 1024 * 1024), "1.0 TB");
    }

    // === format_permissions (unix) ===

    #[cfg(unix)]
    mod unix_perms {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn perms_string(mode: u32) -> String {
            let tmp = tempfile::NamedTempFile::new().unwrap();
            std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(mode)).unwrap();
            let metadata = tmp.path().metadata().unwrap();
            format_permissions(&metadata)
        }

        #[test]
        fn perms_755() {
            assert_eq!(perms_string(0o755), "rwxr-xr-x");
        }

        #[test]
        fn perms_644() {
            assert_eq!(perms_string(0o644), "rw-r--r--");
        }

        #[test]
        fn perms_000() {
            assert_eq!(perms_string(0o000), "---------");
        }
    }

    // === FileEntry::new ===

    #[test]
    fn file_entry_from_temp_file() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        write!(tmp, "hello").unwrap();
        let entry = FileEntry::new(tmp.path().to_path_buf()).unwrap();
        assert!(!entry.is_dir);
        assert_eq!(entry.size, 5);
        assert!(!entry.name.is_empty());
    }

    #[test]
    fn file_entry_from_temp_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let entry = FileEntry::new(dir.path().to_path_buf()).unwrap();
        assert!(entry.is_dir);
        assert_eq!(entry.size, 0);
    }

    // === format_size ===

    #[test]
    fn format_size_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let entry = FileEntry::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(entry.format_size(), "<DIR>");
    }

    #[test]
    fn format_size_file() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        write!(tmp, "abc").unwrap();
        let entry = FileEntry::new(tmp.path().to_path_buf()).unwrap();
        assert_eq!(entry.format_size(), "3 B");
    }

    // === format_date ===

    #[test]
    fn format_date_has_expected_pattern() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let entry = FileEntry::new(tmp.path().to_path_buf()).unwrap();
        let date = entry.format_date();
        // Формат: DD.MM.YYYY HH:MM
        assert_eq!(date.len(), 16, "unexpected date format: {date}");
        assert_eq!(&date[2..3], ".");
        assert_eq!(&date[5..6], ".");
        assert_eq!(&date[10..11], " ");
        assert_eq!(&date[13..14], ":");
    }
}