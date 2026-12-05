//! Setup control (feature `setupControl`; protocols §5.4.1): the tracked
//! setup run (`Workspace.setup`), `workspace.setupRun/setupStop/setupLog`,
//! and the restart rule (a `running` run found at start is `interrupted`).
//!
//! A setup failure never fails the workspace: it stays `ready` with
//! `setup.state = "failed"`, a toast offers the log, and a pending task is
//! still sent.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mx_proto::m3::lifecycle::{
    ScriptLogKind, SetupRun, SetupRunState, WorkspaceSetupLogParams, WorkspaceSetupLogResult,
};
use mx_proto::m3::shared::{ToastAction, ToastLevel};
use mx_proto::{ErrorReason, Repo, Workspace, WorkspaceState};
use mx_store::{Queries, WorkspacePatch};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// SIGTERM → SIGKILL grace of `workspace.setupStop`.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// How long `workspace.setupRun` waits for another operation on the
/// workspace (a create sending its task right after `ready`).
const CLAIM_WAIT: Duration = Duration::from_secs(10);
/// Largest log tail `workspace.setupLog` returns.
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// A setup run in progress.
#[derive(Debug, Clone)]
pub struct Running {
    pub run_id: String,
    pub pty_id: Option<String>,
    pub cancelled: bool,
}

/// The deep link that opens a workspace's script log.
pub fn log_link(ws_id: &str, which: &str) -> String {
    format!("multiplex://workspace/{ws_id}/setup-log?which={which}")
}

async fn record(d: &Daemon, id: &str, run: SetupRun) -> ApiResult<Workspace> {
    let id = id.to_owned();
    let ws = d
        .store
        .write_async(move |w| {
            w.update_workspace(
                &id,
                WorkspacePatch {
                    setup: Some(Some(run)),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(ws)
}

/// Claims the single setup slot of a workspace. `INVALID_STATE` `running`
/// when a run is in progress.
fn claim(d: &Daemon, ws_id: &str, run_id: &str) -> ApiResult<()> {
    let mut m =
        d.m3.lifecycle
            .setups
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    if m.contains_key(ws_id) {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "running",
            "the setup script is already running",
        ));
    }
    m.insert(
        ws_id.to_owned(),
        Running {
            run_id: run_id.to_owned(),
            pty_id: None,
            cancelled: false,
        },
    );
    Ok(())
}

fn release(d: &Daemon, ws_id: &str) -> Option<Running> {
    d.m3.lifecycle
        .setups
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(ws_id)
}

/// Whether a setup run is in progress for the workspace.
pub fn is_running(d: &Daemon, ws_id: &str) -> bool {
    d.m3.lifecycle
        .setups
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(ws_id)
}

/// Asks a create (or restore) in progress to stop early because an archive
/// is waiting for it: a setup run that hasn't started is skipped, a running
/// one is stopped like `workspace.setupStop` (SIGTERM, SIGKILL after 5 s),
/// and the pending task isn't sent (it stays in the lifecycle record, so a
/// restore sends it). Returns whether a running setup was stopped.
pub fn interrupt_create(d: &Arc<Daemon>, ws_id: &str) -> bool {
    // Marked before the setup slot is looked at: a run that claims the slot
    // after this sees the mark in `start_tracked`; one that claimed it
    // before is stopped here.
    *d.m3
        .lifecycle
        .interrupted_creates
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(ws_id.to_owned())
        .or_default() += 1;
    stop_running(d, ws_id)
}

/// Whether an archive asked this workspace's create to stop early.
pub fn create_interrupted(d: &Daemon, ws_id: &str) -> bool {
    d.m3.lifecycle
        .interrupted_creates
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(ws_id)
}

/// Takes back one archive's [`interrupt_create`] mark: the archive now
/// holds the workspace, or it gave up waiting (then, with no other archive
/// waiting, the create goes on as if never interrupted and sends its task).
pub fn clear_interrupt(d: &Daemon, ws_id: &str) {
    let mut m =
        d.m3.lifecycle
            .interrupted_creates
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    if let Some(n) = m.get_mut(ws_id) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            m.remove(ws_id);
        }
    }
}

/// Forgets every [`interrupt_create`] mark of a workspace (its create
/// ended: a later retry runs setup normally).
pub fn end_interrupts(d: &Daemon, ws_id: &str) {
    d.m3.lifecycle
        .interrupted_creates
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(ws_id);
}

/// Whether the workspace's last setup run was skipped before it started
/// (an archive interrupted the create): it has no process and is
/// `cancelled`.
pub fn skipped_by_interrupt(ws: &Workspace) -> bool {
    ws.setup
        .as_ref()
        .is_some_and(|r| r.state == SetupRunState::Cancelled && r.pty_id.is_none())
}

