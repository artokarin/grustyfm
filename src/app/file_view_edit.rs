use gtk::ApplicationWindow;
use std::path::Path;
use tracing::{debug, error};

use super::AppWindow;

impl AppWindow {
    pub(crate) fn view_file(parent_window: &ApplicationWindow, file_path: &Path) {
        // Проверяем расширение файла для определения типа
        let extension = file_path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_lowercase();

        // Список бинарных расширений, которые нельзя отображать как текст
        let binary_extensions = [
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
            "zip", "rar", "7z", "tar", "gz", "bz2",
            "jpg", "jpeg", "png", "gif", "bmp", "tiff", "webp",
            "mp3", "wav", "flac", "ogg", "mp4", "avi", "mkv", "mov",
            "exe", "dll", "so", "dmg", "deb", "rpm",
            "iso", "img", "bin", "db", "sqlite"
        ];

        // Если это известный бинарный файл, предлагаем открыть во внешнем приложении
        if binary_extensions.contains(&extension.as_str()) {
            let content = format!(
                "Файл '{}' является бинарным файлом типа '.{}'.\n\n\
                Встроенный просмотрщик не может отобразить содержимое этого файла.\n\n\
                Используйте F4 для открытия во внешнем приложении или \
                дважды щелкните по файлу для открытия в системном приложении по умолчанию.",
                file_path.file_name().unwrap_or_default().to_string_lossy(),
                extension
            );

            Self::show_content_viewer(parent_window, file_path, &content);
            return;
        }

        // Для остальных файлов пробуем читать как текст
        let content = match std::fs::read_to_string(file_path) {
            Ok(content) => {
                if content.len() > 1024 * 1024 {  // Ограничиваем размер файла 1MB
                    format!("Файл слишком большой для просмотра (размер: {} байт)", content.len())
                } else {
                    content
                }
            }
            Err(_) => {
                // Попробуем прочитать как бинарный файл и проверить, является ли он текстовым
                match std::fs::read(file_path) {
                    Ok(bytes) => {
                        if bytes.len() > 1024 * 1024 {
                            format!("Файл слишком большой для просмотра (размер: {} байт)", bytes.len())
                        } else if bytes.is_empty() {
                            "Файл пуст".to_string()
                        } else {
                            // Проверяем первые 1024 байта на наличие нулевых байтов (признак бинарного файла)
                            let sample_size = std::cmp::min(1024, bytes.len());
                            let sample = &bytes[..sample_size];

                            if sample.contains(&0) {
                                format!(
                                    "Бинарный файл (размер: {} байт)\n\n\
                                    Используйте F4 для открытия во внешнем приложении.",
                                    bytes.len()
                                )
                            } else {
                                // Пытаемся интерпретировать как UTF-8
                                String::from_utf8_lossy(&bytes).to_string()
                            }
                        }
                    }
                    Err(err) => format!("Ошибка чтения файла: {}", err)
                }
            }
        };

        Self::show_content_viewer(parent_window, file_path, &content);
    }

    pub(crate) fn edit_file(file_path: &Path) {
        // Пробуем различные редакторы в порядке приоритета
        let editors = ["code", "gedit", "nano", "vim", "emacs"];

        for editor in &editors {
            if let Ok(mut child) = std::process::Command::new(editor)
                .arg(file_path)
                .spawn()
            {
                debug!(path = %file_path.display(), editor, "Opening file in editor");
                // Запускаем в фоновом режиме
                crate::thread_pool::spawn(move || {
                    let _ = child.wait();
                });
                return;
            }
        }

        // Если ни один редактор не найден, выводим сообщение
        error!(
            path = %file_path.display(),
            editors = %editors.join(", "),
            "No suitable editor found, try installing one of the listed editors"
        );
    }
}
