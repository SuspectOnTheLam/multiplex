//! PTY metadata (`ptyMeta`), `ptys` events, `pty.output`,
//! `pty.clearScrollback`, repository terminals (`repoTerminal`) and restore
//! snapshots (`ptyRestore`), protocols §5.4.2.
//!
//! mx-pty knows a PTY's owner key, title, pid and exit; this module adds
//! what the panel shows: the kind, the "Terminal N" label and index, the
//! action, the foreground program, detected URLs, listening ports and GUI
//! apps. A manager-wide [`PtyObserver`] sees every PTY (also the setup and
//! archive scripts lifecycle starts) without subscribing to it.
//!
//! Owner keys: a workspace PTY's key is the workspace id; a repository
//! terminal's is `repo:<repoId>`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use mx_proto::local::PtyInfo;
use mx_proto::m3::panel::{PtyApp, PtyKind, PtyOutputParams, PtyOutputResult};
use mx_proto::{EventBody, Topic};
use mx_pty::PtyObserver;
use serde::{Deserialize, Serialize};

use super::TerminalSource;
use super::shellint::{MarkScanner, ShellTrack};
use super::urls::{LineScanner, merge_newest};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// Shell terminals allowed per workspace (`pty.open` answers `tooMany`).
pub const MAX_SHELLS: usize = 5;
/// `pty.output` defaults.
pub const DEFAULT_OUTPUT_LINES: u32 = 200;
pub const MAX_OUTPUT_LINES: u32 = 5000;

/// The owner key of a repository terminal.
pub fn repo_key(repo_id: &str) -> String {
    format!("repo:{repo_id}")
}

/// What the panel knows about a PTY beyond mx-pty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    pub kind: PtyKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

/// A terminal saved at the last graceful shutdown, shown read-only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    /// The owner key (workspace id or `repo:<id>`).
    pub key: String,
    pub info: PtyInfo,
    pub cols: u16,
    pub rows: u16,
    pub snapshot_b64: String,
}

/// Live per-PTY data gathered by the observer and the pollers.
#[derive(Debug, Default)]
struct Live {
    scanner: LineScanner,
    urls: Vec<String>,
    ports: Vec<u16>,
    apps: Vec<PtyApp>,
    program: Option<String>,
    marks: MarkScanner,
    shell: ShellTrack,
}

#[derive(Default)]
struct Inner {
    meta: HashMap<String, Meta>,
    live: HashMap<String, Live>,
    restored: HashMap<String, Restored>,
    /// Owner keys with a `ptys` event scheduled.
    pending: HashSet<String>,
}

/// The panel's PTY bookkeeping.
#[derive(Default)]
pub struct Terms {
    inner: Mutex<Inner>,
    /// Held by `pty.open` from the shell-limit check until the new PTY has
    /// its metadata, so concurrent opens can't both pass the limit or get
    /// the same "Terminal N".
    open_gate: Mutex<()>,
}

impl Terms {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Serializes shell opens (see `open_gate`). Hold it without awaiting.
    pub fn open_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.open_gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_meta(&self, pty_id: &str, meta: Meta) {
        self.lock().meta.insert(pty_id.to_owned(), meta);
    }

    pub fn meta(&self, pty_id: &str) -> Option<Meta> {
        self.lock().meta.get(pty_id).cloned()
    }

    /// An interactive shell started with the integration shim: "Starting"
    /// until its first prompt.
    pub fn mark_integrated(&self, pty_id: &str) {
        let mut g = self.lock();
        let live = g.live.entry(pty_id.to_owned()).or_default();
        if live.shell.state.is_none() {
            live.shell = ShellTrack::starting();
        }
    }

    pub fn urls(&self, pty_id: &str) -> Vec<String> {
        self.lock()
            .live
            .get(pty_id)
            .map(|l| l.urls.clone())
            .unwrap_or_default()
    }

    pub fn restored(&self, pty_id: &str) -> Option<Restored> {
        self.lock().restored.get(pty_id).cloned()
    }

