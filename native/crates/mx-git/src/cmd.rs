//! Running the git CLI (and other tools) as subprocesses.
//!
//! Every git process gets a predictable environment:
//! - `GIT_TERMINAL_PROMPT=0`, so a missing credential fails instead of hanging;
//! - `GIT_OPTIONAL_LOCKS=0`, so read-only commands (`status`) never rewrite the index;
//! - `LC_ALL=C`, so messages are stable;
//! - stdin is closed unless input is given;
//! - variables that would redirect git elsewhere (`GIT_DIR`, `GIT_INDEX_FILE`, ...)
//!   are removed, so an inherited environment (for example a git hook) cannot
//!   point us at the wrong repository or index.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result};

/// Environment variables that change which repository, index or object store
/// git operates on. They are always removed from the inherited environment.
const SCRUBBED_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_INTERNAL_SUPER_PREFIX",
    "GIT_QUARANTINE_PATH",
    // Pathspec interpretation: the crate relies on pathspec magic such as
    // `:(top,exclude,literal)`, which these would disable or change.
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// The finished output of a process.
#[derive(Debug, Clone)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.status.success()
    }

    /// stdout as text, trailing whitespace removed.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim_end().to_string()
    }
}

/// A process invocation. [`Cmd::git`] builds one with git's safe environment.
#[derive(Debug, Clone)]
pub struct Cmd {
    program: OsString,
    cwd: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    env_remove: Vec<OsString>,
    stdin: Option<Vec<u8>>,
    timeout: Option<Duration>,
    label: String,
}

impl Cmd {
    /// A git command run in `cwd`.
    pub fn git(cwd: impl AsRef<Path>) -> Self {
        let mut cmd = Cmd::new("git", cwd);
        cmd.label = "git".into();
        cmd.env_remove = SCRUBBED_ENV.iter().map(OsString::from).collect();
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_PAGER", "cat")
            .env("GIT_EDITOR", ":")
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C");
        cmd
    }

    /// Any program run in `cwd`, with the inherited environment.
    pub fn new(program: impl AsRef<OsStr>, cwd: impl AsRef<Path>) -> Self {
        let program = program.as_ref().to_os_string();
        let label = Path::new(&program)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.to_string_lossy().into_owned());
        Cmd {
            program,
            cwd: cwd.as_ref().to_path_buf(),
            args: Vec::new(),
            env: Vec::new(),
            env_remove: Vec::new(),
            stdin: None,
            timeout: None,
            label,
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for a in args {
            self.arg(a);
        }
        self
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        let key = key.as_ref().to_os_string();
        self.env_remove.retain(|k| *k != key);
        self.env.push((key, value.as_ref().to_os_string()));
        self
    }

    /// Run with this index file instead of the real one.
    pub fn index_file(&mut self, path: &Path) -> &mut Self {
        self.env("GIT_INDEX_FILE", path)
    }

    pub fn stdin(&mut self, input: impl Into<Vec<u8>>) -> &mut Self {
        self.stdin = Some(input.into());
        self
    }

    pub fn timeout(&mut self, timeout: Duration) -> &mut Self {
        self.timeout = Some(timeout);
        self
    }

    /// "git worktree add", for messages: the program and its subcommand.
    pub fn label(&self) -> String {
        const NESTED: &[&str] = &[
            "worktree",
            "remote",
            "stash",
            "submodule",
            "config",
            "pr",
            "auth",
            "repo",
        ];
        let mut label = self.label.clone();
        let mut args = self.args.iter().map(|a| a.to_string_lossy());
        let mut first: Option<String> = None;
        while let Some(arg) = args.next() {
            if arg == "-c" || arg == "-C" {
                args.next();
                continue;
            }
            if arg.starts_with('-') {
                if first.is_some() {
                    break;
                }
                continue;
            }
            match &first {
                None => {
                    label.push(' ');
                    label.push_str(&arg);
                    if !NESTED.contains(&arg.as_ref()) {
                        break;
                    }
                    first = Some(arg.into_owned());
                }
                Some(_) => {
                    label.push(' ');
                    label.push_str(&arg);
                    break;
                }
            }
        }
        label
    }

