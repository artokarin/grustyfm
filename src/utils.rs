use std::path::Path;

/// Проверяет, является ли файл скрытым (начинается с точки в Unix)
pub fn is_hidden_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.starts_with('.'))
        .unwrap_or(false)
}

/// Получает иконку для файла в зависимости от его типа
///
/// `is_broken_symlink` — ссылка, у которой не резолвится цель: показывать её
/// с обычной иконкой «текстовый файл» значило бы вводить в заблуждение.
pub fn get_file_icon(path: &Path, is_dir: bool, is_broken_symlink: bool) -> &'static str {
    if is_broken_symlink {
        return "dialog-warning-symbolic";
    }

    if is_dir {
        return "folder-symbolic";
    }

    if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
        match extension.to_lowercase().as_str() {
            "txt" | "md" | "readme" => "text-x-generic-symbolic",
            "rs" | "py" | "js" | "html" | "css" | "c" | "cpp" | "java" => "text-x-script-symbolic",
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "svg" => "image-x-generic-symbolic",
            "mp3" | "wav" | "ogg" | "flac" => "audio-x-generic-symbolic",
            "mp4" | "avi" | "mkv" | "mov" => "video-x-generic-symbolic",
            "pdf" => "application-pdf-symbolic",
            "zip" | "tar" | "gz" | "7z" | "rar" => "package-x-generic-symbolic",
            _ => "text-x-generic-symbolic",
        }
    } else {
        "text-x-generic-symbolic"
    }
}

/// Существует ли запись в каталоге — без перехода по символической ссылке.
///
/// `Path::exists` резолвит ссылку, поэтому битая ссылка для него не существует:
/// её нельзя было выбрать источником операции, а занятое ею имя не считалось
/// конфликтом, и `fs::rename` молча её затирал.
pub fn path_exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Один ли это объект файловой системы.
///
/// Сравниваются устройство и inode, а не пути: одна и та же папка может быть
/// открыта в панелях разными путями через символическую ссылку, а у файла может
/// быть жёсткая ссылка — сравнение путей такие случаи пропускает.
#[cfg(unix)]
pub fn is_same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (a.metadata(), b.metadata()) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
pub fn is_same_file(_a: &Path, _b: &Path) -> bool {
    false
}

/// Лежит ли `inner` внутри `outer` (или совпадает с ним).
pub fn is_inside(inner: &Path, outer: &Path) -> bool {
    match (inner.canonicalize(), outer.canonicalize()) {
        (Ok(inner), Ok(outer)) => inner.starts_with(outer),
        _ => false,
    }
}

/// Причина, по которой переносить эти объекты в `target_dir` нельзя.
///
/// Копирование файла в себя не бессмысленно, а разрушительно: цель открывается
/// с усечением до чтения источника, и файл обнуляется. Условие выводится из
/// самих путей, а не из текущего каталога панели, — так его можно проверить
/// без GTK.
pub fn transfer_block_reason(sources: &[std::path::PathBuf], target_dir: &Path) -> Option<&'static str> {
    for source in sources {
        if let Some(parent) = source.parent() {
            if is_same_file(parent, target_dir) {
                return Some("Источник и приёмник — одна и та же папка");
            }
        }

        if source.is_dir() && is_inside(target_dir, source) {
            return Some("Нельзя поместить папку внутрь самой себя");
        }
    }

    None
}

/// Очищает строку от null байтов для безопасного использования с GTK
pub fn sanitize_string_for_gtk(input: &str) -> String {
    input.chars()
        .filter(|&c| c != '\0')
        .collect()
}

/// Форматирует путь для отображения в UI
pub fn format_path_for_display(path: &Path) -> String {
    sanitize_string_for_gtk(&path.to_string_lossy())
}