    fn restored_of(&self, key: &str) -> Vec<Restored> {
        let mut v: Vec<Restored> = self
            .lock()
            .restored
            .values()
            .filter(|r| r.key == key)
            .cloned()
            .collect();
        v.sort_by_key(|r| r.info.started_at);
        v
    }

    /// Records the ports and apps of a PTY; true when they changed.
    pub(crate) fn set_ports(&self, pty_id: &str, ports: Vec<u16>, apps: Vec<PtyApp>) -> bool {
        let mut g = self.lock();
        let live = g.live.entry(pty_id.to_owned()).or_default();
        let changed = live.ports != ports || live.apps != apps;
        live.ports = ports;
        live.apps = apps;
        changed
    }

    /// Records the foreground program; true when it changed.
    pub(crate) fn set_program(&self, pty_id: &str, program: Option<String>) -> bool {
        let mut g = self.lock();
        let live = g.live.entry(pty_id.to_owned()).or_default();
        let changed = live.program != program;
        live.program = program;
        changed
    }

    fn forget(&self, pty_id: &str) {
        let mut g = self.lock();
        g.meta.remove(pty_id);
        g.live.remove(pty_id);
    }
}

// ---- conversion -------------------------------------------------------------------

/// The kind of a PTY nobody registered (lifecycle's scripts), from its title.
fn inferred_kind(info: &mx_pty::PtyInfo) -> PtyKind {
    match info.title.as_str() {
        "Setup" => PtyKind::Setup,
        "Archive" => PtyKind::Archive,
        "Run" => PtyKind::Run,
        _ if info.command.is_some() => PtyKind::Action,
        _ => PtyKind::Shell,
    }
}

/// The wire `PtyInfo` of a live PTY.
pub fn to_wire(d: &Daemon, info: mx_pty::PtyInfo) -> PtyInfo {
    let terms = &d.m3.panel.terms;
    let g = terms.lock();
    let meta = g.meta.get(&info.pty_id).cloned().unwrap_or_else(|| Meta {
        kind: inferred_kind(&info),
        label: info.title.clone(),
        ..Default::default()
    });
    let live = g.live.get(&info.pty_id);
    let (workspace_id, repo_id) = match info.workspace_id.strip_prefix("repo:") {
        Some(r) => (None, Some(r.to_owned())),
        None => (
            (!info.workspace_id.is_empty()).then(|| info.workspace_id.clone()),
            meta.repo_id.clone(),
        ),
    };
    PtyInfo {
        pty_id: info.pty_id,
        title: info.title,
        running: info.running,
        kind: meta.kind,
        label: meta.label,
        index: meta.index,
        program: if info.running {
            live.and_then(|l| l.program.clone())
        } else {
            None
        },
        exit_code: info.exit_code,
        started_at: info.created_at,
        ended_at: info.ended_at,
        restored: false,
        ports: if info.running {
            live.map(|l| l.ports.clone()).unwrap_or_default()
        } else {
            Vec::new()
        },
        urls: live.map(|l| l.urls.clone()).unwrap_or_default(),
        apps: if info.running {
            live.map(|l| l.apps.clone()).unwrap_or_default()
        } else {
            Vec::new()
        },
        action_id: meta.action_id,
        workspace_id,
        repo_id,
        shell_state: if info.running {
            live.and_then(|l| l.shell.state)
        } else {
            None
        },
        last_exit_code: live.and_then(|l| l.shell.last_exit),
    }
}

/// Every PTY of an owner key: live ones oldest first, then restored ones.
pub fn list(d: &Daemon, key: &str) -> Vec<PtyInfo> {
    // M4 panel (L8): the agent-login PTY is never listed.
    if crate::m4::panel::is_login_owner(key) {
        return Vec::new();
    }
    let mut out: Vec<PtyInfo> = d
        .ptys
        .list(key)
        .into_iter()
        .map(|i| to_wire(d, i))
        .collect();
    out.extend(
        d.m3.panel
            .terms
            .restored_of(key)
            .into_iter()
            .map(|r| r.info),
    );
    out
}

/// The next free "Terminal N" index of an owner (1-based).
pub fn next_shell_index(d: &Daemon, key: &str) -> u32 {
    let used: HashSet<u32> = list(d, key)
        .iter()
        .filter(|p| p.kind == PtyKind::Shell)
        .filter_map(|p| p.index)
        .collect();
    (1..).find(|n| !used.contains(n)).unwrap_or(1)
}

