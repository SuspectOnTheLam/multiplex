//! The crate's error type. Every variant maps to a protocols.md §1 reason code.

use std::io;
use std::path::PathBuf;

use mx_proto::ErrorReason;

/// Result alias for this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong in the git layer.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The path is not inside a git working tree (or is a bare repository).
    #[error("{} is not a git repository", path.display())]
    NotAGitRepo { path: PathBuf },

    /// The repository has no commits yet.
    #[error("the repository has no commits yet")]
    NoCommits,

    /// A checkpoint operation was asked to run somewhere other than the
    /// top of a worktree. It would otherwise touch an enclosing repository.
    #[error("{} is not the top of a git worktree (toplevel is {})", path.display(), toplevel.display())]
    NotWorktreeRoot { path: PathBuf, toplevel: PathBuf },

    /// The repository is in a state the operation cannot safely handle
    /// (for example a checkpoint that cannot be applied to the current HEAD).
    #[error("{0}")]
    InvalidState(String),

    /// A merge, rebase, cherry-pick or revert is in progress.
    #[error("a {operation} is in progress in this worktree; finish or abort it first")]
    GitBusy { operation: &'static str },

    /// The index has unmerged (conflicted) entries.
    #[error("the index has unmerged entries; resolve the conflicts first")]
    Unmerged,

    /// The target path already exists and is not an empty directory.
    #[error("{} already exists", path.display())]
    PathOccupied { path: PathBuf },

    /// A local branch with this name already exists.
    #[error("branch {branch:?} already exists")]
    BranchExists { branch: String },

    /// The branch is checked out in another worktree.
    #[error("branch {branch:?} is checked out at {}", path.display())]
    BranchCheckedOut { branch: String, path: PathBuf },

    /// A revision, checkpoint or ref does not exist.
    #[error("not found: {what}")]
    NotFound { what: String },

    /// A name (branch, checkpoint id, ref) is not acceptable to git.
    #[error("invalid {kind} name {name:?}")]
    InvalidName { kind: &'static str, name: String },

    /// The GitHub CLI is not installed or not on PATH.
    #[error("the GitHub CLI (gh) is not installed")]
    GhMissing,

    /// The GitHub CLI failed.
    #[error("gh failed: {message}")]
    GhFailed { message: String },

    /// A git command exited unsuccessfully.
    #[error("{command} failed{}: {}", code.map(|c| format!(" (exit {c})")).unwrap_or_default(), summarize(stderr))]
    GitFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },

    /// A git command did not finish in time and was killed.
    #[error("{command} timed out")]
    Timeout { command: String },

    /// A filesystem operation failed.
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },

    /// Something git printed could not be understood.
    #[error("unexpected git output: {0}")]
    Unexpected(String),

    /// An M2 operation failed in a way clients tell apart: `reason` plus a
    /// finer `kind` (protocols.md §1 "error sub-codes", e.g. `GIT_FAILED` /
    /// `rejected`) and the tool's output (tail kept).
    #[error("{message}")]
    Op {
        reason: ErrorReason,
        kind: Option<&'static str>,
        message: String,
        output: Option<String>,
    },
}

/// The most tool output an error carries (`data.output`), tail kept.
pub const MAX_ERROR_OUTPUT_CHARS: usize = 8000;

/// The last [`MAX_ERROR_OUTPUT_CHARS`] characters of `text`, trimmed.
pub fn output_tail(text: &str) -> String {
    let t = text.trim();
    let n = t.chars().count();
    if n <= MAX_ERROR_OUTPUT_CHARS {
        return t.to_owned();
    }
    t.chars().skip(n - MAX_ERROR_OUTPUT_CHARS).collect()
}

