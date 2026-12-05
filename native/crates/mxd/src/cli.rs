//! `multiplex …` (also `multiplexd cli …`): the command line client of the
//! local daemon, plus the reference remote-control client (`remote`).
//!
//! It talks to the daemon over its Unix socket (starting it when it does not
//! answer). Every command prints text, or JSON with `--json`.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use mx_proto::local::*;
use mx_proto::{ChatItem, EventBody, Interaction, InteractionStatus, Repo, Workspace};
use serde_json::{Value, json};

use crate::client::{Client, ClientError};
use crate::cloud::relay::ClientHello;
use crate::cloud::relay_client::{
    ClientIdentity, PairedHost, PairingLink, RemoteError, RemoteSession, default_identity_path,
};
use crate::paths::Paths;

const AFTER_HELP: &str = "\
Workspaces are chosen with -w/--workspace: an id, W-<n> (or <n>), folder name, branch or title.
Without -w, commands use $MULTIPLEX_WORKSPACE_ID (set for agents and scripts inside a workspace),
then the workspace whose folder holds the current directory.

Exit codes: 0 ok · 1 error · 2 usage · 3 refused (wrong state, not signed in, not allowed)
            4 not found · 5 unavailable (daemon, agent or cloud unreachable) · 130 interrupted";

#[derive(Debug, Args)]
#[command(after_help = AFTER_HELP)]
pub struct CliArgs {
    /// Data dir of the daemon (default: MULTIPLEX_DATA_DIR or ~/Library/Application Support/Multiplex).
    #[arg(long, global = true)]
    pub data_dir: Option<PathBuf>,
    /// Print JSON instead of text.
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: CliCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Mode {
    /// Start a turn, or queue behind a running one.
    Auto,
    /// Steer the running turn.
    Steer,
    /// Always queue.
    Queue,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum StatusLabel {
    Backlog,
    InProgress,
    InReview,
    Done,
    Canceled,
    /// Clear the status.
    None,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ForkTarget {
    /// A new chat tab in the same workspace.
    Tab,
    /// A new workspace from that turn's checkpoint.
    Workspace,
}

/// Which workspace (`-w`).
#[derive(Debug, Args, Clone, Default)]
pub struct Ws {
    /// Workspace: id, W-<n>, folder name, branch or title (default: this workspace).
    #[arg(short = 'w', long = "workspace")]
    pub workspace: Option<String>,
}

/// Which session (`-s`, else the workspace's active one).
#[derive(Debug, Args, Clone, Default)]
pub struct Sess {
    #[command(flatten)]
    pub ws: Ws,
    /// Session id (default: $MULTIPLEX_SESSION_ID, else the workspace's active session).
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum CliCommand {
    /// Daemon, agent, account and counts.
    Status,
    /// Workspaces: list, create, inspect, rename, archive, restore, set status, open.
    #[command(subcommand, visible_alias = "ws")]
    Workspace(WorkspaceCmd),
    /// Chat sessions of a workspace: list, create, send, tail, cancel, rename, fork.
    #[command(subcommand)]
    Session(SessionCmd),
    /// Repositories: list, add, clone.
    #[command(subcommand)]
    Repo(RepoCmd),
    /// Sidebar sections: list, create, delete.
    #[command(subcommand)]
    Section(SectionCmd),
    /// Models the agent can use.
    #[command(subcommand)]
    Model(ModelCmd),
    /// Environment variables for scripts, terminals and agents.
    #[command(subcommand)]
    Env(EnvCmd),
    /// The Multiplex account: status, login, logout.
    #[command(subcommand)]
    Auth(AuthCmd),
    /// Remote control (reference client): pair with a Mac, call its API.
    #[command(subcommand)]
    Remote(RemoteCmd),
    /// Local preview URLs of a workspace: list, open.
    #[command(subcommand)]
    Preview(PreviewCmd),
    /// Approve the pending request of a workspace's agent.
    Approve {
        #[command(flatten)]
        s: Sess,
        /// M1 spelling `approve <workspace>` (same as `-w`).
        #[arg(hide = true, conflicts_with = "workspace")]
        legacy_workspace: Option<String>,
    },
    /// Deny the pending request of a workspace's agent.
    Deny {
        #[command(flatten)]
        s: Sess,
        /// M1 spelling `deny <workspace>` (same as `-w`).
        #[arg(hide = true, conflicts_with = "workspace")]
        legacy_workspace: Option<String>,
        /// Tell the agent why.
        #[arg(long)]
        message: Option<String>,
    },
    /// Call any local-API method and print its JSON result
    /// (e.g. `call models.list '{"refresh":true}'`).
    Call {
        method: String,
        /// JSON params (default `{}`).
        params: Option<String>,
    },

    // ---- M1 spellings, kept for scripts ------------------------------------
    #[command(hide = true)]
    Repos,
    #[command(hide = true)]
    AddRepo { path: PathBuf },
    #[command(hide = true)]
    Workspaces {
        #[arg(long)]
        all: bool,
    },
    #[command(hide = true)]
    New {
        repo: String,
        task: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        target: Option<String>,
    },
    #[command(hide = true)]
    Send {
        workspace: String,
        text: String,
        #[arg(long, value_enum, default_value = "auto")]
        mode: Mode,
    },
    #[command(hide = true)]
    Tail {
        workspace: String,
        #[arg(long)]
        no_follow: bool,
    },
    #[command(hide = true)]
    Archive { workspace: String },
}

#[derive(Debug, Subcommand)]
pub enum WorkspaceCmd {
    /// List workspaces (archived ones with --all).
    List {
        #[arg(long)]
        all: bool,
        /// Only this repository (id, name or path).
        #[arg(long)]
        repo: Option<String>,
    },
    /// Create a workspace in a repository, optionally starting the agent on a task.
    Create {
        /// Repository: id, name or path.
        repo: String,
        /// What the agent should do (omit to create an idle workspace).
        task: Option<String>,
        #[arg(long)]
        title: Option<String>,
        /// Branch to merge into (default: the repository's default branch).
        #[arg(long)]
        target: Option<String>,
    },
    /// Show one workspace.
    Get {
        #[command(flatten)]
        ws: Ws,
    },
    /// Rename a workspace.
    Rename {
        title: String,
        #[command(flatten)]
        ws: Ws,
    },
    /// Archive a workspace (its branch stays).
    Archive {
        #[command(flatten)]
        ws: Ws,
    },
    /// Restore an archived workspace.
    Restore {
        #[command(flatten)]
        ws: Ws,
        /// Restore on a new branch when the old one moved or is checked out.
        #[arg(long)]
        new_branch: bool,
    },
    /// Show a workspace's state, or set its status label with --set.
    Status {
        #[command(flatten)]
        ws: Ws,
        #[arg(long, value_enum)]
        set: Option<StatusLabel>,
    },
    /// Show the workspace in the Multiplex app.
    Open {
        #[command(flatten)]
        ws: Ws,
    },
}

#[derive(Debug, Subcommand)]
pub enum SessionCmd {
    /// List a workspace's chat sessions.
    List {
        #[command(flatten)]
        ws: Ws,
    },
    /// Open a new chat session (tab) in a workspace.
    Create {
        #[command(flatten)]
        ws: Ws,
        #[arg(long)]
        title: Option<String>,
    },
    /// Send a message to the agent.
    Send {
        text: String,
        #[command(flatten)]
        s: Sess,
        #[arg(long, value_enum, default_value = "auto")]
        mode: Mode,
    },
    /// Print a session's chat and follow it (Ctrl-C stops).
    Tail {
        #[command(flatten)]
        s: Sess,
        /// Print and exit instead of following.
        #[arg(long)]
        no_follow: bool,
    },
    /// Stop the agent's current turn.
    Cancel {
        #[command(flatten)]
        s: Sess,
    },
    /// Rename a session.
    Rename {
        title: String,
        #[command(flatten)]
        s: Sess,
    },
    /// Fork a session at a turn (default: its latest turn).
    Fork {
        #[command(flatten)]
        s: Sess,
        #[arg(long)]
        turn: Option<String>,
        #[arg(long, value_enum, default_value = "tab")]
        to: ForkTarget,
    },
}

#[derive(Debug, Subcommand)]
pub enum RepoCmd {
    /// List repositories.
    List,
    /// Add a local git repository.
    Add { path: PathBuf },
    /// Clone a repository (URL or owner/name for GitHub) and add it.
    Clone {
        url: String,
        /// Folder to clone into (default: next to the workspaces folder).
        #[arg(long)]
        parent_dir: Option<PathBuf>,
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum SectionCmd {
    /// List sidebar sections.
    List,
    /// Create a section.
    Create { name: String },
    /// Delete a section (its workspaces stay).
    Delete {
        /// Section id or name.
        section: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModelCmd {
    /// List models.
    List {
        /// Ask the agent again instead of using the cached list.
        #[arg(long)]
        refresh: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum EnvCmd {
    /// Show variables (secrets are masked).
    Get {
        /// Only this variable.
        key: Option<String>,
        /// A repository's variables instead of your own (id, name or path).
        #[arg(long)]
        repo: Option<String>,
    },
    /// Set a variable (an empty VALUE with --delete removes it).
    Set {
        key: String,
        value: Option<String>,
        #[arg(long)]
        repo: Option<String>,
        /// Keep the value in the Keychain and never show it.
        #[arg(long)]
        secret: bool,
        /// Remove the variable.
        #[arg(long)]
        delete: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum AuthCmd {
    /// Who is signed in.
    Status,
    /// Sign in with GitHub in the browser.
    Login,
    /// Sign out of Multiplex on this Mac.
    Logout,
}

#[derive(Debug, Args, Clone)]
pub struct RemoteOpts {
    /// An access token of a signed-in device of the same account
    /// (default: $MULTIPLEX_REMOTE_TOKEN).
    #[arg(long)]
    pub token: Option<String>,
    /// The cloud API (default: $MULTIPLEX_API_URL, else https://api.multiplex.build).
    #[arg(long)]
    pub api_url: Option<String>,
    /// This client's identity file (default: <data dir>/remote-client.json).
    #[arg(long)]
    pub identity: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum RemoteCmd {
    /// Pair with a Mac using its pairing link (Settings › Remote control).
    Pair {
        /// The multiplex://pair?… link.
        url: String,
        /// This device's name, as the Mac shows it.
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        opts: RemoteOpts,
    },
    /// Call a local-API method on a paired Mac through the relay.
    Call {
        method: String,
        /// JSON params (default `{}`).
        params: Option<String>,
        /// The Mac's device id (default: the most recently paired).
        #[arg(long)]
        host: Option<String>,
        #[command(flatten)]
        opts: RemoteOpts,
    },
}

#[derive(Debug, Subcommand)]
pub enum PreviewCmd {
    /// The workspace's preview URLs, detected URLs and listening ports.
    List {
        #[command(flatten)]
        ws: Ws,
    },
    /// Open a URL (default: the workspace's preview URL) in the app's browser.
    Open {
        url: Option<String>,
        #[command(flatten)]
        ws: Ws,
    },
}

/// Exit codes.
pub mod exit {
    pub const OK: i32 = 0;
    pub const ERROR: i32 = 1;
    pub const USAGE: i32 = 2;
    /// Wrong state, not signed in, not allowed.
    pub const REFUSED: i32 = 3;
    pub const NOT_FOUND: i32 = 4;
    /// The daemon, the agent or the cloud is unreachable.
    pub const UNAVAILABLE: i32 = 5;
    /// Ctrl-C.
    pub const INTERRUPTED: i32 = 130;
}

pub fn run(args: CliArgs) -> i32 {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("multiplex: {e}");
            return exit::ERROR;
        }
    };
    rt.block_on(async {
        tokio::select! {
            code = run_async(args) => code,
            _ = tokio::signal::ctrl_c() => exit::INTERRUPTED,
        }
    })
}

struct Out {
    json: bool,
}

impl Out {
    fn print(&self, value: &Value, text: impl FnOnce() -> String) {
        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(value).unwrap_or_default()
            );
        } else {
            let t = text();
            if !t.is_empty() {
                println!("{t}");
            }
        }
    }
}

async fn connect(paths: &Paths) -> Result<(Client, HelloResult), String> {
    let socket = paths.socket();
    let hello = |c: Client| async move {
        c.hello(ClientKind::Cli, "multiplex CLI")
            .await
            .map(|h| (c, h))
    };
    if let Ok(c) = Client::connect(&socket).await
        && let Ok(c) = hello(c).await
    {
        return Ok(c);
    }
    // Start the daemon and try again.
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let status = tokio::process::Command::new(exe)
        .arg("serve")
        .arg("--detach")
        .arg("--data-dir")
        .arg(&paths.data_dir)
        .stdout(std::process::Stdio::null())
        .status()
        .await
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("the daemon could not be started".to_owned());
    }
    let c = Client::connect(&socket).await.map_err(|e| e.to_string())?;
    hello(c).await.map_err(|e| e.to_string())
}

/// The exit code of an error.
pub fn exit_code(e: &ClientError) -> i32 {
    use mx_proto::ErrorReason as R;
    let Some(obj) = e.rpc() else {
        return match e {
            ClientError::Io(_) | ClientError::Closed | ClientError::Timeout => exit::UNAVAILABLE,
            _ => exit::ERROR,
        };
    };
    if obj.code == -32602 || obj.code == -32601 {
        return exit::USAGE;
    }
    let kind = obj
        .data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str);
    match obj.reason() {
        Some(R::NotFound) => exit::NOT_FOUND,
        Some(R::AgentUnavailable) => exit::UNAVAILABLE,
        Some(R::Internal) if kind == Some("offline") => exit::UNAVAILABLE,
        Some(R::InvalidState | R::Unauthenticated | R::AlreadyResolved) => exit::REFUSED,
        _ => exit::ERROR,
    }
}

fn fail(e: ClientError) -> i32 {
    eprintln!("multiplex: {e}");
    exit_code(&e)
}

async fn run_async(args: CliArgs) -> i32 {
    let paths = Paths::resolve(args.data_dir.clone());
    let out = Out { json: args.json };
    // The remote client talks to the relay, not to this Mac's daemon.
    if let CliCommand::Remote(cmd) = args.command {
        return remote(&paths, &out, cmd).await;
    }
    let (client, hello) = match connect(&paths).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("multiplex: cannot reach multiplexd: {e}");
            return exit::UNAVAILABLE;
        }
    };
    match command(&client, &hello, &out, args.command).await {
        Ok(code) => code,
        Err(e) => fail(e),
    }
}

fn rpc_err(reason: mx_proto::ErrorReason, msg: String) -> ClientError {
    ClientError::Rpc(mx_proto::ErrorObject::app(reason, msg))
}

fn not_found(msg: String) -> ClientError {
    rpc_err(mx_proto::ErrorReason::NotFound, msg)
}

fn usage(msg: impl Into<String>) -> ClientError {
    ClientError::Rpc(mx_proto::ErrorObject::invalid_params(msg.into()))
}

async fn state(c: &Client) -> Result<StateGetResult, ClientError> {
    c.call("state.get", &json!({})).await
}

fn find_repo<'a>(st: &'a StateGetResult, key: &str) -> Result<&'a Repo, ClientError> {
    let path = std::fs::canonicalize(key)
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    st.repos
        .iter()
        .find(|r| {
            r.id == key
                || r.name == key
                || r.path == key
                || path.as_deref() == Some(r.path.as_str())
        })
        .ok_or_else(|| not_found(format!("no repository matches {key:?}")))
}

/// `W-3`, `w3` or `3` → 3.
pub fn short_id_of(key: &str) -> Option<u64> {
    let k = key.trim();
    let digits = k
        .strip_prefix("W-")
        .or_else(|| k.strip_prefix("w-"))
        .or_else(|| k.strip_prefix('W'))
        .or_else(|| k.strip_prefix('w'))
        .unwrap_or(k);
    digits.parse().ok().filter(|n| *n > 0)
}

/// The workspace a key names; with no key, the current workspace.
pub fn pick_workspace<'a>(
    workspaces: &'a [Workspace],
    key: Option<&str>,
    env_id: Option<&str>,
    cwd: Option<&std::path::Path>,
) -> Result<&'a Workspace, ClientError> {
    let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) else {
        if let Some(id) = env_id.filter(|s| !s.is_empty())
            && let Some(w) = workspaces.iter().find(|w| w.id == id)
        {
            return Ok(w);
        }
        if let Some(cwd) = cwd
            && let Some(w) = workspaces
                .iter()
                .filter(|w| !w.path.is_empty() && cwd.starts_with(&w.path))
                .max_by_key(|w| w.path.len())
        {
            return Ok(w);
        }
        return Err(usage(
            "no workspace given (use -w; outside a workspace there is no default)",
        ));
    };
    let short = short_id_of(key);
    let matches: Vec<&Workspace> = workspaces
        .iter()
        .filter(|w| {
            w.id == key
                || w.dir_name == key
                || w.branch == key
                || w.title == key
                || (short.is_some() && Some(w.short_id) == short)
        })
        .collect();
    let live: Vec<&&Workspace> = matches
        .iter()
        .filter(|w| w.state != mx_proto::WorkspaceState::Archived)
        .collect();
    match (live.as_slice(), matches.as_slice()) {
        ([one], _) => Ok(one),
        ([], [one]) => Ok(one),
        ([], []) => Err(not_found(format!("no workspace matches {key:?}"))),
        _ => Err(rpc_err(
            mx_proto::ErrorReason::InvalidState,
            format!("{key:?} matches several workspaces; use its id"),
        )),
    }
}

