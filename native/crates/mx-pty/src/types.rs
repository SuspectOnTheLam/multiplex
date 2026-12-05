//! Public value types: configuration, spawn options, events, info.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;

/// Manager-wide settings. `Default` gives the production values.
#[derive(Debug, Clone)]
pub struct PtyConfig {
    /// Shell used for interactive terminals and for commands (`-c`).
    pub shell: PathBuf,
    /// Run the shell as a login shell (`-l`), as §2.8 requires for scripts.
    pub login_shell: bool,
    /// Output is coalesced into chunks at most this often (~one frame).
    pub batch_interval: Duration,
    /// Stop reading from a PTY while this many delivered bytes are unacked
    /// (protocols.md §2.5: 1 MiB).
    pub max_unacked: u64,
    /// History lines kept by the headless mirror.
    pub scrollback_lines: usize,
    /// History lines included in a rehydrate snapshot.
    pub snapshot_scrollback_lines: usize,
    /// Time between SIGHUP/SIGTERM and SIGKILL on close.
    pub kill_grace: Duration,
    /// Events buffered per subscriber before it lags (and must re-attach).
    pub event_capacity: usize,
    /// Size of one read from the PTY master.
    pub read_buffer_bytes: usize,
}

impl Default for PtyConfig {
    fn default() -> Self {
        PtyConfig {
            shell: PathBuf::from("/bin/zsh"),
            login_shell: true,
            batch_interval: Duration::from_millis(16),
            max_unacked: mx_proto::local::PTY_MAX_UNACKED_BYTES,
            scrollback_lines: 2000,
            snapshot_scrollback_lines: 1000,
            kill_grace: Duration::from_secs(3),
            event_capacity: 1024,
            read_buffer_bytes: 64 * 1024,
        }
    }
}

/// What to start in a new PTY.
#[derive(Debug, Clone)]
pub struct SpawnOptions {
    /// Owning workspace; used by `list` and `close_workspace`.
    pub workspace_id: String,
    /// Working directory; must exist.
    pub cwd: PathBuf,
    /// `None` starts an interactive shell (`zsh -l`); `Some(cmd)` runs
    /// `zsh -l -c cmd`. The PTY exits when the command does.
    pub command: Option<String>,
    /// Extra environment, applied after the inherited one.
    pub env: Vec<(String, String)>,
    /// Start from the daemon's environment (minus `MULTIPLEX_INTERNAL_*`).
    /// When false only `env` is passed (plus TERM/LANG defaults).
    pub inherit_env: bool,
    pub cols: u16,
    pub rows: u16,
    /// Fixed title. Without one, the title is the last OSC 0/2 title the
    /// program set, else the command's first line, else the shell's name.
    pub title: Option<String>,
    /// Write every output byte to this new file. It must not exist yet.
    /// Inside `cwd`, missing directories are created and no symlink is
    /// followed below `cwd`; a relative path is taken relative to `cwd`;
    /// `..` is refused. See [`PtyError::InvalidLogPath`](crate::PtyError).
    pub log_path: Option<PathBuf>,
    /// Overrides [`PtyConfig::shell`] for this PTY.
    pub shell: Option<PathBuf>,
    /// Overrides [`PtyConfig::scrollback_lines`] (and the snapshot history,
    /// capped at [`MAX_SNAPSHOT_HISTORY`]) for this PTY.
    pub scrollback_lines: Option<usize>,
}

/// The most history lines a rehydrate snapshot carries, whatever the
/// scrollback.
pub const MAX_SNAPSHOT_HISTORY: usize = 5000;

impl SpawnOptions {
    /// An interactive login shell, 80×24, inheriting the environment.
    pub fn new(workspace_id: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        SpawnOptions {
            workspace_id: workspace_id.into(),
            cwd: cwd.into(),
            command: None,
            env: Vec::new(),
            inherit_env: true,
            cols: 80,
            rows: 24,
            title: None,
            log_path: None,
            shell: None,
            scrollback_lines: None,
        }
    }

    pub fn command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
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

    pub fn size(mut self, cols: u16, rows: u16) -> Self {
        self.cols = cols;
        self.rows = rows;
        self
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn log_to(mut self, path: impl Into<PathBuf>) -> Self {
        self.log_path = Some(path.into());
        self
    }

    pub fn shell(mut self, shell: impl Into<PathBuf>) -> Self {
        self.shell = Some(shell.into());
        self
    }

    pub fn scrollback(mut self, lines: usize) -> Self {
        self.scrollback_lines = Some(lines);
        self
    }
}

/// Something that happened on a PTY, delivered to subscribers in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyEvent {
    /// A batch of output. `seq` starts at 1 and increases by one per chunk.
    /// Maps to `{topic: "pty:<id>", type: "data", dataB64, seq}`.
    Data { seq: u64, bytes: Arc<[u8]> },
    /// The effective title changed (OSC 0/2). Not on the wire in v1; the
    /// daemon may use it to refresh `pty.list` views.
    Title { title: String },
    /// The process exited (always the last event). `code` is the exit
    /// status, or 128 + signal number, or -1 when unknown.
    /// Maps to `{topic: "pty:<id>", type: "exit", code}`.
    Exit { code: i32 },
}

/// The result of [`PtyManager::attach`](crate::PtyManager::attach): a
/// snapshot plus a live event stream that continues exactly after it.
#[derive(Debug)]
pub struct Attachment {
    pub pty_id: String,
    /// Bytes that redraw the terminal (scrollback + screen); feed them into a
    /// freshly reset terminal of size `cols`×`rows`.
    pub snapshot: Vec<u8>,
    /// Seq of the last chunk folded into the snapshot. The first `Data` event
    /// from `events` has `seq + 1` (unless the subscriber lags).
    pub seq: u64,
    pub cols: u16,
    pub rows: u16,
    pub title: String,
    /// Set when the process has already exited (no `Exit` event will follow).
    pub exit_code: Option<i32>,
    /// Events after the snapshot. On `RecvError::Lagged`, attach again.
    pub events: broadcast::Receiver<PtyEvent>,
}

/// A PTY as listed by the manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyInfo {
    pub pty_id: String,
    pub workspace_id: String,
    pub title: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    /// Pid of the shell, which is also its process group and session id.
    pub pid: i32,
    pub command: Option<String>,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    /// When the exit was reported (ms since the Unix epoch).
    pub ended_at: Option<i64>,
    /// Seq of the last delivered chunk.
    pub seq: u64,
    pub unacked: u64,
    /// Reading is paused by flow control.
    pub paused: bool,
}

impl From<PtyInfo> for mx_proto::local::PtyInfo {
    fn from(info: PtyInfo) -> Self {
        // M3 metadata (kind, label, program, ports…) is filled in by the
        // daemon's panel layer.
        mx_proto::local::PtyInfo {
            label: info.title.clone(),
            pty_id: info.pty_id,
            title: info.title,
            running: info.running,
            exit_code: info.exit_code,
            started_at: info.created_at,
            ended_at: info.ended_at,
            workspace_id: (!info.workspace_id.is_empty()).then_some(info.workspace_id),
            ..Default::default()
        }
    }
}