/// Live shell terminals of an owner. Restored (read-only) ones don't count
/// toward the limit.
pub fn shell_count(d: &Daemon, key: &str) -> usize {
    list(d, key)
        .iter()
        .filter(|p| p.kind == PtyKind::Shell && !p.restored)
        .count()
}

/// Whether a PTY kind is worth restoring after a restart: terminals the
/// user opened. Setup and action output belongs to runs that end with the
/// daemon (their tabs show the next run), and archive scripts are gone.
fn keeps_snapshot(kind: PtyKind) -> bool {
    matches!(kind, PtyKind::Shell | PtyKind::BigTerminal)
}

/// Restored terminals kept per owner: the newest ones win.
pub const MAX_RESTORED_PER_OWNER: usize = MAX_SHELLS;

/// Publishes the full PTY list of a workspace (`workspace:<id>` `ptys`).
pub fn publish(d: &Daemon, key: &str) {
    if key.is_empty() || key.starts_with("repo:") || crate::m4::panel::is_login_owner(key) {
        return;
    }
    let topic = Topic::workspace(key);
    if !d.hub.has_subscribers(&topic) {
        return;
    }
    d.hub.publish(topic, EventBody::Ptys { ptys: list(d, key) });
}

/// Publishes the list soon, coalescing bursts (spawn + metadata, exits).
pub fn schedule_publish(d: &Arc<Daemon>, key: &str) {
    if key.is_empty() || key.starts_with("repo:") || crate::m4::panel::is_login_owner(key) {
        return;
    }
    if !d.m3.panel.terms.lock().pending.insert(key.to_owned()) {
        return;
    }
    let d = d.clone();
    let key = key.to_owned();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        d.m3.panel.terms.lock().pending.remove(&key);
        publish(&d, &key);
    });
}

// ---- observer -----------------------------------------------------------------

struct Observer {
    d: Weak<Daemon>,
    rt: tokio::runtime::Handle,
    /// M4 panel (L8): PTYs of the agent login, which no observer sees.
    hidden: std::sync::Mutex<HashSet<String>>,
}

impl Observer {
    fn with<F: FnOnce(Arc<Daemon>) + Send + 'static>(&self, f: F) {
        if let Some(d) = self.d.upgrade() {
            // Callbacks come from PTY threads; hop onto the runtime.
            let _guard = self.rt.enter();
            f(d);
        }
    }

    fn is_hidden(&self, pty_id: &str) -> bool {
        self.hidden
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(pty_id)
    }
}

impl PtyObserver for Observer {
    fn spawned(&self, pty_id: &str, workspace_id: &str) {
        if crate::m4::panel::is_login_owner(workspace_id) {
            self.hidden
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(pty_id.to_owned());
            tracing::debug!("agent-login PTY {pty_id} is hidden from clients");
            return;
        }
        let key = workspace_id.to_owned();
        self.with(move |d| schedule_publish(&d, &key));
    }

    fn output(&self, pty_id: &str, bytes: &[u8]) {
        if self.is_hidden(pty_id) {
            return;
        }
        let Some(d) = self.d.upgrade() else { return };
        let (found, shell_changed) = {
            let mut g = d.m3.panel.terms.lock();
            let live = g.live.entry(pty_id.to_owned()).or_default();
            let found = live.scanner.push(bytes);
            // Shell integration marks (OSC 133).
            let marks = live.marks.push(bytes);
            let shell_changed = !marks.is_empty() && live.shell.apply(&marks);
            (
                !found.is_empty() && merge_newest(&mut live.urls, &found),
                shell_changed,
            )
        };
        if found || shell_changed {
            let id = pty_id.to_owned();
            let _guard = self.rt.enter();
            if found {
                url_found(&d, &id);
            } else if let Ok(info) = d.ptys.info(&id) {
                schedule_publish(&d, &info.workspace_id);
            }
        }
    }