async fn workspace<'a>(st: &'a StateGetResult, ws: &Ws) -> Result<&'a Workspace, ClientError> {
    let env = std::env::var("MULTIPLEX_WORKSPACE_ID").ok();
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok());
    pick_workspace(
        &st.workspaces,
        ws.workspace.as_deref(),
        env.as_deref(),
        cwd.as_deref(),
    )
}

/// The session to act on: `-s`, `$MULTIPLEX_SESSION_ID` (when it belongs to
/// the workspace), else the workspace's active session (created on demand
/// when `create`).
async fn session_of(
    c: &Client,
    st: &StateGetResult,
    s: &Sess,
    create: bool,
) -> Result<(Workspace, String), ClientError> {
    if let Some(id) = &s.session {
        let sess = st
            .sessions
            .iter()
            .find(|x| &x.id == id)
            .ok_or_else(|| not_found(format!("no session {id}")))?;
        let ws = st
            .workspaces
            .iter()
            .find(|w| w.id == sess.workspace_id)
            .ok_or_else(|| not_found(format!("the workspace of session {id} is gone")))?;
        return Ok((ws.clone(), id.clone()));
    }
    let ws = workspace(st, &s.ws).await?.clone();
    if s.ws.workspace.is_none()
        && let Ok(env) = std::env::var("MULTIPLEX_SESSION_ID")
        && st
            .sessions
            .iter()
            .any(|x| x.id == env && x.workspace_id == ws.id)
    {
        return Ok((ws, env));
    }
    if let Some(id) = &ws.active_session_id {
        return Ok((ws.clone(), id.clone()));
    }
    if !create {
        return Err(not_found(format!("{} has no session", label(&ws))));
    }
    let sess: mx_proto::Session = c
        .call("session.create", &json!({"workspaceId": ws.id}))
        .await?;
    Ok((ws, sess.id))
}