/// Stops a running setup run (like `workspace.setupStop`) and waits up to
/// `wait` for it to end. True when no run is left. A run started by
/// `workspace.setupRun` holds no workspace claim, so an archive must wait
/// here before it touches the worktree.
pub async fn stop_and_wait(d: &Arc<Daemon>, ws_id: &str, wait: Duration) -> bool {
    if !stop_running(d, ws_id) {
        return true;
    }
    let deadline = tokio::time::Instant::now() + wait;
    while is_running(d, ws_id) {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    true
}

/// Marks the running setup run cancelled and stops its process (SIGTERM to
/// the group, SIGKILL after [`STOP_GRACE`]). A run still starting has no
/// process yet; `start_tracked` stops it as soon as it has one. False when
/// no run is in progress.
fn stop_running(d: &Arc<Daemon>, ws_id: &str) -> bool {
    let pty = {
        let mut m =
            d.m3.lifecycle
                .setups
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        match m.get_mut(ws_id) {
            Some(r) => {
                r.cancelled = true;
                r.pty_id.clone()
            }
            None => return false,
        }
    };
    if let Some(pty) = pty {
        let d2 = d.clone();
        tokio::spawn(async move {
            if let Err(e) = d2.ptys.close_with_grace(&pty, STOP_GRACE).await {
                tracing::debug!("setup stop: {e}");
            }
        });
    }
    true
}

/// A setup run that started.
pub struct Started {
    ws: Workspace,
    run: SetupRun,
    script: mx_pty::ScriptRun,
}

impl Started {
    pub fn run(&self) -> &SetupRun {
        &self.run
    }
}

/// Starts the repo's setup script for `ws` (single-flight) and records the
/// run as `running`. Without a script it records `none` and returns `None`.
pub async fn start_tracked(
    d: &Arc<Daemon>,
    ws: &Workspace,
    repo: &Repo,
) -> ApiResult<Option<Started>> {
    // M4: a project workspace runs every member's script in one run.
    let script = if ws.project_id.is_some() {
        use crate::m4::lifecycle::project_ws::{ScriptKind, compose_script};
        compose_script(d, ws, ScriptKind::Setup)
            .await?
            .unwrap_or_default()
    } else {
        repo.settings.setup_script.trim().to_owned()
    };
    if script.is_empty() {
        record(d, &ws.id, SetupRun::default()).await?;
        return Ok(None);
    }
    let run_id = crate::new_id();
    claim(d, &ws.id, &run_id)?;
    if create_interrupted(d, &ws.id) {
        // An archive is waiting: don't start the script at all.
        release(d, &ws.id);
        let now = crate::now_ms();
        record(
            d,
            &ws.id,
            SetupRun {
                state: SetupRunState::Cancelled,
                run_id: Some(run_id),
                started_at: Some(now),
                ended_at: Some(now),
                ..Default::default()
            },
        )
        .await?;
        return Ok(None);
    }
    let started = match crate::workspace::start_script(d, ws, repo, "setup", &script, "Setup").await
    {
        Ok(s) => s,
        Err(e) => {
            release(d, &ws.id);
            return Err(e);
        }
    };
    // A stop that came while the script was starting had no process to
    // signal: honour it now.
    let stop_now =
        d.m3.lifecycle
            .setups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&ws.id)
            .is_some_and(|r| {
                r.pty_id = Some(started.pty_id.clone());
                r.cancelled
            });
    if stop_now {
        let (d2, pty) = (d.clone(), started.pty_id.clone());
        tokio::spawn(async move {
            if let Err(e) = d2.ptys.close_with_grace(&pty, STOP_GRACE).await {
                tracing::debug!("setup stop: {e}");
            }
        });
    }
    let run = SetupRun {
        state: SetupRunState::Running,
        run_id: Some(run_id),
        pty_id: Some(started.pty_id.clone()),
        started_at: Some(crate::now_ms()),
        ended_at: None,
        exit_code: None,
        log_path: relative_log(Path::new(&ws.path), &started.log_path),
    };
    if let Err(e) = record(d, &ws.id, run.clone()).await {
        tracing::warn!(workspace = %ws.id, "setup run not recorded: {}", e.message());
    }
    Ok(Some(Started {
        ws: ws.clone(),
        run,
        script: started,
    }))
}

