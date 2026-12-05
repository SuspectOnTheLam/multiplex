//! `pty.*` (§2.5) and the forwarding of PTY output to subscribed clients.
//!
//! A client subscribed to `pty:<id>` holds one broadcast receiver of that
//! PTY (a forwarder task). mx-pty counts delivered bytes as unacked while a
//! receiver exists and pauses reading at 1 MiB until `pty.ack`; dropping the
//! last receiver forgets the count.

use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use mx_proto::local::{
    PtyAttachResult, PtyListParams, PtyListResult, PtyOpenParams, PtyOpenResult, PtyWriteParams,
};
use mx_proto::{EventBody, Topic, WorkspaceState};
use mx_pty::{PtyEvent, SpawnOptions};
use mx_store::Queries;
use tokio::sync::broadcast;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Starts forwarding `rx` to `client` as `pty:<id>` events.
pub fn forward(client: &Arc<Client>, pty_id: &str, mut rx: broadcast::Receiver<PtyEvent>) {
    let c = client.clone();
    let id = pty_id.to_owned();
    let task = tokio::spawn(async move {
        let topic = Topic::pty(id.clone());
        loop {
            match rx.recv().await {
                Ok(PtyEvent::Data { seq, bytes }) => {
                    let body = EventBody::Data {
                        data_b64: B64.encode(&bytes),
                        seq,
                    };
                    if !c.send_event(topic.clone(), body) {
                        return;
                    }
                }
                Ok(PtyEvent::Exit { code }) => {
                    c.send_event(topic.clone(), EventBody::Exit { code });
                    return;
                }
                Ok(PtyEvent::Title { .. }) => {}
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(pty = %id, "client {} lagged by {n} chunks", c.id);
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    client.set_pty_forwarder(pty_id, task);
}

/// `subscribe` to `pty:<id>`: a forwarder unless one is already running.
pub fn subscribe(d: &Daemon, client: &Arc<Client>, pty_id: &str) -> ApiResult<()> {
    // M4 panel (L8): the agent-login PTY is never streamed to a client.
    crate::m4::panel::hide_login_pty(d, pty_id)?;
    if client.has_pty_forwarder(pty_id) {
        return Ok(());
    }
    let (_seq, rx) = d.ptys.subscribe(pty_id)?;
    forward(client, pty_id, rx);
    Ok(())
}

/// `pty.open`: a shell (or a command) in a workspace's worktree, or with
/// M3 `repoId` a repository terminal in the main checkout. M3 `kind`,
/// `label` and `preset` give the panel's metadata; at most
/// [`MAX_SHELLS`](crate::m3::panel::terminals::MAX_SHELLS) shells per owner.
pub async fn open(
    d: &Arc<Daemon>,
    client: &Arc<Client>,
    p: PtyOpenParams,
) -> ApiResult<PtyOpenResult> {
    use crate::m3::panel::terminals::{self, MAX_SHELLS, Meta};
    use mx_proto::m3::panel::{PtyKind, PtyOpenKind};

    let kind = match p.kind {
        Some(PtyOpenKind::BigTerminal) => PtyKind::BigTerminal,
        _ => PtyKind::Shell,
    };
    let (key, cwd, mut env, repo_id) = if p.workspace_id.is_empty() {
        let Some(repo_id) = p.repo_id.clone().filter(|r| !r.is_empty()) else {
            return Err(ApiError::invalid_params(
                "workspaceId or repoId is required",
            ));
        };
        let rid = repo_id.clone();
        let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
        if !std::path::Path::new(&repo.path).is_dir() {
            return Err(ApiError::invalid_state("the repository folder is missing"));
        }
        let mut env = d.shell_env().await.child_env();
        env.insert("MULTIPLEX_ROOT_PATH".to_owned(), repo.path.clone());
        env.insert("MULTIPLEX_IS_LOCAL".to_owned(), "1".to_owned());
        (
            terminals::repo_key(&repo_id),
            PathBuf::from(&repo.path),
            env,
            Some(repo_id),
        )
    } else {
        let wid = p.workspace_id.clone();
        let (ws, repo) = d
            .store
            .read_async(move |r| {
                let ws = r.get_workspace(&wid)?;
                let repo = r.get_repo(&ws.repo_id)?;
                Ok((ws, repo))
            })
            .await?;
        if !matches!(
            ws.state,
            WorkspaceState::Ready | WorkspaceState::SettingUp | WorkspaceState::Failed
        ) || !std::path::Path::new(&ws.path).is_dir()
        {
            return Err(ApiError::invalid_state("the workspace has no worktree"));
        }
        let env = crate::scriptenv::layered_env(d, &ws, &repo, &Default::default()).await?;
        (ws.id.clone(), PathBuf::from(&ws.path), env, None)
    };
    env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
    env.insert("TERM_PROGRAM".to_owned(), "Multiplex".to_owned());

    let mut command = p.command.filter(|c| !c.trim().is_empty());
    let settings = d.settings().await?;
    if kind == PtyKind::BigTerminal && command.is_none() {
        command = preset_command(&settings, p.preset.as_deref())?;
    }
    let is_shell = kind == PtyKind::Shell && command.is_none();
    // Interactive shells (also a big terminal without a preset) get the
    // zsh integration shim (OSC 133 marks).
    let integrated =
        command.is_none() && crate::m3::panel::shellint::apply(&d.paths.data_dir, &mut env);
    // From the limit check until the PTY has its metadata: no awaits, so the
    // std mutex is fine, and concurrent opens see each other.
    let gate = d.m3.panel.terms.open_gate();
    if is_shell && terminals::shell_count(d, &key) >= MAX_SHELLS {
        return Err(ApiError::kinded(
            mx_proto::ErrorReason::InvalidState,
            "tooMany",
            format!("Maximum {MAX_SHELLS} terminals allowed"),
        ));
    }
    let (label, index) = match (&p.label, kind) {
        (Some(l), _) if !l.trim().is_empty() => (l.trim().to_owned(), None),
        (_, PtyKind::BigTerminal) => (
            p.preset
                .as_deref()
                .filter(|s| !s.is_empty() && *s != "none")
                .map(preset_label)
                .unwrap_or_else(|| "Terminal".to_owned()),
            None,
        ),
        _ if is_shell => {
            let n = terminals::next_shell_index(d, &key);
            (format!("Terminal {n}"), Some(n))
        }
        _ => ("Terminal".to_owned(), None),
    };
    let lines = scrollback_lines(settings.m3.terminal_scrollback_bytes);
    let mut opts = SpawnOptions::new(key.clone(), cwd)
        .envs(env)
        .inherit_env(false)
        .size(p.cols, p.rows)
        .scrollback(lines);
    if let Some(cmd) = command {
        opts = opts.command(cmd);
    }
    let pty_id = d.ptys.spawn(opts)?;
    d.m3.panel.terms.set_meta(
        &pty_id,
        Meta {
            kind: if is_shell { PtyKind::Shell } else { kind },
            label,
            index: if is_shell { index } else { None },
            action_id: None,
            repo_id,
        },
    );
    if integrated {
        d.m3.panel.terms.mark_integrated(&pty_id);
    }
    drop(gate);
    crate::m3::panel::terminals::schedule_publish(d, &key);
    // A client that opens a terminal watches it.
    let att = d.ptys.attach(&pty_id)?;
    client.subscribe(&[Topic::pty(pty_id.clone())]);
    forward(client, &pty_id, att.events);
    let snapshot = (!att.snapshot.is_empty()).then(|| B64.encode(&att.snapshot));
    Ok(PtyOpenResult {
        pty_id,
        snapshot_b64: snapshot,
    })
}

/// Mirror history lines for a scrollback budget in bytes (about 128 bytes
/// a row), within 500..=50 000.
pub fn scrollback_lines(bytes: u64) -> usize {
    ((bytes / 128) as usize).clamp(500, 50_000)
}

fn preset_label(name: &str) -> String {
    match name {
        "claude" => "Claude".to_owned(),
        other => other.to_owned(),
    }
}

/// The command of a big-terminal preset: `"claude"` runs the configured or
/// installed Claude Code CLI, `"none"` a plain shell, anything else a
/// `Settings.terminalPresets` entry by name. Absent = the default preset.
fn preset_command(
    settings: &mx_proto::Settings,
    preset: Option<&str>,
) -> ApiResult<Option<String>> {
    let name = preset
        .filter(|p| !p.is_empty())
        .unwrap_or(settings.m3.big_terminal_preset.as_str());
    match name {
        "" | "none" => Ok(None),
        "claude" => {
            let bin = settings
                .m3
                .claude_executable_path
                .clone()
                .filter(|p| !p.trim().is_empty())
                .unwrap_or_else(|| "claude".to_owned());
            Ok(Some(shell_quote(&bin)))
        }
        other => settings
            .m3
            .terminal_presets
            .iter()
            .find(|p| p.name == other)
            .map(|p| Some(p.command.clone()))
            .ok_or_else(|| ApiError::invalid_params(format!("no terminal preset named {other:?}"))),
    }
}

/// Single-quotes a word for zsh.
fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@".contains(c))
    {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `pty.attach`: a snapshot; output continues right after it for a client
/// subscribed to `pty:<id>`. A restored terminal answers its saved snapshot.
pub fn attach(d: &Daemon, client: &Arc<Client>, pty_id: &str) -> ApiResult<PtyAttachResult> {
    // M4 panel (L8): the agent-login PTY answers NOT_FOUND.
    crate::m4::panel::hide_login_pty(d, pty_id)?;
    if let Some(r) = d.m3.panel.terms.restored(pty_id) {
        return Ok(PtyAttachResult {
            snapshot_b64: r.snapshot_b64,
        });
    }
    let att = d.ptys.attach(pty_id)?;
    if client.is_subscribed(&Topic::pty(pty_id.to_owned())) {
        forward(client, pty_id, att.events);
    }
    let mut snapshot = att.snapshot;
    if let Some(code) = att.exit_code {
        // The process already ended; no exit event follows.
        snapshot.extend_from_slice(format!("\r\n[process exited with code {code}]\r\n").as_bytes());
    }
    Ok(PtyAttachResult {
        snapshot_b64: B64.encode(&snapshot),
    })
}

/// `pty.list`: a workspace's PTYs, or with M3 `repoId` a repository's
/// terminals; restored terminals come last.
pub fn list(d: &Daemon, p: &PtyListParams) -> PtyListResult {
    let key = if !p.workspace_id.is_empty() {
        p.workspace_id.clone()
    } else if let Some(r) = p.repo_id.as_deref().filter(|r| !r.is_empty()) {
        crate::m3::panel::terminals::repo_key(r)
    } else {
        return PtyListResult { ptys: Vec::new() };
    };
    if crate::m4::panel::is_login_owner(&key) {
        return PtyListResult { ptys: Vec::new() };
    }
    PtyListResult {
        ptys: crate::m3::panel::terminals::list(d, &key),
    }
}

/// `pty.close`: ends a live PTY, or forgets a restored one.
pub async fn close(d: &Arc<Daemon>, client: &Arc<Client>, pty_id: &str) -> ApiResult<()> {
    crate::m4::panel::hide_login_pty(d, pty_id)?;
    if crate::m3::panel::terminals::close_restored(d, pty_id) {
        return Ok(());
    }
    d.ptys.close(pty_id).await?;
    client.drop_pty_forwarder(pty_id);
    Ok(())
}

pub fn write(d: &Daemon, p: &PtyWriteParams) -> ApiResult<()> {
    crate::m4::panel::hide_login_pty(d, &p.pty_id)?;
    let bytes = B64
        .decode(p.data_b64.as_bytes())
        .map_err(|e| ApiError::invalid_params(format!("dataB64 is not base64: {e}")))?;
    d.ptys.write(&p.pty_id, bytes)?;
    Ok(())
}