fn label(w: &Workspace) -> String {
    if w.short_id > 0 {
        format!("W-{} {}", w.short_id, w.title)
    } else {
        w.dir_name.clone()
    }
}

fn state_name<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn ws_line(w: &Workspace) -> String {
    let stats = w
        .stats
        .map(|s| format!("  +{} -{}", s.additions, s.deletions))
        .unwrap_or_default();
    let short = if w.short_id > 0 {
        format!("W-{}", w.short_id)
    } else {
        String::new()
    };
    format!(
        "{:<6} {:<12} {:<32} {}{}",
        short,
        state_name(&w.state),
        w.branch,
        w.title,
        stats
    )
}

fn ws_detail(w: &Workspace, st: &StateGetResult) -> String {
    let repo = st
        .repos
        .iter()
        .find(|r| r.id == w.repo_id)
        .map(|r| r.name.clone())
        .unwrap_or_default();
    let mut lines = vec![
        format!("{} ({})", label(w), w.id),
        format!("repository  {repo}"),
        format!("state       {}", state_name(&w.state)),
        format!("branch      {} → {}", w.branch, w.target_branch),
        format!("path        {}", w.path),
    ];
    if let Some(s) = &w.status {
        lines.push(format!("status      {}", state_name(s)));
    }
    if let Some(s) = w.stats {
        lines.push(format!(
            "changes     {} files  +{} -{}",
            s.files, s.additions, s.deletions
        ));
    }
    if let Some(pr) = &w.pr {
        lines.push(format!(
            "pull req.   #{} {} ({})",
            pr.number,
            pr.url,
            state_name(&pr.state)
        ));
    } else if let Some(url) = &w.pr_url {
        lines.push(format!("pull req.   {url}"));
    }
    for s in st.sessions.iter().filter(|s| s.workspace_id == w.id) {
        let active = if w.active_session_id.as_deref() == Some(s.id.as_str()) {
            "*"
        } else {
            " "
        };
        lines.push(format!(
            "session   {active} {} {:<14} {}",
            s.id,
            state_name(&s.status),
            s.title
        ));
    }
    lines.join("\n")
}

fn parse_json_arg(params: Option<&str>) -> Result<Value, ClientError> {
    match params.map(serde_json::from_str::<Value>) {
        None => Ok(json!({})),
        Some(Ok(v)) => Ok(v),
        Some(Err(e)) => Err(usage(format!("params are not JSON: {e}"))),
    }
}

fn open_url(url: &str) -> Result<(), ClientError> {
    let status = std::process::Command::new("/usr/bin/open")
        .arg(url)
        .status()
        .map_err(ClientError::Io)?;
    if status.success() {
        Ok(())
    } else {
        Err(rpc_err(
            mx_proto::ErrorReason::Internal,
            format!("could not open {url}"),
        ))
    }
}

