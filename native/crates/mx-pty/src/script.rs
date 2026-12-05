//! Scripts (setup / run / archive) in a PTY, logged to a file (§2.8).

use std::path::{Path, PathBuf};

use tokio::sync::watch;

use crate::error::{PtyError, Result};
use crate::manager::wait_exit;
use crate::types::SpawnOptions;

/// Longest accepted script kind in [`script_log_path`].
const MAX_KIND_LEN: usize = 32;

/// Where a script's log goes: `<worktree>/.multiplex/tmp/<which>-<ts>.log`.
///
/// `which` names the script kind (`setup`, `run`, `archive`) and must match
/// `[a-z0-9-]{1,32}`; anything else (`../x`, `a/b`, empty) is refused with
/// [`PtyError::InvalidLogPath`].
pub fn script_log_path(worktree: &Path, which: &str, ts_ms: i64) -> Result<PathBuf> {
    let file = format!("{which}-{ts_ms}.log");
    let dir = worktree.join(".multiplex").join("tmp");
    let valid = !which.is_empty()
        && which.len() <= MAX_KIND_LEN
        && which
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        return Err(PtyError::InvalidLogPath {
            path: dir.join(file),
            reason: format!("script kind {which:?} must match [a-z0-9-]{{1,{MAX_KIND_LEN}}}"),
        });
    }
    Ok(dir.join(file))
}

/// A script to run with `zsh -l -c`.
#[derive(Debug, Clone)]
pub struct ScriptOptions {
    pub workspace_id: String,
    /// The worktree.
    pub cwd: PathBuf,
    /// Script text; may span several lines.
    pub script: String,
    /// Every output byte is written here. The file must not exist yet;
    /// missing directories below the worktree are created, and a symlink
    /// below the worktree is refused (see [`SpawnOptions::log_path`]).
    pub log_path: PathBuf,
    /// The script environment of §2.8 (login-shell env plus `MULTIPLEX_*`).
    pub env: Vec<(String, String)>,
    /// Start from the daemon's own environment before applying `env`.
    pub inherit_env: bool,
    /// Shown by `pty.list`, e.g. "Setup".
    pub title: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

impl ScriptOptions {
    pub fn new(
        workspace_id: impl Into<String>,
        cwd: impl Into<PathBuf>,
        script: impl Into<String>,
        log_path: impl Into<PathBuf>,
    ) -> Self {
        ScriptOptions {
            workspace_id: workspace_id.into(),
            cwd: cwd.into(),
            script: script.into(),
            log_path: log_path.into(),
            env: Vec::new(),
            inherit_env: true,
            title: None,
            cols: 120,
            rows: 32,
        }
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.env
            .extend(vars.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    pub fn inherit_env(mut self, inherit: bool) -> Self {
        self.inherit_env = inherit;
        self
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn size(mut self, cols: u16, rows: u16) -> Self {
        self.cols = cols;
        self.rows = rows;
        self
    }

    pub(crate) fn into_spawn_options(self) -> SpawnOptions {
        SpawnOptions {
            workspace_id: self.workspace_id,
            cwd: self.cwd,
            command: Some(self.script),
            env: self.env,
            inherit_env: self.inherit_env,
            cols: self.cols,
            rows: self.rows,
            title: self.title,
            log_path: Some(self.log_path),
            shell: None,
            scrollback_lines: None,
        }
    }
}

/// A started script. The output streams like any PTY's (`pty_id`).
#[derive(Debug)]
pub struct ScriptRun {
    pub pty_id: String,
    pub log_path: PathBuf,
    exit: watch::Receiver<Option<i32>>,
}

/// How a script ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptOutcome {
    pub pty_id: String,
    /// Exit status, or 128 + signal, or -1 when unknown.
    pub code: i32,
    /// Complete once this value exists.
    pub log_path: PathBuf,
}

impl ScriptOutcome {
    pub fn success(&self) -> bool {
        self.code == 0
    }
}

impl ScriptRun {
    pub(crate) fn new(
        pty_id: String,
        log_path: PathBuf,
        exit: watch::Receiver<Option<i32>>,
    ) -> Self {
        ScriptRun {
            pty_id,
            log_path,
            exit,
        }
    }

    /// `None` while the script runs.
    pub fn try_outcome(&self) -> Option<ScriptOutcome> {
        (*self.exit.borrow()).map(|code| self.outcome(code))
    }

    /// Waits for the script to finish. All output is in the log by then.
    pub async fn wait(&self) -> ScriptOutcome {
        let code = wait_exit(self.exit.clone()).await;
        self.outcome(code)
    }

    fn outcome(&self, code: i32) -> ScriptOutcome {
        ScriptOutcome {
            pty_id: self.pty_id.clone(),
            code,
            log_path: self.log_path.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_path_layout() {
        let p = script_log_path(Path::new("/w/ws"), "setup", 1234).unwrap();
        assert_eq!(p, PathBuf::from("/w/ws/.multiplex/tmp/setup-1234.log"));
        let p = script_log_path(Path::new("/w/ws"), "pre-archive2", 1).unwrap();
        assert_eq!(p, PathBuf::from("/w/ws/.multiplex/tmp/pre-archive2-1.log"));
    }

    #[test]
    fn log_path_rejects_bad_kinds() {
        let wt = Path::new("/w/ws");
        for bad in [
            "",
            "../../x",
            "..",
            "a/b",
            "/abs",
            "Setup",
            "set up",
            "setup\0",
            "é",
            &"x".repeat(MAX_KIND_LEN + 1),
        ] {
            let err = script_log_path(wt, bad, 1).unwrap_err();
            assert!(
                matches!(err, PtyError::InvalidLogPath { .. }),
                "{bad:?}: {err}"
            );
        }
    }
}
