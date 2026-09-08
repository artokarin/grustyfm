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

    /// Источник и цель — один и тот же объект файловой системы.
    #[error("Источник и цель — один и тот же файл: {0}")]
    SameFile(PathBuf),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn io_constructor_stores_context() {
        let err = FmError::io(io::Error::new(io::ErrorKind::NotFound, "nf"), "Открытие /tmp/x");
        match &err {
            FmError::Io { context, .. } => assert_eq!(context, "Открытие /tmp/x"),
            _ => panic!("expected Io variant"),
        }
    }

    #[test]
    fn is_cancelled_true_for_cancelled() {
        assert!(FmError::Cancelled.is_cancelled());
    }

    #[test]
    fn is_cancelled_false_for_io() {
        let err = FmError::io(io::Error::other("x"), "ctx");
        assert!(!err.is_cancelled());
    }

    #[test]
    fn is_cancelled_false_for_no_file_name() {
        assert!(!FmError::NoFileName(PathBuf::from("/")).is_cancelled());
    }

    #[test]
    fn display_io_includes_context_and_source() {
        let err = FmError::io(io::Error::new(io::ErrorKind::NotFound, "not found"), "Чтение файла");
        let msg = err.to_string();
        assert!(msg.contains("Чтение файла"), "got: {msg}");
        assert!(msg.contains("not found"), "got: {msg}");
    }

    #[test]
    fn display_no_file_name() {
        let msg = FmError::NoFileName(PathBuf::from("/foo")).to_string();
        assert!(msg.contains("/foo"), "got: {msg}");
    }

    #[test]
    fn display_orphan_file() {
        let msg = FmError::OrphanFile(PathBuf::from("/bar")).to_string();
        assert!(msg.contains("/bar"), "got: {msg}");
    }

    #[test]
    fn display_strip_prefix() {
        let msg = FmError::StripPrefix {
            child: PathBuf::from("/a/b"),
            base: PathBuf::from("/c"),
        }.to_string();
        assert!(msg.contains("/a/b"), "got: {msg}");
        assert!(msg.contains("/c"), "got: {msg}");
    }

    #[test]
    fn io_ctx_ok_passes_through() {
        let result: io::Result<i32> = Ok(42);
        assert_eq!(result.io_ctx(|| "ctx".into()).unwrap(), 42);
    }

    #[test]
    fn io_ctx_err_wraps_with_context() {
        let result: io::Result<i32> = Err(io::Error::other("fail"));
        let err = result.io_ctx(|| "мой контекст".into()).unwrap_err();
        match err {
            FmError::Io { context, .. } => assert_eq!(context, "мой контекст"),
            _ => panic!("expected Io variant"),
        }
    }
}
