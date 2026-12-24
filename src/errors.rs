// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;

use tr::tr;

/// A typed file-manager error.
#[derive(Debug, thiserror::Error)]
pub enum FmError {
    /// An I/O error carrying the path it happened on.
    #[error("{context}: {source}")]
    Io { source: std::io::Error, context: String },

    /// What is copied could not be read: whether to go on without it is asked
    /// ([`crate::unreadable`]).
    #[error("{context}: {source}")]
    Unreadable { source: std::io::Error, context: String },

    /// The operation was cancelled by the user.
    #[error("{}", tr!("The operation was cancelled by the user"))]
    Cancelled,

    /// The file name could not be taken from the path.
    #[error("{}", tr!("Could not take a file name from the path: {}", crate::utils::format_path_for_display(.0)))]
    NoFileName(PathBuf),

    /// Source and target are one and the same filesystem object.
    #[error("{}", tr!("Source and target are the same file: {}", crate::utils::format_path_for_display(.0)))]
    SameFile(PathBuf),
}

pub type FmResult<T> = Result<T, FmError>;

impl FmError {
    /// Wraps a `std::io::Error` with the operation and path it came from.
    ///
    /// A GIO call whose `Cancellable` was cancelled comes back as an `io::Error` like any
    /// other; it is recognised here and becomes [`Self::Cancelled`], so a cancelled copy
    /// reads as cancelled whichever call it was stopped in. Here, and not only in
    /// [`IoContext::io_ctx`]: a copy stopped just as it was making a file, whose error is
    /// looked at before it is wrapped, said that it had failed.
    pub fn io(source: std::io::Error, context: impl Into<String>) -> Self {
        if crate::gfile::is_cancelled(&source) {
            return Self::Cancelled;
        }
        Self::Io { source, context: context.into() }
    }

    /// [`Self::io`] of reading what is copied.
    pub fn unreadable(source: std::io::Error, context: impl Into<String>) -> Self {
        match Self::io(source, context) {
            Self::Io { source, context } => Self::Unreadable { source, context },
            other => other,
        }
    }

    pub fn is_unreadable(&self) -> bool {
        matches!(self, Self::Unreadable { .. })
    }

    /// Why, in a few words and without the path, for where that has been said.
    pub fn reason(&self) -> String {
        use std::io::ErrorKind;
        match self {
            Self::Io { source, .. } | Self::Unreadable { source, .. } => match source.kind() {
                ErrorKind::PermissionDenied => tr!("no permission to read it"),
                ErrorKind::NotFound => tr!("it is not there any more"),
                _ => source.to_string(),
            },
            other => other.to_string(),
        }
    }

    /// Returns `true` when the error is a cancellation by the user.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// Whether the error is something already being where a new file, folder or link was
    /// to be made: `AlreadyExists`.
    pub fn is_already_there(&self) -> bool {
        matches!(self, Self::Io { source, .. } if source.kind() == std::io::ErrorKind::AlreadyExists)
    }
}

/// Convenience trait for attaching context to an `io::Result`.
pub trait IoContext<T> {
    fn io_ctx(self, context: impl FnOnce() -> String) -> FmResult<T>;

    /// [`Self::io_ctx`] of reading what is copied: [`FmError::Unreadable`].
    fn read_ctx(self, context: impl FnOnce() -> String) -> FmResult<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    /// By [`FmError::io`]: a call that was cancelled comes out as [`FmError::Cancelled`].
    fn io_ctx(self, context: impl FnOnce() -> String) -> FmResult<T> {
        self.map_err(|error| FmError::io(error, context()))
    }

    fn read_ctx(self, context: impl FnOnce() -> String) -> FmResult<T> {
        self.map_err(|error| FmError::unreadable(error, context()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn io_constructor_stores_context() {
        let err = FmError::io(io::Error::new(io::ErrorKind::NotFound, "nf"), "Opening /tmp/x");
        match &err {
            FmError::Io { context, .. } => assert_eq!(context, "Opening /tmp/x"),
            _ => panic!("expected Io variant"),
        }
    }

    /// A copy stopped in the middle of a read is one that was stopped, and asks nothing.
    #[test]
    fn a_cancelled_read_is_a_cancellation() {
        let cancelled = crate::gfile::let_go();
        assert!(FmError::unreadable(cancelled, "ctx").is_cancelled());
        let refused = FmError::unreadable(io::ErrorKind::PermissionDenied.into(), "Opening /x");
        assert!(refused.is_unreadable() && !refused.is_already_there());
        assert!(refused.to_string().starts_with("Opening /x: "));
        assert!(!refused.reason().contains("/x"));
    }

    #[test]
    fn is_cancelled_true_for_cancelled() {
        assert!(FmError::Cancelled.is_cancelled());
    }

    #[test]
    fn a_cancelled_gio_call_becomes_a_cancellation() {
        use gio::prelude::*;
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        let result = crate::gfile::query(std::path::Path::new("/"), false, &cancellable)
            .io_ctx(|| "ctx".to_string());
        assert!(result.unwrap_err().is_cancelled());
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
        let err =
            FmError::io(io::Error::new(io::ErrorKind::NotFound, "not found"), "Reading the file");
        let msg = err.to_string();
        assert!(msg.contains("Reading the file"), "got: {msg}");
        assert!(msg.contains("not found"), "got: {msg}");
    }

    #[test]
    fn display_no_file_name() {
        let msg = FmError::NoFileName(PathBuf::from("/foo")).to_string();
        assert!(msg.contains("/foo"), "got: {msg}");
    }

    #[test]
    fn io_ctx_ok_passes_through() {
        let result: io::Result<i32> = Ok(42);
        assert_eq!(result.io_ctx(|| "ctx".into()).unwrap(), 42);
    }

    #[test]
    fn io_ctx_err_wraps_with_context() {
        let result: io::Result<i32> = Err(io::Error::other("fail"));
        let err = result.io_ctx(|| "my context".into()).unwrap_err();
        match err {
            FmError::Io { context, .. } => assert_eq!(context, "my context"),
            _ => panic!("expected Io variant"),
        }
    }
}