/// Waits for a started run and records how it ended. A failure sends a
/// toast with "View logs"; it is never an error.
pub async fn finish_tracked(d: &Arc<Daemon>, s: Started) -> SetupRun {
    let Started { ws, run, script } = s;
    let outcome = script.wait().await;
    let cancelled = release(d, &ws.id).is_some_and(|r| r.cancelled);
    let state = if cancelled {
        SetupRunState::Cancelled
    } else if outcome.code == 0 {
        SetupRunState::Succeeded
    } else {
        SetupRunState::Failed
    };
    let run = SetupRun {
        state,
        ended_at: Some(crate::now_ms()),
        exit_code: Some(outcome.code),
        ..run
    };
    // The workspace may have been deleted meanwhile.
    let _ = record(d, &ws.id, run.clone()).await;
    if state == SetupRunState::Failed {
        tracing::warn!(workspace = %ws.id, "setup script exited with {}", outcome.code);
        let mut t = crate::m3::toast::toast(
            ToastLevel::Warning,
            format!("Setup script failed in {}", ws.title),
            Some(format!(
                "It exited with code {}. The workspace is ready; fix the script or ask the agent to.",
                outcome.code
            )),
        );
        t.workspace_id = Some(ws.id.clone());
        t.action = Some(ToastAction {
            label: "View logs".to_owned(),
            url: log_link(&ws.id, "setup"),
        });
        crate::m3::toast::send(d, t);
    }
    run
}

/// Runs the setup script and waits for it ([`start_tracked`] +
/// [`finish_tracked`]).
pub async fn run_tracked(d: &Arc<Daemon>, ws: &Workspace, repo: &Repo) -> ApiResult<SetupRun> {
    match start_tracked(d, ws, repo).await? {
        Some(s) => Ok(finish_tracked(d, s).await),
        None => Ok(SetupRun::default()),
    }
}

fn relative_log(worktree: &Path, log: &Path) -> Option<String> {
    log.strip_prefix(worktree)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| Some(log.to_string_lossy().into_owned()))
}

/// `workspace.setupRun`: starts the setup script again (single-flight) and
/// returns the running run.
pub async fn setup_run(d: &Arc<Daemon>, id: &str) -> ApiResult<SetupRun> {
    let wid = id.to_owned();
    let before = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    if before.state != WorkspaceState::Ready {
        return Err(ApiError::invalid_state(format!(
            "workspace is {:?}; setup runs in ready workspaces",
            before.state
        )));
    }
    // Held while the run starts: an archive, restore or root move in
    // progress refuses it, and one that starts later sees the run (and
    // stops it) once this lets go.
    let _claim = d.claim_workspace_wait(id, CLAIM_WAIT).await.map_err(|_| {
        ApiError::kinded(
            ErrorReason::InvalidState,
            "busy",
            "another operation is running on this workspace; try again when it's done",
        )
    })?;
    let wid = id.to_owned();
    let (ws, repo) = d
        .store
        .read_async(move |r| {
            let ws = r.get_workspace(&wid)?;
            let repo = r.get_repo(&ws.repo_id)?;
            Ok((ws, repo))
        })
        .await?;
    if ws.state != WorkspaceState::Ready {
        return Err(ApiError::invalid_state(format!(
            "workspace is {:?}; setup runs in ready workspaces",
            ws.state
        )));
    }
    let has_script = if ws.project_id.is_some() {
        use crate::m4::lifecycle::project_ws::{ScriptKind, has_script};
        has_script(d, &ws, ScriptKind::Setup).await
    } else {
        !repo.settings.setup_script.trim().is_empty()
    };
    if !has_script {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "noScript",
            "this repository has no setup script",
        ));
    }
    if is_running(d, id) {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "running",
            "the setup script is already running",
        ));
    }
    let started = start_tracked(d, &ws, &repo).await?.ok_or_else(|| {
        ApiError::kinded(ErrorReason::InvalidState, "noScript", "no setup script")
    })?;
    let run = started.run().clone();
    let d2 = d.clone();
    tokio::spawn(async move {
        finish_tracked(&d2, started).await;
    });
    Ok(run)
}

/// `workspace.setupStop`: SIGTERM to the script's process group, SIGKILL
/// after 5 s; the run ends `cancelled`.
pub async fn setup_stop(d: &Arc<Daemon>, id: &str) -> ApiResult<()> {
    let wid = id.to_owned();
    d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    if !stop_running(d, id) {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "notRunning",
            "the setup script is not running",
        ));
    }
    Ok(())
}

