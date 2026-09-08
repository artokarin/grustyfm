use gtk::ApplicationWindow;
use std::path::Path;
use tr::tr;

use super::AppWindow;

impl AppWindow {
    pub(crate) fn view_file(parent_window: &ApplicationWindow, file_path: &Path) {
        // The extension is what tells us the type
        let extension = file_path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_lowercase();

        // Binary extensions that cannot be shown as text
        let binary_extensions = [
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
            "zip", "rar", "7z", "tar", "gz", "bz2",
            "jpg", "jpeg", "png", "gif", "bmp", "tiff", "webp",
            "mp3", "wav", "flac", "ogg", "mp4", "avi", "mkv", "mov",
            "exe", "dll", "so", "dmg", "deb", "rpm",
            "iso", "img", "bin", "db", "sqlite"
        ];

        // A known binary file: offer to open it in an external application
        if binary_extensions.contains(&extension.as_str()) {
            let content = tr!(
                "The file \"{}\" is a binary file of type \".{}\".\n\nThe built-in viewer cannot show its contents.\n\nPress F4 to open it in an external application, or double-click it to open it in the system's default application.",
                file_path.file_name().unwrap_or_default().to_string_lossy(),
                extension
            );

            Self::show_content_viewer(parent_window, file_path, &content);
            return;
        }

        // Everything else is tried as text
        let content = match std::fs::read_to_string(file_path) {
            Ok(content) => {
                if content.len() > 1024 * 1024 {  // Cap the viewer at 1MB
                    tr!("The file is too large to view (size: {n} byte)"
                        | "The file is too large to view (size: {n} bytes)" % content.len())
                } else {
                    content
                }
            }
            Err(_) => {
                // Read it as bytes and see whether it is text after all
                match std::fs::read(file_path) {
                    Ok(bytes) => {
                        if bytes.len() > 1024 * 1024 {
                            tr!("The file is too large to view (size: {n} byte)"
                                | "The file is too large to view (size: {n} bytes)" % bytes.len())
                        } else if bytes.is_empty() {
                            tr!("The file is empty")
                        } else {
                            // Null bytes in the first 1024 give a binary file away
                            let sample_size = std::cmp::min(1024, bytes.len());
                            let sample = &bytes[..sample_size];

                            if sample.contains(&0) {
                                tr!("A binary file (size: {n} byte)\n\nPress F4 to open it in an external application."
                                    | "A binary file (size: {n} bytes)\n\nPress F4 to open it in an external application."
                                    % bytes.len())
                            } else {
                                // Try to make UTF-8 of it
                                String::from_utf8_lossy(&bytes).to_string()
                            }
                        }
                    }
                    Err(err) => tr!("Error reading the file: {}", err)
                }
            }
        };

        Self::show_content_viewer(parent_window, file_path, &content);
    }

    pub(crate) fn edit_file(file_path: &Path) {
        crate::open_with::in_editor(file_path);
    }
}