async fn command(
    c: &Client,
    hello: &HelloResult,
    out: &Out,
    cmd: CliCommand,
) -> Result<i32, ClientError> {
    match cmd {
        CliCommand::Call { method, params } => {
            let params = parse_json_arg(params.as_deref())?;
            let v = c.call_value(&method, params).await?;
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            Ok(exit::OK)
        }
        CliCommand::Status => {
            let st = state(c).await?;
            let working = st
                .sessions
                .iter()
                .filter(|s| s.status != mx_proto::SessionStatus::Idle)
                .count();
            let v = json!({
                "daemonVersion": hello.daemon_version,
                "buildId": hello.build_id,
                "sidecar": hello.sidecar,
                "repos": st.repos.len(),
                "workspaces": st.workspaces.iter().filter(|w| w.state != mx_proto::WorkspaceState::Archived).count(),
                "activeSessions": working,
                "account": st.settings.account,
            });
            out.print(&v, || {
                format!(
                    "multiplexd {}\nagent: {}\nrepos: {}  workspaces: {}  active sessions: {}\naccount: {}",
                    hello.daemon_version,
                    if hello.sidecar.ok {
                        format!("ok (SDK {})", hello.sidecar.sdk_version.clone().unwrap_or_default())
                    } else {
                        format!("unavailable ({})", hello.sidecar.error.clone().unwrap_or_default())
                    },
                    st.repos.len(),
                    v["workspaces"],
                    working,
                    st.settings
                        .account
                        .as_ref()
                        .map(|a| a.login.clone())
                        .unwrap_or_else(|| "signed out".to_owned())
                )
            });
            Ok(exit::OK)
        }
        CliCommand::Workspace(w) => workspace_cmd(c, out, w).await,
        CliCommand::Session(s) => session_cmd(c, out, s).await,
        CliCommand::Repo(r) => repo_cmd(c, out, r).await,
        CliCommand::Section(s) => section_cmd(c, out, s).await,
        CliCommand::Model(ModelCmd::List { refresh }) => {
            let v = c
                .call_value("models.list", json!({"refresh": refresh}))
                .await?;
            out.print(&v, || {
                let default = v["defaultModelId"].as_str().unwrap_or("");
                v["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|m| {
                        let id = m["id"].as_str().unwrap_or("");
                        format!(
                            "{} {:<28} {}",
                            if id == default { "*" } else { " " },
                            id,
                            m["label"]
                                .as_str()
                                .or(m["displayName"].as_str())
                                .unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
            Ok(exit::OK)
        }
        CliCommand::Env(e) => env_cmd(c, out, e).await,
        CliCommand::Auth(a) => auth_cmd(c, out, a).await,
        CliCommand::Preview(p) => preview_cmd(c, out, p).await,
        CliCommand::Remote(_) => unreachable!("handled without the daemon"),
        CliCommand::Approve {
            s,
            legacy_workspace,
        } => resolve(c, out, &with_legacy_ws(s, legacy_workspace), true, None).await,
        CliCommand::Deny {
            s,
            legacy_workspace,
            message,
        } => resolve(c, out, &with_legacy_ws(s, legacy_workspace), false, message).await,

        // M1 spellings.
        CliCommand::Repos => repo_cmd(c, out, RepoCmd::List).await,
        CliCommand::AddRepo { path } => repo_cmd(c, out, RepoCmd::Add { path }).await,
        CliCommand::Workspaces { all } => {
            workspace_cmd(c, out, WorkspaceCmd::List { all, repo: None }).await
        }
        CliCommand::New {
            repo,
            task,
            title,
            target,
        } => {
            workspace_cmd(
                c,
                out,
                WorkspaceCmd::Create {
                    repo,
                    task: Some(task),
                    title,
                    target,
                },
            )
            .await
        }
        CliCommand::Send {
            workspace,
            text,
            mode,
        } => {
            session_cmd(
                c,
                out,
                SessionCmd::Send {
                    text,
                    s: Sess {
                        ws: Ws {
                            workspace: Some(workspace),
                        },
                        session: None,
                    },
                    mode,
                },
            )
            .await
        }
        CliCommand::Tail {
            workspace,
            no_follow,
        } => {
            session_cmd(
                c,
                out,
                SessionCmd::Tail {
                    s: Sess {
                        ws: Ws {
                            workspace: Some(workspace),
                        },
                        session: None,
                    },
                    no_follow,
                },
            )
            .await
        }
        CliCommand::Archive { workspace } => {
            workspace_cmd(
                c,
                out,
                WorkspaceCmd::Archive {
                    ws: Ws {
                        workspace: Some(workspace),
                    },
                },
            )
            .await
        }
    }
}

async fn workspace_cmd(c: &Client, out: &Out, cmd: WorkspaceCmd) -> Result<i32, ClientError> {
    let st = state(c).await?;
    match cmd {
        WorkspaceCmd::List { all, repo } => {
            let repo_id = match &repo {
                Some(r) => Some(find_repo(&st, r)?.id.clone()),
                None => None,
            };
            let list: Vec<&Workspace> = st
                .workspaces
                .iter()
                .filter(|w| all || w.state != mx_proto::WorkspaceState::Archived)
                .filter(|w| repo_id.as_ref().is_none_or(|r| &w.repo_id == r))
                .collect();
            out.print(&serde_json::to_value(&list)?, || {
                if list.is_empty() {
                    return "no workspaces".to_owned();
                }
                list.iter()
                    .map(|w| ws_line(w))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        WorkspaceCmd::Create {
            repo,
            task,
            title,
            target,
        } => {
            let r = find_repo(&st, &repo)?;
            let ws: Workspace = c
                .call(
                    "workspace.create",
                    &WorkspaceCreateParams {
                        repo_id: r.id.clone(),
                        task,
                        title,
                        target_branch: target,
                        ..Default::default()
                    },
                )
                .await?;
            out.print(&serde_json::to_value(&ws)?, || {
                format!(
                    "created {} on branch {} ({})",
                    label(&ws),
                    ws.branch,
                    ws.path
                )
            });
        }
        WorkspaceCmd::Get { ws } => {
            let w = workspace(&st, &ws).await?;
            out.print(&serde_json::to_value(w)?, || ws_detail(w, &st));
        }
        WorkspaceCmd::Rename { title, ws } => {
            let w = workspace(&st, &ws).await?;
            let w: Workspace = c
                .call("workspace.update", &json!({"id": w.id, "title": title}))
                .await?;
            out.print(&serde_json::to_value(&w)?, || {
                format!("renamed {} to {}", w.id, w.title)
            });
        }
        WorkspaceCmd::Archive { ws } => {
            let w = workspace(&st, &ws).await?;
            let w: Workspace = c.call("workspace.archive", &json!({"id": w.id})).await?;
            out.print(&serde_json::to_value(&w)?, || {
                format!("archiving {}", label(&w))
            });
        }
        WorkspaceCmd::Restore { ws, new_branch } => {
            let w = workspace(&st, &ws).await?;
            let mut p = json!({"id": w.id});
            if new_branch {
                p["newBranch"] = json!(true);
            }
            let w: Workspace = c.call("workspace.restore", &p).await?;
            out.print(&serde_json::to_value(&w)?, || {
                format!("restoring {} on {}", label(&w), w.branch)
            });
        }
        WorkspaceCmd::Status { ws, set } => {
            let w = workspace(&st, &ws).await?;
            match set {
                Some(label_) => {
                    let status = match label_ {
                        StatusLabel::Backlog => json!("backlog"),
                        StatusLabel::InProgress => json!("inProgress"),
                        StatusLabel::InReview => json!("inReview"),
                        StatusLabel::Done => json!("done"),
                        StatusLabel::Canceled => json!("canceled"),
                        StatusLabel::None => Value::Null,
                    };
                    let w: Workspace = c
                        .call("workspace.organize", &json!({"id": w.id, "status": status}))
                        .await?;
                    out.print(&serde_json::to_value(&w)?, || {
                        format!(
                            "{}: status {}",
                            label(&w),
                            w.status
                                .as_ref()
                                .map(state_name)
                                .unwrap_or_else(|| "cleared".into())
                        )
                    });
                }
                None => {
                    let sessions: Vec<Value> = st
                        .sessions
                        .iter()
                        .filter(|s| s.workspace_id == w.id)
                        .map(|s| json!({"id": s.id, "title": s.title, "status": s.status}))
                        .collect();
                    let v = json!({
                        "id": w.id, "shortId": w.short_id, "title": w.title, "state": w.state,
                        "status": w.status, "branch": w.branch, "targetBranch": w.target_branch,
                        "stats": w.stats, "pr": w.pr, "prUrl": w.pr_url, "sessions": sessions,
                    });
                    out.print(&v, || ws_detail(w, &st));
                }
            }
        }
        WorkspaceCmd::Open { ws } => {
            let w = workspace(&st, &ws).await?;
            open_url(&format!("multiplex://workspace/{}", w.id))?;
            out.print(&json!({"opened": w.id}), || format!("opened {}", label(w)));
        }
    }
    Ok(exit::OK)
}

async fn session_cmd(c: &Client, out: &Out, cmd: SessionCmd) -> Result<i32, ClientError> {
    let st = state(c).await?;
    match cmd {
        SessionCmd::List { ws } => {
            let w = workspace(&st, &ws).await?;
            let list = match c
                .call_value("session.list", json!({"workspaceId": w.id}))
                .await
            {
                Ok(v) => v["sessions"].clone(),
                // An M2 daemon: the sessions in state.
                Err(e) if e.rpc().is_some_and(|o| o.code == -32601) => serde_json::to_value(
                    st.sessions
                        .iter()
                        .filter(|s| s.workspace_id == w.id)
                        .collect::<Vec<_>>(),
                )?,
                Err(e) => return Err(e),
            };
            let active = w.active_session_id.clone().unwrap_or_default();
            out.print(&list, || {
                list.as_array()
                    .into_iter()
                    .flatten()
                    .map(|s| {
                        let id = s["id"].as_str().unwrap_or("");
                        format!(
                            "{} {} {:<14} {}",
                            if id == active { "*" } else { " " },
                            id,
                            s["status"].as_str().unwrap_or(""),
                            s["title"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        SessionCmd::Create { ws, title } => {
            let w = workspace(&st, &ws).await?;
            let mut p = json!({"workspaceId": w.id});
            if let Some(t) = title {
                p["title"] = json!(t);
            }
            let s: mx_proto::Session = c.call("session.create", &p).await?;
            out.print(&serde_json::to_value(&s)?, || {
                format!("created session {} in {}", s.id, label(w))
            });
        }
        SessionCmd::Send { text, s, mode } => {
            let (_, sid) = session_of(c, &st, &s, true).await?;
            let r: SessionSendResult = c
                .call(
                    "session.send",
                    &SessionSendParams {
                        session_id: sid,
                        text,
                        client_message_id: crate::new_id(),
                        mode: Some(match mode {
                            Mode::Auto => SendMode::Auto,
                            Mode::Steer => SendMode::Steer,
                            Mode::Queue => SendMode::Queue,
                        }),
                        attachments: None,
                        origin: None,
                    },
                )
                .await?;
            out.print(&serde_json::to_value(&r)?, || state_name(&r.delivery));
        }
        SessionCmd::Tail { s, no_follow } => {
            let (_, sid) = session_of(c, &st, &s, false).await?;
            return tail(c, out, &sid, no_follow).await;
        }
        SessionCmd::Cancel { s } => {
            let (_, sid) = session_of(c, &st, &s, false).await?;
            c.call_value("session.interrupt", json!({"sessionId": sid}))
                .await?;
            out.print(&json!({"sessionId": sid}), || "cancelled".to_owned());
        }
        SessionCmd::Rename { title, s } => {
            let (_, sid) = session_of(c, &st, &s, false).await?;
            let v = c
                .call_value("session.rename", json!({"sessionId": sid, "title": title}))
                .await?;
            out.print(&v, || {
                format!("renamed {sid} to {}", v["title"].as_str().unwrap_or(""))
            });
        }
        SessionCmd::Fork { s, turn, to } => {
            let (_, sid) = session_of(c, &st, &s, false).await?;
            let turn = match turn {
                Some(t) => t,
                None => latest_turn(c, &sid)
                    .await?
                    .ok_or_else(|| not_found(format!("session {sid} has no turns yet")))?,
            };
            let v = c
                .call_value(
                    "session.fork",
                    json!({"sessionId": sid, "turnId": turn, "target": match to {
                        ForkTarget::Tab => "tab",
                        ForkTarget::Workspace => "workspace",
                    }}),
                )
                .await?;
            out.print(&v, || {
                if let Some(w) = v.get("workspace").filter(|w| !w.is_null()) {
                    format!("forked into workspace {}", w["id"].as_str().unwrap_or(""))
                } else {
                    format!(
                        "forked into session {}",
                        v.pointer("/session/id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                    )
                }
            });
        }
    }
    Ok(exit::OK)
}

/// The newest turn id among a session's items.
async fn latest_turn(c: &Client, sid: &str) -> Result<Option<String>, ClientError> {
    let page = c
        .call_value("session.items", json!({"sessionId": sid, "limit": 2000}))
        .await?;
    Ok(page["items"].as_array().and_then(|items| {
        items
            .iter()
            .rev()
            .find_map(|i| i.get("turnId").and_then(Value::as_str).map(str::to_owned))
    }))
}

async fn tail(c: &Client, out: &Out, sid: &str, no_follow: bool) -> Result<i32, ClientError> {
    if !no_follow {
        c.call::<_, Value>("subscribe", &json!({"topics": [format!("session:{sid}")]}))
            .await?;
    }
    let page: SessionItemsResult = c
        .call("session.items", &json!({"sessionId": sid, "limit": 2000}))
        .await?;
    let mut shown = std::collections::HashMap::new();
    for item in &page.items {
        print_item(out, item);
        shown.insert(item.id().to_owned(), item.clone());
    }
    if no_follow {
        return Ok(exit::OK);
    }
    loop {
        let Some(ev) = c.next_event(Duration::from_secs(3600)).await else {
            continue;
        };
        match ev.body {
            EventBody::Items { items } => {
                for item in items {
                    if shown.get(item.id()) != Some(&item) {
                        print_item(out, &item);
                        shown.insert(item.id().to_owned(), item);
                    }
                }
            }
            EventBody::Reset if !out.json => {
                println!("--- rolled back ---");
            }
            _ => {}
        }
    }
}

async fn repo_cmd(c: &Client, out: &Out, cmd: RepoCmd) -> Result<i32, ClientError> {
    match cmd {
        RepoCmd::List => {
            let st = state(c).await?;
            out.print(&serde_json::to_value(&st.repos)?, || {
                if st.repos.is_empty() {
                    return "no repositories".to_owned();
                }
                st.repos
                    .iter()
                    .map(|r| format!("{:<20} {:<10} {}", r.name, r.default_branch, r.path))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        RepoCmd::Add { path } => {
            let abs = std::fs::canonicalize(&path).unwrap_or(path);
            let repo: Repo = c
                .call("repo.add", &json!({"path": abs.to_string_lossy()}))
                .await?;
            out.print(&serde_json::to_value(&repo)?, || {
                format!("added {} ({})", repo.name, repo.path)
            });
        }
        RepoCmd::Clone {
            url,
            parent_dir,
            name,
        } => {
            let mut p = json!({"url": url});
            if let Some(d) = parent_dir {
                let d = std::fs::canonicalize(&d).unwrap_or(d);
                p["parentDir"] = json!(d.to_string_lossy());
            }
            if let Some(n) = name {
                p["name"] = json!(n);
            }
            let job = c.call_value("repo.clone", p).await?;
            let id = job["id"].as_str().unwrap_or_default().to_owned();
            let done = wait_job(c, out, &id).await?;
            if done["state"] != "succeeded" {
                let msg = done
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("the clone failed");
                eprintln!("multiplex: {msg}");
                return Ok(match done.pointer("/error/kind").and_then(Value::as_str) {
                    Some("notFound") => exit::NOT_FOUND,
                    Some("auth" | "pathOccupied") => exit::REFUSED,
                    _ if done["state"] == "cancelled" => exit::INTERRUPTED,
                    _ => exit::ERROR,
                });
            }
            out.print(&done, || {
                format!(
                    "cloned and added (repository {})",
                    done.pointer("/result/repoId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                )
            });
        }
    }
    Ok(exit::OK)
}

/// Waits for a job to finish, printing its progress on stderr.
async fn wait_job(c: &Client, out: &Out, id: &str) -> Result<Value, ClientError> {
    let mut last = String::new();
    loop {
        let list = c
            .call_value("job.list", json!({"includeFinished": true}))
            .await?;
        let job = list["jobs"]
            .as_array()
            .and_then(|j| j.iter().find(|j| j["id"] == id).cloned())
            .ok_or_else(|| not_found(format!("job {id} disappeared")))?;
        if job["state"] != "running" {
            return Ok(job);
        }
        let msg = job
            .pointer("/progress/message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if !out.json && !msg.is_empty() && msg != last {
            eprintln!("{msg}");
            last = msg;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

async fn section_cmd(c: &Client, out: &Out, cmd: SectionCmd) -> Result<i32, ClientError> {
    let st = c.call_value("state.get", json!({})).await?;
    let sections = st["sections"].as_array().cloned().unwrap_or_default();
    match cmd {
        SectionCmd::List => {
            let v = Value::Array(sections.clone());
            out.print(&v, || {
                if sections.is_empty() {
                    return "no sections".to_owned();
                }
                sections
                    .iter()
                    .map(|s| {
                        format!(
                            "{:<38} {}",
                            s["id"].as_str().unwrap_or(""),
                            s["name"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        SectionCmd::Create { name } => {
            let v = c
                .call_value("section.create", json!({"name": name}))
                .await?;
            out.print(&v, || {
                format!("created section {}", v["name"].as_str().unwrap_or(""))
            });
        }
        SectionCmd::Delete { section } => {
            let s = sections
                .iter()
                .find(|s| s["id"] == section.as_str())
                .or_else(|| sections.iter().find(|s| s["name"] == section.as_str()))
                .ok_or_else(|| not_found(format!("no section {section:?}")))?;
            let id = s["id"].as_str().unwrap_or_default().to_owned();
            c.call_value("section.delete", json!({"id": id})).await?;
            out.print(&json!({"deleted": id}), || {
                format!("deleted section {}", s["name"].as_str().unwrap_or(""))
            });
        }
    }
    Ok(exit::OK)
}

fn env_scope(st: &StateGetResult, repo: Option<&str>) -> Result<Value, ClientError> {
    Ok(match repo {
        Some(r) => json!({"scope": "repo", "repoId": find_repo(st, r)?.id}),
        None => json!({"scope": "user"}),
    })
}

async fn env_cmd(c: &Client, out: &Out, cmd: EnvCmd) -> Result<i32, ClientError> {
    let st = state(c).await?;
    match cmd {
        EnvCmd::Get { key, repo } => {
            let cfg = c
                .call_value("env.get", env_scope(&st, repo.as_deref())?)
                .await?;
            let vars: Vec<Value> = cfg["vars"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|v| key.as_deref().is_none_or(|k| v["key"] == k))
                .collect();
            if let Some(k) = &key
                && vars.is_empty()
            {
                return Err(not_found(format!("{k} is not set")));
            }
            out.print(&Value::Array(vars.clone()), || {
                vars.iter()
                    .map(|v| {
                        let k = v["key"].as_str().unwrap_or("");
                        if v["secret"].as_bool() == Some(true) {
                            format!("{k}=******** (secret)")
                        } else {
                            format!("{k}={}", v["value"].as_str().unwrap_or(""))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        EnvCmd::Set {
            key,
            value,
            repo,
            secret,
            delete,
        } => {
            let mut p = env_scope(&st, repo.as_deref())?;
            let var = if delete {
                json!({"key": key, "value": Value::Null})
            } else {
                let Some(value) = value else {
                    return Err(usage("give a VALUE, or --delete"));
                };
                json!({"key": key, "value": value, "secret": secret})
            };
            p["vars"] = json!([var]);
            let cfg = c.call_value("env.set", p).await?;
            out.print(&cfg, || {
                if delete {
                    format!("removed {key}")
                } else {
                    format!("set {key}")
                }
            });
        }
    }
    Ok(exit::OK)
}

async fn auth_cmd(c: &Client, out: &Out, cmd: AuthCmd) -> Result<i32, ClientError> {
    match cmd {
        AuthCmd::Status => {
            let st = state(c).await?;
            let Some(account) = st.settings.account.clone() else {
                out.print(&json!({"signedIn": false}), || "signed out".to_owned());
                return Ok(exit::REFUSED);
            };
            let me = c.call_value("account.me", json!({})).await.ok();
            let v = json!({"signedIn": true, "account": account, "me": me});
            out.print(&v, || {
                let mut lines = vec![format!("signed in as {}", account.login)];
                if let Some(email) = me
                    .as_ref()
                    .and_then(|m| m.pointer("/user/email"))
                    .and_then(Value::as_str)
                {
                    lines.push(format!("email: {email}"));
                }
                if let Some(orgs) = me.as_ref().and_then(|m| m["orgs"].as_array()) {
                    for o in orgs {
                        lines.push(format!(
                            "org: {} ({}, {})",
                            o["name"].as_str().unwrap_or(""),
                            o["role"].as_str().unwrap_or("member"),
                            o["plan"].as_str().unwrap_or("free")
                        ));
                    }
                }
                lines.join("\n")
            });
        }
        AuthCmd::Login => {
            let st = state(c).await?;
            if let Some(a) = &st.settings.account {
                out.print(&json!({"signedIn": true, "account": a}), || {
                    format!("already signed in as {}", a.login)
                });
                return Ok(exit::OK);
            }
            let v = c.call_value("account.signInStart", json!({})).await?;
            let url = v["url"].as_str().unwrap_or_default().to_owned();
            if !out.json {
                eprintln!("Opening the browser to sign in with GitHub…\n{url}");
            }
            open_url(&url)?;
            // The browser hands the result to the Multiplex app, which
            // finishes the sign-in with the daemon.
            for _ in 0..600 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if let Some(a) = state(c).await?.settings.account {
                    out.print(&json!({"signedIn": true, "account": a}), || {
                        format!("signed in as {}", a.login)
                    });
                    return Ok(exit::OK);
                }
            }
            return Err(ClientError::Timeout);
        }
        AuthCmd::Logout => {
            c.call_value("account.signOut", json!({})).await?;
            out.print(&json!({"signedIn": false}), || "signed out".to_owned());
        }
    }
    Ok(exit::OK)
}

async fn preview_cmd(c: &Client, out: &Out, cmd: PreviewCmd) -> Result<i32, ClientError> {
    let st = state(c).await?;
    match cmd {
        PreviewCmd::List { ws } => {
            let w = workspace(&st, &ws).await?;
            let v = c.call_value("workspace.ports", json!({"id": w.id})).await?;
            out.print(&v, || {
                let mut lines = vec![format!(
                    "default   {}",
                    v["defaultUrl"].as_str().unwrap_or("")
                )];
                for p in v["previewUrls"].as_array().into_iter().flatten() {
                    let url = p["url"].as_str().or(p.as_str()).unwrap_or("");
                    let name = p["name"]
                        .as_str()
                        .or(p["label"].as_str())
                        .unwrap_or("preview");
                    lines.push(format!("{name:<9} {url}"));
                }
                for u in v["detectedUrls"].as_array().into_iter().flatten() {
                    lines.push(format!("detected  {}", u.as_str().unwrap_or("")));
                }
                for l in v["listening"].as_array().into_iter().flatten() {
                    lines.push(format!(
                        "port      {} ({}, pid {})",
                        l["port"],
                        l["process"].as_str().unwrap_or(""),
                        l["pid"]
                    ));
                }
                lines.join("\n")
            });
        }
        PreviewCmd::Open { url, ws } => {
            let w = workspace(&st, &ws).await?;
            let url = match url {
                Some(u) => u,
                None => c.call_value("workspace.ports", json!({"id": w.id})).await?["defaultUrl"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            };
            let parsed = url::Url::parse(&url).map_err(|_| usage(format!("{url} is not a URL")))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(usage("only http(s) URLs open in the preview"));
            }
            let enc =
                |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
            open_url(&format!(
                "multiplex://open-browser?url={}&workspace={}",
                enc(&url),
                enc(&w.id)
            ))?;
            out.print(&json!({"opened": url, "workspaceId": w.id}), || {
                format!("opened {url}")
            });
        }
    }
    Ok(exit::OK)
}

fn print_item(out: &Out, item: &ChatItem) {
    if out.json {
        println!("{}", serde_json::to_string(item).unwrap_or_default());
    } else {
        println!("{}", crate::session::items_text(item));
    }
}

/// Folds the M1 positional workspace of `approve`/`deny` into `-w`.
fn with_legacy_ws(mut s: Sess, legacy: Option<String>) -> Sess {
    if legacy.is_some() {
        s.ws.workspace = legacy;
    }
    s
}

async fn resolve(
    c: &Client,
    out: &Out,
    s: &Sess,
    approve: bool,
    message: Option<String>,
) -> Result<i32, ClientError> {
    let st = state(c).await?;
    let (ws, sid) = session_of(c, &st, s, false).await?;
    let page: SessionItemsResult = c
        .call("session.items", &json!({"sessionId": sid, "limit": 2000}))
        .await?;
    let pending = page.items.iter().rev().find_map(|i| match i {
        ChatItem::Interaction {
            id,
            interaction,
            status: InteractionStatus::Pending,
            ..
        } => Some((id.clone(), interaction.clone())),
        _ => None,
    });
    let Some((iid, interaction)) = pending else {
        return Err(not_found(format!(
            "{} has nothing waiting for an answer",
            label(&ws)
        )));
    };
    let decision = match (&interaction, approve) {
        (Interaction::Permission { .. }, true) => "allow",
        (Interaction::Plan { .. }, true) => "approvePlan",
        (Interaction::Plan { .. }, false) => "rejectPlan",
        (Interaction::Question { .. }, true) => {
            eprintln!("multiplex: questions need an answer; use the app");
            return Ok(exit::USAGE);
        }
        (_, false) => "deny",
    };
    let mut params = json!({"sessionId": sid, "interactionId": iid, "decision": decision});
    if let Some(m) = message {
        params["message"] = Value::String(m);
    }
    c.call::<_, Value>("session.resolve", &params).await?;
    out.print(&json!({"interactionId": iid, "decision": decision}), || {
        decision.to_string()
    });
    Ok(exit::OK)
}

// ---- remote (reference client) ----------------------------------------------------

fn remote_code(e: &RemoteError) -> i32 {
    match e {
        RemoteError::Rpc(obj) => exit_code(&ClientError::Rpc(obj.clone())),
        RemoteError::Refused { .. } | RemoteError::KeyMismatch => exit::REFUSED,
        RemoteError::Relay {
            status: Some(404), ..
        } => exit::NOT_FOUND,
        RemoteError::Relay {
            status: Some(401 | 403),
            ..
        } => exit::REFUSED,
        RemoteError::Relay { .. } | RemoteError::Closed | RemoteError::Timeout => exit::UNAVAILABLE,
        RemoteError::Protocol(_) => exit::ERROR,
    }
}

fn remote_fail(e: RemoteError) -> i32 {
    eprintln!("multiplex: {e}");
    remote_code(&e)
}

fn remote_token(opts: &RemoteOpts) -> Option<String> {
    opts.token
        .clone()
        .or_else(|| std::env::var("MULTIPLEX_REMOTE_TOKEN").ok())
        .filter(|t| !t.trim().is_empty())
}

fn remote_api(opts: &RemoteOpts) -> String {
    opts.api_url
        .clone()
        .or_else(|| std::env::var(crate::cloud::API_URL_ENV).ok())
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| crate::cloud::DEFAULT_API_URL.to_owned())
        .trim_end_matches('/')
        .to_owned()
}

async fn remote(paths: &Paths, out: &Out, cmd: RemoteCmd) -> i32 {
    let opts = match &cmd {
        RemoteCmd::Pair { opts, .. } | RemoteCmd::Call { opts, .. } => opts.clone(),
    };
    let Some(token) = remote_token(&opts) else {
        eprintln!(
            "multiplex: remote control needs an access token of a device signed in to the same account (--token or MULTIPLEX_REMOTE_TOKEN)"
        );
        return exit::USAGE;
    };
    let id_path = opts
        .identity
        .clone()
        .unwrap_or_else(|| default_identity_path(&paths.data_dir));
    match cmd {
        RemoteCmd::Pair { url, name, .. } => {
            let link = match PairingLink::parse(&url) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("multiplex: {e}");
                    return exit::USAGE;
                }
            };
            let default_name = format!("{} (CLI)", crate::cloud::device_name());
            let mut identity = match ClientIdentity::load_or_create(
                &id_path,
                name.as_deref().unwrap_or(&default_name),
            ) {
                Ok(i) => i,
                Err(e) => {
                    eprintln!("multiplex: {e}");
                    return exit::ERROR;
                }
            };
            if let Some(n) = &name {
                identity.name = n.clone();
            }
            let key = match identity.key() {
                Ok(k) => k,
                Err(e) => {
                    eprintln!("multiplex: {e}");
                    return exit::ERROR;
                }
            };
            let api = remote_api(&opts);
            let hello = ClientHello::Pair {
                pair: link.code.clone(),
                name: identity.name.clone(),
            };
            let session =
                match RemoteSession::connect(&api, &token, &link.host, &link.host_key, &key, hello)
                    .await
                {
                    Ok(s) => s,
                    Err(e) => return remote_fail(e),
                };
            let device = session.welcome.device.clone();
            session.close().await;
            identity.remember(PairedHost {
                host: link.host.clone(),
                host_key: base64::Engine::encode(
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                    &link.host_key,
                ),
                api_url: api,
                device_id: device.as_ref().map(|d| d.id.clone()).unwrap_or_default(),
            });
            if let Err(e) = identity.save(&id_path) {
                eprintln!("multiplex: {e}");
                return exit::ERROR;
            }
            out.print(&json!({"host": link.host, "device": device}), || {
                format!("paired with {} as {}", link.host, identity.name)
            });
            exit::OK
        }
        RemoteCmd::Call {
            method,
            params,
            host,
            ..
        } => {
            let params = match parse_json_arg(params.as_deref()) {
                Ok(p) => p,
                Err(e) => return fail(e),
            };
            let identity = match std::fs::metadata(&id_path) {
                Ok(_) => match ClientIdentity::load_or_create(&id_path, "") {
                    Ok(i) => i,
                    Err(e) => {
                        eprintln!("multiplex: {e}");
                        return exit::ERROR;
                    }
                },
                Err(_) => {
                    eprintln!(
                        "multiplex: not paired with any Mac yet (multiplex remote pair <link>)"
                    );
                    return exit::NOT_FOUND;
                }
            };
            let paired = match &host {
                Some(h) => identity.hosts.iter().find(|p| &p.host == h),
                None => identity.hosts.last(),
            };
            let Some(paired) = paired.cloned() else {
                eprintln!("multiplex: not paired with that Mac (multiplex remote pair <link>)");
                return exit::NOT_FOUND;
            };
            let Ok(host_key) = base64::Engine::decode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                &paired.host_key,
            ) else {
                eprintln!("multiplex: the identity file has a bad host key");
                return exit::ERROR;
            };
            let key = match identity.key() {
                Ok(k) => k,
                Err(e) => {
                    eprintln!("multiplex: {e}");
                    return exit::ERROR;
                }
            };
            let api = opts
                .api_url
                .clone()
                .unwrap_or_else(|| paired.api_url.clone());
            let hello = ClientHello::Hello {
                hello: identity.name.clone(),
            };
            let mut session =
                match RemoteSession::connect(&api, &token, &paired.host, &host_key, &key, hello)
                    .await
                {
                    Ok(s) => s,
                    Err(e) => return remote_fail(e),
                };
            let r = session.call(&method, params).await;
            session.close().await;
            match r {
                Ok(v) => {
                    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                    exit::OK
                }
                Err(e) => remote_fail(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct T {
        #[command(flatten)]
        args: CliArgs,
    }

    fn parse(args: &[&str]) -> CliArgs {
        T::try_parse_from(std::iter::once("multiplex").chain(args.iter().copied()))
            .unwrap()
            .args
    }

    #[test]
    fn parses_the_command_set() {
        for a in [
            &["workspace", "list", "--all"][..],
            &["ws", "create", "app", "Fix the bug", "--title", "Bug"],
            &["workspace", "get", "-w", "W-3"],
            &["workspace", "rename", "New title", "-w", "3"],
            &["workspace", "archive"],
            &["workspace", "restore", "--new-branch", "-w", "x"],
            &["workspace", "status", "--set", "in-review"],
            &["workspace", "open"],
            &["session", "list"],
            &["session", "create", "--title", "t"],
            &["session", "send", "hello", "--mode", "queue"],
            &["session", "tail", "--no-follow", "-s", "s1"],
            &["session", "cancel"],
            &["session", "rename", "x"],
            &["session", "fork", "--to", "workspace"],
            &["repo", "list"],
            &["repo", "add", "."],
            &["repo", "clone", "owner/name"],
            &["section", "list"],
            &["section", "create", "Review"],
            &["section", "delete", "Review"],
            &["model", "list", "--refresh"],
            &["env", "get", "KEY", "--repo", "app"],
            &["env", "set", "KEY", "v", "--secret"],
            &["auth", "status"],
            &["auth", "login"],
            &["auth", "logout"],
            &["remote", "pair", "multiplex://pair?x", "--token", "t"],
            &["remote", "call", "state.get", "{}"],
            &["preview", "list"],
            &["preview", "open", "http://localhost:3000"],
            &["call", "hello"],
            &["--json", "status"],
            // M1 spellings.
            &["workspaces", "--all"],
            &["send", "ws", "text"],
        ] {
            T::try_parse_from(std::iter::once("multiplex").chain(a.iter().copied()))
                .unwrap_or_else(|e| panic!("{a:?}: {e}"));
        }
        assert!(matches!(
            parse(&["workspace", "status", "--set", "none"]).command,
            CliCommand::Workspace(WorkspaceCmd::Status {
                set: Some(StatusLabel::None),
                ..
            })
        ));
    }

    fn ws(id: &str, short: u64, path: &str, title: &str, archived: bool) -> Workspace {
        serde_json::from_value(json!({
            "id": id, "repoId": "r", "number": short, "dirName": format!("dir-{id}"), "title": title,
            "branch": format!("b-{id}"), "targetBranch": "main", "baseCommit": "", "path": path,
            "state": if archived { "archived" } else { "ready" }, "portBase": 0, "createdAt": 1,
            "updatedAt": 1, "revision": 1, "shortId": short,
        }))
        .unwrap()
    }

    #[test]
    fn picks_workspaces() {
        let list = vec![
            ws("a", 1, "/ws/a", "Login", false),
            ws("b", 2, "/ws/b", "Login", true),
            ws("c", 3, "/ws/c", "Same", false),
            ws("d", 4, "/ws/d", "Same", false),
        ];
        let p = |k: Option<&str>, env: Option<&str>, cwd: Option<&str>| {
            pick_workspace(&list, k, env, cwd.map(std::path::Path::new)).map(|w| w.id.clone())
        };
        assert_eq!(p(Some("W-2"), None, None).unwrap(), "b");
        assert_eq!(p(Some("3"), None, None).unwrap(), "c");
        assert_eq!(p(Some("Login"), None, None).unwrap(), "a", "live wins");
        assert_eq!(p(Some("b-d"), None, None).unwrap(), "d");
        assert_eq!(
            exit_code(&p(Some("Same"), None, None).unwrap_err()),
            exit::REFUSED
        );
        assert_eq!(
            exit_code(&p(Some("zzz"), None, None).unwrap_err()),
            exit::NOT_FOUND
        );
        assert_eq!(p(None, Some("c"), None).unwrap(), "c");
        assert_eq!(p(None, None, Some("/ws/d/src/lib")).unwrap(), "d");
        assert_eq!(
            exit_code(&p(None, None, Some("/elsewhere")).unwrap_err()),
            exit::USAGE
        );
        assert_eq!(short_id_of("w-12"), Some(12));
        assert_eq!(short_id_of("W0"), None);
        assert_eq!(short_id_of("abc"), None);
    }

    #[test]
    fn exit_codes() {
        let app = |r, kind: Option<&str>| {
            let mut o = mx_proto::ErrorObject::app(r, "x");
            if let Some(k) = kind {
                o.data = Some(json!({"reason": "INTERNAL", "kind": k}));
            }
            exit_code(&ClientError::Rpc(o))
        };
        use mx_proto::ErrorReason as R;
        assert_eq!(app(R::NotFound, None), exit::NOT_FOUND);
        assert_eq!(app(R::InvalidState, None), exit::REFUSED);
        assert_eq!(app(R::Unauthenticated, None), exit::REFUSED);
        assert_eq!(app(R::AgentUnavailable, None), exit::UNAVAILABLE);
        assert_eq!(app(R::Internal, Some("offline")), exit::UNAVAILABLE);
        assert_eq!(app(R::GitFailed, None), exit::ERROR);
        assert_eq!(exit_code(&ClientError::Closed), exit::UNAVAILABLE);
        assert_eq!(
            exit_code(&ClientError::Rpc(mx_proto::ErrorObject::invalid_params(
                "x"
            ))),
            exit::USAGE
        );
        assert_eq!(
            remote_code(&RemoteError::Relay {
                status: Some(404),
                message: String::new()
            }),
            exit::NOT_FOUND
        );
        assert_eq!(remote_code(&RemoteError::KeyMismatch), exit::REFUSED);
    }
}