    fn exited(&self, pty_id: &str, workspace_id: &str, _code: i32) {
        if self.is_hidden(pty_id) {
            return;
        }
        let Some(d) = self.d.upgrade() else { return };
        let found = {
            let mut g = d.m3.panel.terms.lock();
            match g.live.get_mut(pty_id) {
                Some(live) => {
                    let found = live.scanner.finish();
                    !found.is_empty() && merge_newest(&mut live.urls, &found)
                }
                None => false,
            }
        };
        let id = pty_id.to_owned();
        let key = workspace_id.to_owned();
        let _guard = self.rt.enter();
        if found {
            url_found(&d, &id);
        }
        schedule_publish(&d, &key);
    }

    fn removed(&self, pty_id: &str, workspace_id: &str) {
        if self
            .hidden
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(pty_id)
        {
            return;
        }
        let id = pty_id.to_owned();
        let key = workspace_id.to_owned();
        self.with(move |d| {
            d.m3.panel.terms.forget(&id);
            schedule_publish(&d, &key);
        });
    }
}

/// A new URL in a PTY's output: the PTY list, and the run's URLs.
fn url_found(d: &Arc<Daemon>, pty_id: &str) {
    let Ok(info) = d.ptys.info(pty_id) else {
        return;
    };
    schedule_publish(d, &info.workspace_id);
    let urls = d.m3.panel.terms.urls(pty_id);
    if d.m3
        .panel
        .runs
        .update_urls(&info.workspace_id, pty_id, urls)
    {
        let d = d.clone();
        let wid = info.workspace_id.clone();
        tokio::spawn(async move { super::publish_workspace(&d, &wid).await });
    }
}