/// `workspace.setupLog`: the tail of a setup (or archive) log.
pub async fn setup_log(
    d: &Arc<Daemon>,
    p: WorkspaceSetupLogParams,
) -> ApiResult<WorkspaceSetupLogResult> {
    let wid = p.id.clone();
    let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    let which = p.which.unwrap_or(ScriptLogKind::Setup);
    let prefix = match which {
        ScriptLogKind::Setup => "setup",
        ScriptLogKind::Archive => "archive",
    };
    let worktree = PathBuf::from(&ws.path);
    let scratch_tmp = worktree.join(".multiplex").join("tmp");
    let archived_tmp = crate::workspace::archived_scratch_dir(d, &ws.id).join("tmp");
    let recorded = match (which, &ws.setup) {
        (ScriptLogKind::Setup, Some(run))
            if p.run_id.is_none() || p.run_id.as_deref() == run.run_id.as_deref() =>
        {
            run.log_path.as_ref().map(|l| {
                let lp = Path::new(l);
                if lp.is_absolute() {
                    lp.to_path_buf()
                } else {
                    worktree.join(lp)
                }
            })
        }
        _ => None,
    };
    let path = recorded
        .filter(|p| p.is_file())
        .or_else(|| newest_log(&scratch_tmp, prefix))
        .or_else(|| newest_log(&archived_tmp, prefix))
        .ok_or_else(|| ApiError::not_found("No logs were recorded, or they have expired."))?;
    let (text, truncated) = crate::error::blocking({
        let path = path.clone();
        move || read_tail(&path, MAX_LOG_BYTES).map_err(ApiError::from)
    })
    .await?;
    Ok(WorkspaceSetupLogResult {
        text,
        truncated,
        path: Some(
            path.strip_prefix(&worktree)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| path.to_string_lossy().into_owned()),
        ),
    })
}

/// The newest `<prefix>-*.log` in `dir`.
pub fn newest_log(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.starts_with(&format!("{prefix}-")) && name.ends_with(".log")) {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        let t = m.modified().unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
            best = Some((t, e.path()));
        }
    }
    best.map(|(_, p)| p)
}

/// The last `max` bytes of a file (lossy UTF-8, starting at a line).
pub fn read_tail(path: &Path, max: u64) -> std::io::Result<(String, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let truncated = len > max;
    if truncated {
        f.seek(SeekFrom::Start(len - max))?;
    }
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf)?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated && let Some(i) = text.find('\n') {
        text.drain(..=i);
    }
    Ok((text, truncated))
}

/// At daemon start: runs recorded as `running` become `interrupted`, and a
/// workspace that `recover` failed in the setup phase without a pending
/// task is ready again (setup never blocks a workspace).
pub async fn recover(d: &Arc<Daemon>) {
    let recs = match d.store.read_async(|r| r.list_workspace_records(None)).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("setup recovery: {e}");
            return;
        }
    };
    let now = crate::now_ms();
    let mut changed = false;
    for rec in recs {
        let ws = rec.workspace;
        let mut patch = WorkspacePatch::default();
        if let Some(run) = &ws.setup
            && run.state == SetupRunState::Running
        {
            patch.setup = Some(Some(SetupRun {
                state: SetupRunState::Interrupted,
                ended_at: Some(now),
                ..run.clone()
            }));
        }
        let lc = crate::workspace::Lifecycle::parse(rec.lifecycle_step.as_deref());
        if ws.state == WorkspaceState::Failed
            && ws
                .failure
                .as_ref()
                .is_some_and(|f| f.phase == "setup" && f.code == "INTERNAL")
            && lc.task.is_none()
            && lc.attachments.is_empty()
        {
            patch.state = Some(WorkspaceState::Ready);
            patch.failure = Some(None);
            patch.lifecycle_step = Some(Some(lc.with_step(crate::workspace::step::READY).encode()));
            if patch.setup.is_none()
                && let Some(run) = &ws.setup
            {
                patch.setup = Some(Some(SetupRun {
                    state: SetupRunState::Interrupted,
                    ended_at: run.ended_at.or(Some(now)),
                    ..run.clone()
                }));
            }
        }
        if patch.setup.is_none() && patch.state.is_none() {
            continue;
        }
        let id = ws.id.clone();
        if let Err(e) = d
            .store
            .write_async(move |w| w.update_workspace(&id, patch))
            .await
        {
            tracing::warn!(workspace = %ws.id, "setup recovery: {e}");
        } else {
            changed = true;
        }
    }
    if changed {
        d.state_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_starts_at_a_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("setup-1.log");
        std::fs::write(&p, "first line\nsecond line\nthird\n").unwrap();
        let (t, trunc) = read_tail(&p, 1000).unwrap();
        assert!(!trunc);
        assert_eq!(t, "first line\nsecond line\nthird\n");
        let (t, trunc) = read_tail(&p, 15).unwrap();
        assert!(trunc);
        assert_eq!(t, "third\n");
    }

    #[test]
    fn newest_log_picks_by_prefix() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("setup-1.log"), "a").unwrap();
        std::fs::write(dir.path().join("archive-2.log"), "b").unwrap();
        assert_eq!(
            newest_log(dir.path(), "setup")
                .unwrap()
                .file_name()
                .unwrap(),
            "setup-1.log"
        );
        assert!(newest_log(dir.path(), "run").is_none());
    }
}