/// Форматирует размер в байтах для отображения в UI
pub fn format_file_size(size: u64) -> String {
    const UNITS: &[&str] = &["Б", "КБ", "МБ", "ГБ", "ТБ"];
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    // === is_hidden_file ===

    #[test]
    fn hidden_file_detected() {
        assert!(is_hidden_file(Path::new("/home/.bashrc")));
        assert!(is_hidden_file(Path::new(".hidden")));
    }

    #[test]
    fn visible_file_not_hidden() {
        assert!(!is_hidden_file(Path::new("/home/file.txt")));
        assert!(!is_hidden_file(Path::new("readme")));
    }

    #[test]
    fn root_path_not_hidden() {
        assert!(!is_hidden_file(Path::new("/")));
    }

    // === get_file_icon ===

    #[test]
    fn directory_icon() {
        assert_eq!(get_file_icon(Path::new("dir"), true, false), "folder-symbolic");
    }

    #[test]
    fn code_file_icon() {
        assert_eq!(get_file_icon(Path::new("main.rs"), false, false), "text-x-script-symbolic");
        assert_eq!(get_file_icon(Path::new("app.py"), false, false), "text-x-script-symbolic");
    }

    #[test]
    fn image_file_icon() {
        assert_eq!(get_file_icon(Path::new("photo.png"), false, false), "image-x-generic-symbolic");
        assert_eq!(get_file_icon(Path::new("pic.JPG"), false, false), "image-x-generic-symbolic");
    }

    #[test]
    fn audio_file_icon() {
        assert_eq!(get_file_icon(Path::new("song.mp3"), false, false), "audio-x-generic-symbolic");
    }

    #[test]
    fn video_file_icon() {
        assert_eq!(get_file_icon(Path::new("clip.mp4"), false, false), "video-x-generic-symbolic");
    }

    #[test]
    fn archive_file_icon() {
        assert_eq!(get_file_icon(Path::new("data.zip"), false, false), "package-x-generic-symbolic");
        assert_eq!(get_file_icon(Path::new("data.tar"), false, false), "package-x-generic-symbolic");
    }

    #[test]
    fn pdf_file_icon() {
        assert_eq!(get_file_icon(Path::new("doc.pdf"), false, false), "application-pdf-symbolic");
    }

    #[test]
    fn unknown_extension_icon() {
        assert_eq!(get_file_icon(Path::new("data.xyz"), false, false), "text-x-generic-symbolic");
    }

    #[test]
    fn no_extension_icon() {
        assert_eq!(get_file_icon(Path::new("Makefile"), false, false), "text-x-generic-symbolic");
    }

    #[test]
    fn broken_symlink_icon_wins_over_extension() {
        assert_eq!(get_file_icon(Path::new("a.txt"), false, true), "dialog-warning-symbolic");
        assert_eq!(get_file_icon(Path::new("dir"), true, true), "dialog-warning-symbolic");
    }

    // === path_exists ===

    #[test]
    fn path_exists_sees_broken_symlink() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::TempDir::new().unwrap();
        let link = dir.path().join("broken.link");
        symlink("/nonexistent_target_12345", &link).unwrap();

        assert!(path_exists(&link));
        assert!(!link.exists(), "предпосылка: exists() идёт по ссылке");
    }

    #[test]
    fn path_exists_matches_exists_for_real_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"hi").unwrap();

        assert!(path_exists(&file));
        assert!(path_exists(dir.path()));
        assert!(!path_exists(&dir.path().join("nope")));
    }

    // === is_same_file / is_inside / transfer_block_reason ===

    #[cfg(unix)]
    #[test]
    fn same_file_sees_through_symlinked_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("docs");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(is_same_file(&real, &link), "одна папка разными путями");
        assert!(!is_same_file(&real, tmp.path()));
    }

    #[test]
    fn is_inside_detects_subtree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outer = tmp.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        let sibling = tmp.path().join("sibling");
        std::fs::create_dir(&sibling).unwrap();

        assert!(is_inside(&inner, &outer));
        assert!(is_inside(&outer, &outer), "совпадение тоже считается");
        assert!(!is_inside(&sibling, &outer));
    }

    #[test]
    fn block_reason_for_file_from_target_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();

        assert_eq!(
            transfer_block_reason(&[file], tmp.path()),
            Some("Источник и приёмник — одна и та же папка")
        );
    }

    #[test]
    fn block_reason_absent_for_other_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();

        assert_eq!(transfer_block_reason(&[file], &target), None);
    }

    #[test]
    fn block_reason_for_directory_into_own_subtree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outer = tmp.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();

        assert_eq!(
            transfer_block_reason(&[outer], &inner),
            Some("Нельзя поместить папку внутрь самой себя")
        );
    }

    #[test]
    fn block_reason_absent_for_sibling_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source_dir = tmp.path().join("src/data");
        std::fs::create_dir_all(&source_dir).unwrap();
        let target = tmp.path().join("dst");
        std::fs::create_dir(&target).unwrap();

        assert_eq!(transfer_block_reason(&[source_dir], &target), None);
    }

    // === sanitize_string_for_gtk ===

    #[test]
    fn sanitize_removes_null_bytes() {
        assert_eq!(sanitize_string_for_gtk("he\0llo"), "hello");
        assert_eq!(sanitize_string_for_gtk("\0\0"), "");
    }

    #[test]
    fn sanitize_preserves_normal_string() {
        assert_eq!(sanitize_string_for_gtk("hello world"), "hello world");
        assert_eq!(sanitize_string_for_gtk("Привет"), "Привет");
    }

    // === format_path_for_display ===

    #[test]
    fn format_path_normal() {
        assert_eq!(format_path_for_display(Path::new("/home/user")), "/home/user");
    }

    // === format_file_size ===

    #[test]
    fn size_zero_bytes() {
        assert_eq!(format_file_size(0), "0 Б");
    }

    #[test]
    fn size_bytes() {
        assert_eq!(format_file_size(512), "512 Б");
    }

    #[test]
    fn size_exact_kb() {
        assert_eq!(format_file_size(1024), "1.0 КБ");
    }

    #[test]
    fn size_mb() {
        assert_eq!(format_file_size(1024 * 1024 + 512 * 1024), "1.5 МБ");
    }

    #[test]
    fn size_gb() {
        assert_eq!(format_file_size(1024 * 1024 * 1024), "1.0 ГБ");
    }

    #[test]
    fn size_tb() {
        assert_eq!(format_file_size(1024u64 * 1024 * 1024 * 1024), "1.0 ТБ");
    }
}