/// Installs the observer and loads restore snapshots.
pub fn start(d: &Arc<Daemon>) {
    d.ptys.set_observer(Some(Arc::new(Observer {
        d: Arc::downgrade(d),
        rt: tokio::runtime::Handle::current(),
        hidden: Default::default(),
    })));
    let dir = snapshot_dir(d);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut g = d.m3.panel.terms.lock();
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("snap") {
            continue;
        }
        match std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Restored>(&b).ok())
        {
            Some(r) if !keeps_snapshot(r.info.kind) || crate::m4::panel::is_login_owner(&r.key) => {
                let _ = std::fs::remove_file(&path);
            }
            Some(mut r) => {
                r.info.restored = true;
                r.info.running = false;
                r.info.ports.clear();
                r.info.apps.clear();
                r.info.program = None;
                r.info.shell_state = None;
                g.restored.insert(r.info.pty_id.clone(), r);
            }
            None => {
                tracing::warn!("unreadable terminal snapshot {}", path.display());
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    drop(g);
    prune_restored(d);
}

// ---- restore snapshots ------------------------------------------------------------

pub fn snapshot_dir(d: &Daemon) -> PathBuf {
    d.paths.data_dir.join("pty")
}

fn snapshot_path(d: &Daemon, pty_id: &str) -> PathBuf {
    snapshot_dir(d).join(format!("{pty_id}.snap"))
}

/// Keeps at most `max` bytes of a snapshot, dropping whole history rows from
/// the front (each row ends with an attribute reset and CRLF).
pub fn cap_snapshot(snapshot: &[u8], max: usize) -> &[u8] {
    if snapshot.len() <= max {
        return snapshot;
    }
    let marker = b"\x1b[m\r\n";
    let mut start = snapshot.len() - max;
    while start < snapshot.len() {
        if snapshot[start..].starts_with(marker) {
            return &snapshot[start + marker.len()..];
        }
        start += 1;
    }
    snapshot
}

/// Keeps the newest [`MAX_RESTORED_PER_OWNER`] restored terminals of each
/// owner and deletes the rest with their snapshots.
fn prune_restored(d: &Daemon) {
    let mut g = d.m3.panel.terms.lock();
    let mut by_key: HashMap<String, Vec<(i64, String)>> = HashMap::new();
    for r in g.restored.values() {
        by_key
            .entry(r.key.clone())
            .or_default()
            .push((r.info.started_at, r.info.pty_id.clone()));
    }
    for (_, mut v) in by_key {
        if v.len() <= MAX_RESTORED_PER_OWNER {
            continue;
        }
        v.sort();
        let drop_n = v.len() - MAX_RESTORED_PER_OWNER;
        for (_, id) in v.into_iter().take(drop_n) {
            g.restored.remove(&id);
            let _ = std::fs::remove_file(snapshot_path(d, &id));
        }
    }
}

/// Saves the mirror of each shell and big terminal to
/// `<dataDir>/pty/<id>.snap` (graceful shutdown). Setup, action and archive
/// PTYs are not kept. An owner whose live terminals are saved drops its
/// older restored copies, so restarts don't pile them up.
pub async fn save_snapshots(d: &Arc<Daemon>) {
    let max = d
        .settings()
        .await
        .map(|s| s.m3.terminal_scrollback_bytes)
        .unwrap_or(4 * 1024 * 1024)
        .max(64 * 1024) as usize;
    let dir = snapshot_dir(d);
    let infos = d.ptys.list_all();
    if infos.is_empty() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("terminal snapshots: {e}");
        return;
    }
    let mut saved_keys: HashSet<String> = HashSet::new();
    for info in infos {
        // M4 panel (L8): the agent-login PTY is never restored.
        if crate::m4::panel::is_login_owner(&info.workspace_id) {
            continue;
        }
        let key = info.workspace_id.clone();
        let (cols, rows) = (info.cols, info.rows);
        let pty_id = info.pty_id.clone();
        let mut wire = to_wire(d, info);
        if !keeps_snapshot(wire.kind) {
            continue;
        }
        let Ok(snapshot) = d.ptys.snapshot(&pty_id) else {
            continue;
        };
        if saved_keys.insert(key.clone()) {
            // The previous generation's restored copies are superseded.
            let old: Vec<String> =
                d.m3.panel
                    .terms
                    .restored_of(&key)
                    .into_iter()
                    .map(|r| r.info.pty_id)
                    .collect();
            for id in old {
                d.m3.panel.terms.lock().restored.remove(&id);
                let _ = std::fs::remove_file(snapshot_path(d, &id));
            }
        }
        wire.restored = true;
        wire.running = false;
        wire.ports.clear();
        wire.apps.clear();
        wire.program = None;
        wire.shell_state = None;
        if wire.ended_at.is_none() {
            wire.ended_at = Some(crate::now_ms());
        }
        let r = Restored {
            key,
            cols,
            rows,
            snapshot_b64: B64.encode(cap_snapshot(&snapshot, max)),
            info: wire,
        };
        let path = snapshot_path(d, &r.info.pty_id);
        match serde_json::to_vec(&r) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(&path, bytes) {
                    tracing::warn!("terminal snapshot {}: {e}", path.display());
                }
            }
            Err(e) => tracing::warn!("terminal snapshot: {e}"),
        }
    }
}

/// Forgets a restored terminal and deletes its snapshot (`pty.close`).
/// False when `pty_id` is not a restored terminal.
pub fn close_restored(d: &Arc<Daemon>, pty_id: &str) -> bool {
    let removed = d.m3.panel.terms.lock().restored.remove(pty_id);
    match removed {
        Some(r) => {
            let _ = std::fs::remove_file(snapshot_path(d, pty_id));
            schedule_publish(d, &r.key);
            true
        }
        None => false,
    }
}

/// Deletes the restored terminals of an owner (its workspace went away).
pub fn drop_restored(d: &Arc<Daemon>, key: &str) {
    let ids: Vec<String> =
        d.m3.panel
            .terms
            .restored_of(key)
            .into_iter()
            .map(|r| r.info.pty_id)
            .collect();
    for id in ids {
        close_restored(d, &id);
    }
}

// ---- pty.output / clearScrollback / GetTerminalOutput -----------------------------

fn text_of_restored(r: &Restored, lines: usize) -> (String, usize) {
    let mut m = mx_pty::Mirror::new(r.cols.max(1), r.rows.max(1), 100_000);
    if let Ok(bytes) = B64.decode(r.snapshot_b64.as_bytes()) {
        m.process(&bytes);
    }
    let total = m.line_count();
    (m.tail_text(lines), total)
}

