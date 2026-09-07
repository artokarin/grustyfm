//! Открытие файла во внешней программе.
//!
//! Список редакторов раньше был продублирован в панели и в обработчике F4;
//! теперь он один. Разница в поведении сохранена намеренно: двойной клик по
//! файлу сначала пробует системное приложение, а F4 сразу открывает редактор.

use std::path::Path;
use tracing::{debug, error};

/// Редакторы в порядке приоритета, если системного приложения нет.
const EDITORS: [&str; 5] = ["code", "gedit", "nano", "vim", "emacs"];

/// Запускает команду и дожидается её в пуле потоков, чтобы не плодить зомби.
fn spawn_detached(program: &str, file_path: &Path) -> bool {
    match std::process::Command::new(program).arg(file_path).spawn() {
        Ok(mut child) => {
            crate::thread_pool::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

/// Открывает файл в системном приложении по умолчанию.
///
/// Возвращает `false`, если `xdg-open` не удалось запустить.
pub fn in_default_app(file_path: &Path) -> bool {
    if spawn_detached("xdg-open", file_path) {
        debug!(path = %file_path.display(), "Opening file in system application");
        return true;
    }
    false
}

/// Открывает файл в первом доступном текстовом редакторе.
pub fn in_editor(file_path: &Path) {
    for editor in &EDITORS {
        if spawn_detached(editor, file_path) {
            debug!(path = %file_path.display(), editor, "Opening file in editor");
            return;
        }
    }

    error!(
        path = %file_path.display(),
        editors = %EDITORS.join(", "),
        "No suitable editor found, try installing one of the listed editors"
    );
}

/// Открывает файл: сначала системным приложением, при неудаче — редактором.
pub fn open_file(file_path: &Path) {
    if !in_default_app(file_path) {
        in_editor(file_path);
    }
}
