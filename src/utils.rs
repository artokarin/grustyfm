use std::path::Path;

/// Проверяет, является ли файл скрытым (начинается с точки в Unix)
pub fn is_hidden_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.starts_with('.'))
        .unwrap_or(false)
}

/// Получает иконку для файла в зависимости от его типа
pub fn get_file_icon(path: &Path, is_dir: bool) -> &'static str {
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

/// Проверяет права доступа на чтение директории
pub fn can_read_directory(path: &Path) -> bool {
    std::fs::read_dir(path).is_ok()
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
        assert_eq!(get_file_icon(Path::new("dir"), true), "folder-symbolic");
    }

    #[test]
    fn code_file_icon() {
        assert_eq!(get_file_icon(Path::new("main.rs"), false), "text-x-script-symbolic");
        assert_eq!(get_file_icon(Path::new("app.py"), false), "text-x-script-symbolic");
    }

    #[test]
    fn image_file_icon() {
        assert_eq!(get_file_icon(Path::new("photo.png"), false), "image-x-generic-symbolic");
        assert_eq!(get_file_icon(Path::new("pic.JPG"), false), "image-x-generic-symbolic");
    }

    #[test]
    fn audio_file_icon() {
        assert_eq!(get_file_icon(Path::new("song.mp3"), false), "audio-x-generic-symbolic");
    }

    #[test]
    fn video_file_icon() {
        assert_eq!(get_file_icon(Path::new("clip.mp4"), false), "video-x-generic-symbolic");
    }

    #[test]
    fn archive_file_icon() {
        assert_eq!(get_file_icon(Path::new("data.zip"), false), "package-x-generic-symbolic");
        assert_eq!(get_file_icon(Path::new("data.tar"), false), "package-x-generic-symbolic");
    }

    #[test]
    fn pdf_file_icon() {
        assert_eq!(get_file_icon(Path::new("doc.pdf"), false), "application-pdf-symbolic");
    }

    #[test]
    fn unknown_extension_icon() {
        assert_eq!(get_file_icon(Path::new("data.xyz"), false), "text-x-generic-symbolic");
    }

    #[test]
    fn no_extension_icon() {
        assert_eq!(get_file_icon(Path::new("Makefile"), false), "text-x-generic-symbolic");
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

    // === can_read_directory ===

    #[test]
    fn can_read_existing_dir() {
        assert!(can_read_directory(Path::new("/")));
    }

    #[test]
    fn cannot_read_nonexistent_dir() {
        assert!(!can_read_directory(Path::new("/nonexistent_dir_12345")));
    }
}