/// `pty.output`.
pub async fn output(d: &Arc<Daemon>, p: PtyOutputParams) -> ApiResult<PtyOutputResult> {
    crate::m4::panel::hide_login_pty(d, &p.pty_id)?;
    let max = p
        .max_lines
        .unwrap_or(DEFAULT_OUTPUT_LINES)
        .clamp(1, MAX_OUTPUT_LINES) as usize;
    let (text, total) = match d.m3.panel.terms.restored(&p.pty_id) {
        Some(r) => text_of_restored(&r, max),
        None => d.ptys.output_text(&p.pty_id, max)?,
    };
    let lines = if text.is_empty() {
        0
    } else {
        text.lines().count()
    };
    Ok(PtyOutputResult {
        text,
        lines: lines as u32,
        truncated: total > max,
    })
}

/// `pty.clearScrollback`.
pub fn clear_scrollback(d: &Daemon, pty_id: &str) -> ApiResult<()> {
    crate::m4::panel::hide_login_pty(d, pty_id)?;
    if d.m3.panel.terms.restored(pty_id).is_some() {
        return Err(ApiError::invalid_state(
            "a restored terminal is read-only; close it instead",
        ));
    }
    d.ptys.clear_scrollback(pty_id)?;
    Ok(())
}

/// The text of a workspace terminal picked by `source` (§4.6).
pub fn source_output(
    d: &Daemon,
    ws_id: &str,
    source: TerminalSource,
    max_lines: usize,
) -> ApiResult<String> {
    let ptys = list(d, ws_id);
    let pick = match source {
        TerminalSource::Run => {
            let run_pty = d.m3.panel.runs.get(ws_id).and_then(|r| r.pty_id);
            run_pty
                .and_then(|id| ptys.iter().find(|p| p.pty_id == id))
                .or_else(|| {
                    ptys.iter()
                        .rev()
                        .find(|p| matches!(p.kind, PtyKind::Run | PtyKind::Action))
                })
        }
        TerminalSource::Setup => ptys.iter().rev().find(|p| p.kind == PtyKind::Setup),
        TerminalSource::Terminal(n) => ptys
            .iter()
            .find(|p| p.kind == PtyKind::Shell && p.index == Some(n)),
    };
    let Some(p) = pick else {
        return Err(ApiError::not_found(match source {
            TerminalSource::Run => "nothing has run in this workspace".to_owned(),
            TerminalSource::Setup => "this workspace has no setup output".to_owned(),
            TerminalSource::Terminal(n) => format!("Terminal {n} is not open"),
        }));
    };
    let max = max_lines.clamp(1, MAX_OUTPUT_LINES as usize);
    let text = match d.m3.panel.terms.restored(&p.pty_id) {
        Some(r) => text_of_restored(&r, max).0,
        None => d.ptys.output_text(&p.pty_id, max)?.0,
    };
    Ok(text)
}

/// The foreground program of a running PTY: the name of its terminal's
/// foreground process group leader, or `None` while the shell itself is in
/// the foreground.
pub fn foreground_program(d: &Daemon, info: &mx_pty::PtyInfo) -> Option<String> {
    if !info.running {
        return None;
    }
    let pgrp = d.ptys.foreground_pgrp(&info.pty_id).ok().flatten()?;
    if pgrp <= 0 || (pgrp == info.pid && info.command.is_none()) {
        return None;
    }
    libproc::libproc::proc_pid::name(pgrp)
        .ok()
        .filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_snapshots_at_row_boundaries() {
        let snap = b"\x1b[mrow1\x1b[m\r\nrow2\x1b[m\r\nrow3\x1b[m\r\nscreen".to_vec();
        assert_eq!(cap_snapshot(&snap, 1000), &snap[..]);
        let capped = cap_snapshot(&snap, 20);
        assert!(capped.len() <= 20, "{}", String::from_utf8_lossy(capped));
        assert!(capped.ends_with(b"screen"));
        assert!(!String::from_utf8_lossy(capped).contains("row1"));
    }

    #[test]
    fn repo_keys() {
        assert_eq!(repo_key("abc"), "repo:abc");
    }
}