impl Error {
    /// The protocols.md §1 reason code for this error.
    pub fn reason(&self) -> ErrorReason {
        match self {
            Error::NotAGitRepo { .. } => ErrorReason::NotAGitRepo,
            Error::NoCommits => ErrorReason::NoCommits,
            Error::NotWorktreeRoot { .. } | Error::InvalidState(_) => ErrorReason::InvalidState,
            Error::GitBusy { .. } | Error::Unmerged => ErrorReason::GitBusy,
            Error::PathOccupied { .. } => ErrorReason::PathOccupied,
            Error::BranchExists { .. } => ErrorReason::BranchExists,
            Error::BranchCheckedOut { .. } => ErrorReason::BranchCheckedOut,
            Error::NotFound { .. } => ErrorReason::NotFound,
            Error::InvalidName { .. } => ErrorReason::GitFailed,
            Error::GhMissing => ErrorReason::GhMissing,
            Error::GhFailed { .. } => ErrorReason::GhFailed,
            Error::GitFailed { .. } | Error::Timeout { .. } | Error::Unexpected(_) => {
                ErrorReason::GitFailed
            }
            Error::Io { .. } => ErrorReason::Internal,
            Error::Op { reason, .. } => *reason,
        }
    }

    /// The finer sub-code (`data.kind`), if any.
    pub fn kind(&self) -> Option<&'static str> {
        match self {
            Error::Op { kind, .. } => *kind,
            _ => None,
        }
    }

    /// The tool output to show (`data.output`), if any.
    pub fn output(&self) -> Option<&str> {
        match self {
            Error::Op { output, .. } => output.as_deref(),
            _ => None,
        }
    }

    /// An [`Error::Op`].
    pub fn op(
        reason: ErrorReason,
        kind: Option<&'static str>,
        message: impl Into<String>,
        output: Option<String>,
    ) -> Self {
        Error::Op {
            reason,
            kind,
            message: message.into(),
            output: output.map(|o| output_tail(&o)).filter(|o| !o.is_empty()),
        }
    }

    /// The stderr of a failed git command, if this is one.
    pub fn stderr(&self) -> Option<&str> {
        match self {
            Error::GitFailed { stderr, .. } => Some(stderr),
            _ => None,
        }
    }

    pub(crate) fn io(context: impl Into<String>, source: io::Error) -> Self {
        Error::Io {
            context: context.into(),
            source,
        }
    }

    pub(crate) fn not_found(what: impl Into<String>) -> Self {
        Error::NotFound { what: what.into() }
    }
}

/// The last few non-empty lines of stderr, for messages.
pub(crate) fn summarize(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(3);
    let text = lines[start..].join("\n");
    if text.is_empty() {
        "no error output".to_string()
    } else {
        text
    }
}

/// Attach a path or action to an io::Error.
pub(crate) trait IoContext<T> {
    fn ctx(self, context: impl FnOnce() -> String) -> Result<T>;
}

impl<T> IoContext<T> for io::Result<T> {
    fn ctx(self, context: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|e| Error::io(context(), e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons() {
        assert_eq!(
            Error::GitBusy { operation: "merge" }.reason(),
            ErrorReason::GitBusy
        );
        assert_eq!(Error::Unmerged.reason(), ErrorReason::GitBusy);
        assert_eq!(Error::GhMissing.reason(), ErrorReason::GhMissing);
        assert_eq!(
            Error::NotWorktreeRoot {
                path: "/a/b".into(),
                toplevel: "/a".into()
            }
            .reason(),
            ErrorReason::InvalidState
        );
        assert_eq!(
            Error::InvalidState("x".into()).reason(),
            ErrorReason::InvalidState
        );
        let e = Error::GitFailed {
            command: "git worktree add".into(),
            code: Some(128),
            stderr: "hint: x\n\nfatal: one\nfatal: two\nfatal: three\nfatal: four\n".into(),
        };
        assert_eq!(e.reason(), ErrorReason::GitFailed);
        assert_eq!(
            e.to_string(),
            "git worktree add failed (exit 128): fatal: two\nfatal: three\nfatal: four"
        );
    }
}
