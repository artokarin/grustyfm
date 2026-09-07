//! Поиск схемы GSettings и создание объекта настроек.
//!
//! Схема — это установочные данные приложения, наравне с .desktop-файлом и иконками.
//! Поэтому её путь нельзя определять на этапе компиляции: каталог сборки существует
//! только на машине разработчика. В продакшне схема ищется в системных каталогах
//! ($XDG_DATA_DIRS/glib-2.0/schemas), куда её кладёт `make install`.

use gtk::gio::{self, Settings, SettingsSchemaSource};
use tracing::debug;

use crate::APP_ID;

/// Ищет схему настроек и создаёт по ней `Settings`.
///
/// Порядок поиска: системные каталоги схем, затем — только в debug-сборке — каталог
/// сборки, куда схему кладёт `build.rs`. Последнее нужно, чтобы `cargo run` работал
/// без установки в систему; в release-бинарник этот путь не попадает.
///
/// # Ошибки
///
/// Возвращает `Err` с текстом для пользователя, если схема не найдена нигде. Это
/// означает сломанную установку: `gio::Settings::new()` в таком случае аварийно
/// завершает процесс через `g_error()`, поэтому проверка выполняется заранее.
pub fn load() -> Result<Settings, String> {
    let system_source = SettingsSchemaSource::default();

    if let Some(schema) = system_source.as_ref().and_then(|src| src.lookup(APP_ID, true)) {
        debug!(schema = APP_ID, "Схема GSettings найдена в системных каталогах");
        return Ok(Settings::new_full(&schema, gio::SettingsBackend::NONE, None));
    }

    #[cfg(debug_assertions)]
    {
        let build_dir = env!("OUT_DIR");
        match SettingsSchemaSource::from_directory(build_dir, system_source.as_ref(), true) {
            Ok(source) => match source.lookup(APP_ID, true) {
                Some(schema) => {
                    debug!(dir = build_dir, "Схема GSettings взята из каталога сборки");
                    return Ok(Settings::new_full(&schema, gio::SettingsBackend::NONE, None));
                }
                None => tracing::warn!(dir = build_dir, schema = APP_ID, "Схемы нет в каталоге сборки"),
            },
            Err(error) => {
                tracing::warn!(dir = build_dir, %error, "Не удалось прочитать схемы из каталога сборки");
            }
        }
    }

    Err(format!(
        "Схема GSettings «{APP_ID}» не установлена.\n\
         Установите приложение: sudo make install"
    ))
}
