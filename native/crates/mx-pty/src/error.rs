//! Errors returned by the PTY manager.

use std::path::PathBuf;

use mx_proto::{ErrorObject, ErrorReason};

/// Everything that can go wrong in this crate.
#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    /// No PTY with this id (never existed, or already closed).
    #[error("no PTY with id {0}")]
    NotFound(String),
    /// The PTY's process has exited; it can no longer take input.
    #[error("PTY {0} is not running")]
    NotRunning(String),
    /// Columns or rows out of range (1..=1000 columns, 1..=500 rows).
    #[error("invalid terminal size {cols}x{rows}")]
    InvalidSize { cols: u16, rows: u16 },
    /// The working directory does not exist or is not a directory.
    #[error("working directory {} is not a directory", .0.display())]
    InvalidCwd(PathBuf),
    /// A log path that is unsafe or unusable: it contains `..`, passes
    /// through a symlink below the worktree, already exists, or (for
    /// [`script_log_path`](crate::script_log_path)) has a bad script kind.
    #[error("refusing log path {}: {reason}", .path.display())]
    InvalidLogPath { path: PathBuf, reason: String },
    /// Opening the PTY or starting the process failed.
    #[error("failed to start PTY: {0}")]
    Spawn(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl PtyError {
    /// The typed `data.reason` for this error, or `None` when it is a
    /// parameter error (JSON-RPC -32602).
    pub fn reason(&self) -> Option<ErrorReason> {
        match self {
            PtyError::NotFound(_) => Some(ErrorReason::NotFound),
            PtyError::NotRunning(_) | PtyError::InvalidCwd(_) | PtyError::InvalidLogPath { .. } => {
                Some(ErrorReason::InvalidState)
            }
            PtyError::InvalidSize { .. } => None,
            PtyError::Spawn(_) | PtyError::Io(_) => Some(ErrorReason::Internal),
        }
    }

    /// The JSON-RPC error object the daemon should answer with.
    pub fn to_error_object(&self) -> ErrorObject {
        match self.reason() {
            Some(reason) => ErrorObject::app(reason, self.to_string()),
            None => ErrorObject::invalid_params(self.to_string()),
        }
    }
}

pub type Result<T, E = PtyError> = std::result::Result<T, E>;
