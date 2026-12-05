//! The PTY manager: the daemon-facing API.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{broadcast, watch};

use crate::error::{PtyError, Result};
use crate::observer::{ObserverSlot, PtyObserver};
use crate::pty::{PtyInner, Registry, lock};
use crate::script::{ScriptOptions, ScriptRun};
use crate::types::{Attachment, PtyConfig, PtyEvent, PtyInfo, SpawnOptions};

/// Owns every PTY of the daemon. Cheap to clone; all clones share state.
///
/// Every method is synchronous and fast (no blocking I/O) except the `async`
/// ones, which only wait for process exit. No tokio runtime is required to
/// call the synchronous methods; the async ones work on any executor.
#[derive(Clone)]
pub struct PtyManager {
    shared: Arc<Shared>,
}

struct Shared {
    config: PtyConfig,
    ptys: Arc<Registry>,
    observer: ObserverSlot,
}

impl Drop for Shared {
    fn drop(&mut self) {
        // Last handle gone: wind everything down (SIGHUP/SIGTERM, then
        // SIGKILL after the grace period, on background threads).
        let ptys: Vec<_> = lock(&self.ptys).values().cloned().collect();
        for pty in ptys {
            pty.begin_close(self.config.kill_grace);
        }
    }
}

impl std::fmt::Debug for PtyManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyManager")
            .field("ptys", &lock(&self.shared.ptys).len())
            .finish()
    }
}

impl Default for PtyManager {
    fn default() -> Self {
        PtyManager::new(PtyConfig::default())
    }
}

impl PtyManager {
    pub fn new(config: PtyConfig) -> Self {
        PtyManager {
            shared: Arc::new(Shared {
                config,
                ptys: Arc::new(Mutex::new(HashMap::new())),
                observer: ObserverSlot::default(),
            }),
        }
    }

    pub fn config(&self) -> &PtyConfig {
        &self.shared.config
    }

    /// Installs (or with `None` removes) the observer of every PTY, current
    /// and future.
    pub fn set_observer(&self, observer: Option<Arc<dyn PtyObserver>>) {
        self.shared.observer.set(observer);
    }

    fn get(&self, id: &str) -> Result<Arc<PtyInner>> {
        lock(&self.shared.ptys)
            .get(id)
            .cloned()
            .ok_or_else(|| PtyError::NotFound(id.to_string()))
    }

    /// Starts a PTY and returns its id (a UUIDv7). Output produced before the
    /// first [`attach`](Self::attach) is kept in the mirror, so nothing is
    /// lost for the first viewer.
    pub fn spawn(&self, opts: SpawnOptions) -> Result<String> {
        let inner = PtyInner::spawn(
            &self.shared.config,
            opts,
            Arc::downgrade(&self.shared.ptys),
            self.shared.observer.clone(),
        )?;
        let id = inner.id.clone();
        let workspace_id = inner.workspace_id.clone();
        lock(&self.shared.ptys).insert(id.clone(), inner);
        if let Some(observer) = self.shared.observer.get() {
            observer.spawned(&id, &workspace_id);
        }
        Ok(id)
    }

    /// Starts `script` with `zsh -l -c` in a PTY, logging all output to
    /// `opts.log_path`. Returns at once; await [`ScriptRun::wait`] for the
    /// exit status. The PTY stays listed (viewable) until closed.
    pub fn run_script(&self, opts: ScriptOptions) -> Result<ScriptRun> {
        let log_path = opts.log_path.clone();
        let pty_id = self.spawn(opts.into_spawn_options())?;
        let exit = self.exit_watch(&pty_id)?;
        Ok(ScriptRun::new(pty_id, log_path, exit))
    }

    /// Snapshot plus a live event stream continuing exactly after it
    /// (`pty.open` / `pty.attach`). Resets the PTY's unacked byte count,
    /// since the new viewer starts from the snapshot.
    pub fn attach(&self, id: &str) -> Result<Attachment> {
        Ok(self.get(id)?.attach())
    }

    /// Live events without a snapshot. Returns the seq of the last chunk
    /// already delivered; the stream starts after it.
    pub fn subscribe(&self, id: &str) -> Result<(u64, broadcast::Receiver<PtyEvent>)> {
        Ok(self.get(id)?.subscribe())
    }

    /// Rehydrate bytes for the current state, without subscribing.
    pub fn snapshot(&self, id: &str) -> Result<Vec<u8>> {
        Ok(self.get(id)?.snapshot())
    }

    /// Queues input for the PTY (`pty.write`). Never blocks.
    pub fn write(&self, id: &str, data: impl Into<Vec<u8>>) -> Result<()> {
        self.get(id)?.write(data.into())
    }

    /// Resizes the PTY and its mirror (`pty.resize`). The program gets
    /// SIGWINCH.
    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<()> {
        self.get(id)?.resize(cols, rows)
    }

    /// Acknowledges `bytes` of delivered output (`pty.ack`). Reading resumes
    /// once fewer than `max_unacked` bytes are outstanding.
    pub fn ack(&self, id: &str, bytes: u64) -> Result<()> {
        self.get(id)?.ack(bytes);
        Ok(())
    }

    /// Forgets all outstanding bytes, e.g. when a viewer goes away while
    /// others stay. Not needed when the last receiver is dropped: with no
    /// receiver left the count is forgotten and reading resumes by itself
    /// (within about 250 ms). Output nobody subscribes to never counts.
    pub fn reset_unacked(&self, id: &str) -> Result<()> {
        self.get(id)?.reset_unacked();
        Ok(())
    }

    pub fn info(&self, id: &str) -> Result<PtyInfo> {
        Ok(self.get(id)?.info())
    }