    /// Run to completion; a non-zero exit is not an error here.
    pub fn output(&self) -> Result<Output> {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .current_dir(&self.cwd)
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in &self.env_remove {
            command.env_remove(key);
        }
        for (k, v) in &self.env {
            command.env(k, v);
        }
        let mut child = command.spawn().map_err(|e| {
            Error::io(
                format!("could not run {} in {}", self.label(), self.cwd.display()),
                e,
            )
        })?;

        let stdin_writer = match (self.stdin.clone(), child.stdin.take()) {
            (Some(data), Some(mut pipe)) => Some(thread::spawn(move || {
                // A child that exits early closes the pipe; that is not our error.
                let _ = pipe.write_all(&data);
            })),
            _ => None,
        };
        let mut out_pipe = child.stdout.take().expect("piped stdout");
        let mut err_pipe = child.stderr.take().expect("piped stderr");
        let out_reader = thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out_pipe.read_to_end(&mut buf);
            buf
        });
        let err_reader = thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err_pipe.read_to_end(&mut buf);
            buf
        });

        let status = match self.timeout {
            None => child
                .wait()
                .map_err(|e| Error::io(format!("waiting for {}", self.label()), e))?,
            Some(limit) => {
                let deadline = Instant::now() + limit;
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) => break status,
                        Ok(None) if Instant::now() >= deadline => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(Error::Timeout {
                                command: self.label(),
                            });
                        }
                        Ok(None) => thread::sleep(Duration::from_millis(10)),
                        Err(e) => {
                            return Err(Error::io(format!("waiting for {}", self.label()), e));
                        }
                    }
                }
            }
        };
        if let Some(w) = stdin_writer {
            let _ = w.join();
        }
        let stdout = out_reader.join().unwrap_or_default();
        let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).into_owned();
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    /// Run; a non-zero exit becomes [`Error::GitFailed`]. Returns raw stdout.
    pub fn run(&self) -> Result<Vec<u8>> {
        let out = self.output()?;
        if out.success() {
            Ok(out.stdout)
        } else {
            Err(self.failure(&out))
        }
    }

    /// Run and return stdout as text with trailing whitespace removed.
    pub fn text(&self) -> Result<String> {
        let out = self.output()?;
        if out.success() {
            Ok(out.text())
        } else {
            Err(self.failure(&out))
        }
    }

    /// Run and return trimmed stdout, or `None` on a non-zero exit.
    pub fn opt_text(&self) -> Result<Option<String>> {
        let out = self.output()?;
        Ok(if out.success() {
            Some(out.text())
        } else {
            None
        })
    }

    /// Run and report whether it exited zero.
    pub fn succeeds(&self) -> Result<bool> {
        Ok(self.output()?.success())
    }

    /// The error for a failed run.
    pub fn failure(&self, out: &Output) -> Error {
        Error::GitFailed {
            command: self.label(),
            code: out.status.code(),
            stderr: out.stderr.clone(),
        }
    }
}

/// Split NUL-terminated output into records (the last empty one dropped).
pub fn split_nul(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// Split text output into non-empty lines.
pub fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// A unique path in the system temp dir, removed (with any `.lock` sibling)
/// when dropped. Used for throwaway index files.
#[derive(Debug)]
pub struct TempPath {
    path: PathBuf,
}

impl TempPath {
    pub fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("{prefix}-{}-{nanos}-{n}", std::process::id());
        TempPath {
            path: std::env::temp_dir().join(name),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let mut lock = self.path.clone().into_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(PathBuf::from(lock));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_names_the_subcommand() {
        let mut c = Cmd::git("/");
        c.args(["worktree", "add", "-b", "x", "/tmp/x"]);
        assert_eq!(c.label(), "git worktree add");
        let mut c = Cmd::git("/");
        c.args(["-c", "a=b", "status", "--porcelain", "x"]);
        assert_eq!(c.label(), "git status");
        let mut c = Cmd::git("/");
        c.args(["rev-parse", "HEAD"]);
        assert_eq!(c.label(), "git rev-parse");
    }

    #[test]
    fn runs_and_captures() {
        let out = Cmd::git("/").arg("--version").text().unwrap();
        assert!(out.starts_with("git version"), "{out}");
        let err = Cmd::git("/")
            .arg("definitely-not-a-command")
            .text()
            .unwrap_err();
        assert!(matches!(err, Error::GitFailed { .. }), "{err}");
    }

    #[test]
    fn stdin_and_timeout() {
        let out = Cmd::new("/bin/cat", "/").stdin("hello").text().unwrap();
        assert_eq!(out, "hello");
        let err = Cmd::new("/bin/sleep", "/")
            .arg("5")
            .timeout(Duration::from_millis(100))
            .output()
            .unwrap_err();
        assert!(matches!(err, Error::Timeout { .. }));
    }

    #[test]
    fn scrubs_redirecting_env() {
        let mut c = Cmd::git("/");
        c.arg("--version");
        assert!(c.env_remove.iter().any(|k| k == "GIT_DIR"));
        c.index_file(Path::new("/tmp/i"));
        assert!(!c.env_remove.iter().any(|k| k == "GIT_INDEX_FILE"));
    }

    #[test]
    fn temp_path_cleans_up() {
        let p = TempPath::new("mx-test");
        std::fs::write(p.path(), b"x").unwrap();
        let path = p.path().to_path_buf();
        drop(p);
        assert!(!path.exists());
    }
}
