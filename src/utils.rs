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