use std::path::PathBuf;

/// Типизированная ошибка файлового менеджера.
#[derive(Debug, thiserror::Error)]
pub enum FmError {
    /// Ошибка ввода-вывода с контекстом пути.
    #[error("{context}: {source}")]
    Io {
        source: std::io::Error,
        context: String,
    },

    /// Операция отменена пользователем.
    #[error("Операция отменена пользователем")]
    Cancelled,

    /// Не удалось получить имя файла из пути.
    #[error("Не удалось получить имя из пути: {0}")]
    NoFileName(PathBuf),

    /// Файл не принадлежит ни одному из исходных путей.
    #[error("Файл не принадлежит ни одному из исходных путей: {0}")]
    OrphanFile(PathBuf),

    /// Не удалось построить относительный путь.
    #[error("Не удалось получить относительный путь: {child} относительно {base}")]
    StripPrefix { child: PathBuf, base: PathBuf },
}

pub type FmResult<T> = Result<T, FmError>;

impl FmError {
    /// Оборачивает `std::io::Error` с контекстом операции и пути.
    pub fn io(source: std::io::Error, context: impl Into<String>) -> Self {
        Self::Io {
            source,
            context: context.into(),
        }
    }

    /// Возвращает `true`, если ошибка — отмена пользователем.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

/// Трейт для удобного добавления контекста к `io::Result`.
pub trait IoContext<T> {
    fn io_ctx(self, context: impl FnOnce() -> String) -> FmResult<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn io_ctx(self, context: impl FnOnce() -> String) -> FmResult<T> {
        self.map_err(|e| FmError::io(e, context()))
    }
}