    /// PTYs of a workspace, oldest first (`pty.list`).
    pub fn list(&self, workspace_id: &str) -> Vec<PtyInfo> {
        let ptys: Vec<_> = lock(&self.shared.ptys)
            .values()
            .filter(|p| p.workspace_id == workspace_id)
            .cloned()
            .collect();
        sorted_infos(ptys)
    }

    /// Every PTY, oldest first.
    pub fn list_all(&self) -> Vec<PtyInfo> {
        let ptys: Vec<_> = lock(&self.shared.ptys).values().cloned().collect();
        sorted_infos(ptys)
    }

    /// Plain text of the visible screen (for agents).
    pub fn screen_text(&self, id: &str) -> Result<String> {
        Ok(self.get(id)?.screen_text())
    }

    /// Plain text of the last `lines` lines, scrollback included.
    pub fn tail_text(&self, id: &str, lines: usize) -> Result<String> {
        Ok(self.get(id)?.tail_text(lines))
    }

    /// The last `lines` logical lines (scrollback + screen) as plain text,
    /// and how many lines the mirror holds in all (`pty.output`).
    pub fn output_text(&self, id: &str, lines: usize) -> Result<(String, usize)> {
        Ok(self.get(id)?.output_text(lines))
    }

    /// Forgets the mirror's scrollback; later snapshots start at the screen
    /// (`pty.clearScrollback`).
    pub fn clear_scrollback(&self, id: &str) -> Result<()> {
        self.get(id)?.clear_scrollback();
        Ok(())
    }

    /// The terminal's foreground process group (`tcgetpgrp`); `None` once
    /// the PTY exited.
    pub fn foreground_pgrp(&self, id: &str) -> Result<Option<i32>> {
        Ok(self.get(id)?.foreground_pgrp())
    }

    /// `None` while running.
    pub fn exit_code(&self, id: &str) -> Result<Option<i32>> {
        Ok(self.get(id)?.exit_code())
    }

    /// A watch that turns `Some(code)` when the exit is reported (after all
    /// output was delivered).
    pub fn exit_watch(&self, id: &str) -> Result<watch::Receiver<Option<i32>>> {
        Ok(self.get(id)?.exit_watch())
    }

    /// Waits for the process to exit; returns its code.
    pub async fn wait(&self, id: &str) -> Result<i32> {
        let rx = self.exit_watch(id)?;
        Ok(wait_exit(rx).await)
    }

    /// Graceful close (`pty.close`): SIGHUP + SIGTERM to the process groups,
    /// SIGKILL after [`PtyConfig::kill_grace`]. Resolves with the exit code
    /// once the process is gone; the PTY is then no longer listed. If the
    /// future is dropped, the close still completes in the background.
    pub async fn close(&self, id: &str) -> Result<i32> {
        self.close_with_grace(id, self.shared.config.kill_grace)
            .await
    }

    pub async fn close_with_grace(&self, id: &str, grace: Duration) -> Result<i32> {
        let pty = self.get(id)?;
        let rx = pty.exit_watch();
        pty.begin_close(grace);
        Ok(wait_exit(rx).await)
    }

    /// Ends the processes on the terminal (SIGHUP + SIGTERM, SIGKILL after
    /// the grace period) but keeps the PTY listed with its output until
    /// [`close`](Self::close). Resolves with the exit code.
    pub async fn terminate(&self, id: &str) -> Result<i32> {
        let pty = self.get(id)?;
        let rx = pty.exit_watch();
        pty.terminate(self.shared.config.kill_grace);
        Ok(wait_exit(rx).await)
    }

    /// SIGKILL to everything on the terminal, immediately. The PTY stays
    /// listed (not running) until closed.
    pub fn kill(&self, id: &str) -> Result<()> {
        self.get(id)?.kill_now();
        Ok(())
    }

    /// Closes every PTY of a workspace, concurrently. Returns `(ptyId, code)`
    /// for each.
    pub async fn close_workspace(&self, workspace_id: &str) -> Vec<(String, i32)> {
        let ptys: Vec<_> = lock(&self.shared.ptys)
            .values()
            .filter(|p| p.workspace_id == workspace_id)
            .cloned()
            .collect();
        self.close_many(ptys).await
    }

    /// Closes every PTY (daemon shutdown).
    pub async fn shutdown(&self) -> Vec<(String, i32)> {
        let ptys: Vec<_> = lock(&self.shared.ptys).values().cloned().collect();
        self.close_many(ptys).await
    }

    async fn close_many(&self, ptys: Vec<Arc<PtyInner>>) -> Vec<(String, i32)> {
        let grace = self.shared.config.kill_grace;
        // Signal all first so the grace periods run in parallel.
        let waits: Vec<_> = ptys
            .iter()
            .map(|p| {
                let rx = p.exit_watch();
                p.begin_close(grace);
                (p.id.clone(), rx)
            })
            .collect();
        let mut out = Vec::with_capacity(waits.len());
        for (id, rx) in waits {
            out.push((id, wait_exit(rx).await));
        }
        out
    }
}

fn sorted_infos(ptys: Vec<Arc<PtyInner>>) -> Vec<PtyInfo> {
    let mut infos: Vec<PtyInfo> = ptys.iter().map(|p| p.info()).collect();
    infos.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.pty_id.cmp(&b.pty_id))
    });
    infos
}

pub(crate) async fn wait_exit(mut rx: watch::Receiver<Option<i32>>) -> i32 {
    let waited = rx
        .wait_for(Option::is_some)
        .await
        .map(|code| code.unwrap_or(-1));
    match waited {
        Ok(code) => code,
        // The sender lives in the PTY, which outlives its exit report; a
        // closed channel means the value was already set.
        Err(_) => rx.borrow().unwrap_or(-1),
    }
}
