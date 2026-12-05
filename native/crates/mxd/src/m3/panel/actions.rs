//! Actions and the Run tab (protocols §5.4.2 "Actions"): `action.start`,
//! `action.stop`, `workspace.runScript` and the live `Workspace.run`.
//!
//! - One run per workspace. Starting again stops the current run first.
//! - `nonconcurrent` (the repo default) stops runs in the repo's other
//!   workspaces first, with a toast per stop.
//! - While setup is `running` the run is `waitingForSetup`; it starts when
//!   setup ends, or ends as `exited` with code -1 when setup didn't succeed.
//! - While the workspace is in spotlight, actions run in the repository
//!   root (the root then holds the worktree's code).
//! - A stopped run keeps its terminal (output) until the next start.
//! - In a project workspace the actions are every member's, keyed
//!   `<dir> <id>`; each runs in its member's worktree (M4).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use mx_proto::local::{PtyIdResult, ScriptKind, WorkspaceRunScriptParams};
use mx_proto::m3::lifecycle::SetupRunState;
use mx_proto::m3::panel::{PtyKind, RepoAction, RunMode, RunState, RunStateKind};
use mx_proto::m3::shared::ToastLevel;
use mx_proto::{ErrorReason, Repo, Topic, Workspace};
use mx_pty::ScriptOptions;
use mx_store::Queries;

use super::terminals::{self, Meta};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;
use crate::workspace;

#[derive(Debug, Default)]
struct Run {
    state: RunState,
    /// Bumped by every start and stop; background steps of an older run
    /// leave the state alone.
    generation: u64,
}

/// The live run of each workspace.
#[derive(Default)]
pub struct Runs {
    inner: Mutex<HashMap<String, Run>>,
}

impl Runs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Run>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `Workspace.run`, absent until an action ran in this daemon process.
    pub fn get(&self, ws_id: &str) -> Option<RunState> {
        self.lock().get(ws_id).map(|r| r.state.clone())
    }

    /// Replaces the state and returns the new generation.
    fn begin(&self, ws_id: &str, state: RunState) -> u64 {
        let mut g = self.lock();
        let run = g.entry(ws_id.to_owned()).or_default();
        run.generation += 1;
        run.state = state;
        run.generation
    }

    /// Updates the state if `generation` is still current.
    fn update(&self, ws_id: &str, generation: u64, f: impl FnOnce(&mut RunState)) -> bool {
        let mut g = self.lock();
        match g.get_mut(ws_id) {
            Some(run) if run.generation == generation => {
                f(&mut run.state);
                true
            }
            _ => false,
        }
    }

    fn generation(&self, ws_id: &str) -> u64 {
        self.lock().get(ws_id).map(|r| r.generation).unwrap_or(0)
    }

    fn remove(&self, ws_id: &str) {
        self.lock().remove(ws_id);
    }

    /// The URLs detected in the run's PTY; true when they changed.
    pub fn update_urls(&self, ws_id: &str, pty_id: &str, urls: Vec<String>) -> bool {
        let mut g = self.lock();
        match g.get_mut(ws_id) {
            Some(run) if run.state.pty_id.as_deref() == Some(pty_id) && run.state.urls != urls => {
                run.state.urls = urls;
                true
            }
            _ => false,
        }
    }

    /// The listening ports of the run's PTY; true when they changed.
    pub fn update_ports(&self, ws_id: &str, pty_id: &str, ports: Vec<u16>) -> bool {
        let mut g = self.lock();
        match g.get_mut(ws_id) {
            Some(run)
                if run.state.pty_id.as_deref() == Some(pty_id) && run.state.ports != ports =>
            {
                run.state.ports = ports;
                true
            }
            _ => false,
        }
    }

    /// Workspaces whose run is active (waiting, starting or running).
    fn active(&self) -> Vec<(String, RunState)> {
        self.lock()
            .iter()
            .filter(|(_, r)| is_active(r.state.state))
            .map(|(id, r)| (id.clone(), r.state.clone()))
            .collect()
    }
}

fn is_active(s: RunStateKind) -> bool {
    matches!(
        s,
        RunStateKind::WaitingForSetup | RunStateKind::Starting | RunStateKind::Running
    )
}

/// A repository's actions; an M2 run script set after the actions were
/// stored still runs (as the migrated "Run" action).
fn repo_actions(repo: &Repo) -> Vec<RepoAction> {
    if repo.settings.actions.is_empty() && !repo.settings.run_script.trim().is_empty() {
        vec![RepoAction::migrated_run(repo.settings.run_script.trim())]
    } else {
        repo.settings.actions.clone()
    }
}

fn no_actions(message: &str) -> ApiError {
    ApiError::kinded(ErrorReason::InvalidState, "noActions", message)
}

/// The action `action_id` names, or the repo's default one.
pub fn pick_action(repo: &Repo, action_id: Option<&str>) -> ApiResult<RepoAction> {
    let actions = repo_actions(repo);
    if actions.is_empty() {
        return Err(no_actions(
            "this repository has no actions; add one in its settings",
        ));
    }
    match action_id.filter(|a| !a.is_empty()) {
        Some(id) => actions
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or_else(|| ApiError::not_found(format!("action {id} not found"))),
        None => actions
            .iter()
            .find(|a| a.is_default)
            .or_else(|| actions.iter().find(|a| !a.hidden))
            .cloned()
            .ok_or_else(|| no_actions("this repository has no visible actions")),
    }
}

/// The id of a member's action in a project workspace: `<dir> <id>`
/// (protocols §5.4.2), so two members' actions never collide.
pub fn member_action_id(dir: &str, id: &str) -> String {
    format!("{dir} {id}")
}

/// What a run starts: the action, its repository and, in a project
/// workspace, the member it runs in.
#[derive(Debug, Clone)]
pub struct Target {
    /// In a project workspace its `id` is [`member_action_id`].
    pub action: RepoAction,
    pub repo: Repo,
    /// The member's folder name and worktree (project workspaces).
    pub member: Option<(String, PathBuf)>,
}

/// The action of a project workspace that `action_id` names, or the
/// default one. `members` are `(dir, worktree, repo)` in member order; the
/// project's actions are every member's, each keyed `<dir> <id>`. A bare
/// id (no folder) names the first member's action with that id. The
/// default is the first member's (in order) default action, else the first
/// visible one.
pub fn pick_member_action(
    members: &[(String, PathBuf, Repo)],
    action_id: Option<&str>,
) -> ApiResult<Target> {
    let target = |(dir, path, repo): &(String, PathBuf, Repo), a: RepoAction| Target {
        action: RepoAction {
            id: member_action_id(dir, &a.id),
            ..a
        },
        repo: repo.clone(),
        member: Some((dir.clone(), path.clone())),
    };
    let lists: Vec<Vec<RepoAction>> = members.iter().map(|(_, _, r)| repo_actions(r)).collect();
    if lists.iter().all(Vec::is_empty) {
        return Err(no_actions(
            "no repository of this project has actions; add one in its settings",
        ));
    }
    if let Some(id) = action_id.filter(|a| !a.is_empty()) {
        // `<dir> <id>` (a folder name may hold spaces), else a bare id.
        let keyed = members.iter().zip(&lists).find_map(|(m, list)| {
            let rest = id.strip_prefix(m.0.as_str())?.strip_prefix(' ')?;
            Some((m, list.iter().find(|a| a.id == rest)?))
        });
        let found = keyed.or_else(|| {
            members
                .iter()
                .zip(&lists)
                .find_map(|(m, list)| Some((m, list.iter().find(|a| a.id == id)?)))
        });
        return found
            .map(|(m, a)| target(m, a.clone()))
            .ok_or_else(|| ApiError::not_found(format!("action {id} not found")));
    }
    let pick = |f: &dyn Fn(&RepoAction) -> bool| {
        members
            .iter()
            .zip(&lists)
            .find_map(|(m, list)| Some((m, list.iter().find(|a| f(a))?)))
    };
    pick(&|a| a.is_default)
        .or_else(|| pick(&|a| !a.hidden))
        .map(|(m, a)| target(m, a.clone()))
        .ok_or_else(|| no_actions("no repository of this project has visible actions"))
}

/// The action to run in a workspace: in a project workspace from every
/// member's actions ([`pick_member_action`]), else from its repository's.
pub async fn pick(
    d: &Daemon,
    ws: &Workspace,
    repo: &Repo,
    action_id: Option<&str>,
) -> ApiResult<Target> {
    if ws.project_id.is_some() && ws.members.as_ref().is_some_and(|m| !m.is_empty()) {
        let members: Vec<(String, PathBuf, Repo)> =
            crate::m4::lifecycle::project_ws::member_repos(d, ws)
                .await?
                .into_iter()
                .map(|(m, r)| (m.dir, PathBuf::from(m.path), r))
                .collect();
        return pick_member_action(&members, action_id);
    }
    Ok(Target {
        action: pick_action(repo, action_id)?,
        repo: repo.clone(),
        member: None,
    })
}

/// Whether the workspace's spotlight currently mirrors it into the root.
pub fn in_spotlight(d: &Daemon, ws_id: &str) -> bool {
    use mx_proto::m3::panel::SpotlightStateKind as K;
    d.m3.panel
        .spotlight
        .state(ws_id)
        .is_some_and(|s| matches!(s.state, K::On | K::Syncing))
}

/// Where an action runs: the worktree (or the repository root while the
/// workspace is in spotlight; in a project workspace the member's
/// worktree), plus the action's relative `cwd`.
pub fn action_dir(ws: &Workspace, target: &Target, spotlight: bool) -> ApiResult<PathBuf> {
    let base = match &target.member {
        Some((dir, path)) => {
            if !path.is_dir() {
                return Err(ApiError::invalid_state(format!(
                    "the {dir} worktree of this workspace is missing"
                )));
            }
            path.clone()
        }
        None if spotlight => PathBuf::from(&target.repo.path),
        None => PathBuf::from(&ws.path),
    };
    let Some(rel) = target
        .action
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    else {
        return Ok(base);
    };
    let rel = crate::m2::files::check_relative(rel).map_err(|_| {
        ApiError::invalid_params("the action's folder must stay inside the worktree")
    })?;
    let dir = base.join(rel);
    if !dir.is_dir() {
        return Err(ApiError::invalid_state(format!(
            "the action's folder {} does not exist",
            dir.display()
        )));
    }
    Ok(dir)
}

/// `action.start`.
pub async fn start(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    ws_id: String,
    action_id: Option<String>,
) -> ApiResult<RunState> {
    let (ws, repo) = super::load(d, &ws_id).await?;
    super::worktree_of(&ws)?;
    let target = pick(d, &ws, &repo, action_id.as_deref()).await?;
    let (state, generation, waiting) = begin_run(d, &ws_id, &target).await?;
    if waiting {
        let d = d.clone();
        tokio::spawn(async move {
            if let Err(e) = after_setup(&d, &ws_id, &target, generation).await {
                tracing::warn!(workspace = %ws_id, "action after setup: {}", e.message());
            }
        });
        return Ok(state);
    }
    launch(d, &ws_id, &target, generation).await
}

/// The shared start of a run: stops the current run (and, nonconcurrent,
/// the repo's other runs) and records the new one as `starting` or, while
/// setup runs, `waitingForSetup`. Returns the state, its generation and
/// whether it waits for setup.
async fn begin_run(
    d: &Arc<Daemon>,
    ws_id: &str,
    target: &Target,
) -> ApiResult<(RunState, u64, bool)> {
    // Restart: the current run goes first.
    stop(d, ws_id).await?;
    if target.repo.settings.run_mode == RunMode::Nonconcurrent {
        stop_others(d, &target.repo, ws_id).await;
    }
    let setup = workspace::setup_state(d, ws_id).await?;
    let waiting = setup.state == SetupRunState::Running;
    let state = RunState {
        action_id: Some(target.action.id.clone()),
        state: if waiting {
            RunStateKind::WaitingForSetup
        } else {
            RunStateKind::Starting
        },
        started_at: Some(crate::now_ms()),
        ..Default::default()
    };
    let generation = d.m3.panel.runs.begin(ws_id, state.clone());
    super::publish_workspace(d, ws_id).await;
    Ok((state, generation, waiting))
}

/// Waits for setup, then launches the run; when setup didn't succeed the
/// run ends as `exited` with code -1. `Ok(None)`: the run was replaced or
/// stopped meanwhile, or ended without starting.
async fn after_setup(
    d: &Arc<Daemon>,
    ws_id: &str,
    target: &Target,
    generation: u64,
) -> ApiResult<Option<RunState>> {
    let setup = workspace::wait_for_setup(d, ws_id).await;
    let ok = matches!(&setup, Ok(s) if s.state == SetupRunState::Succeeded || s.state == SetupRunState::None);
    if d.m3.panel.runs.generation(ws_id) != generation {
        return Ok(None);
    }
    if !ok {
        d.m3.panel.runs.update(ws_id, generation, |s| {
            s.state = RunStateKind::Exited;
            s.exit_code = Some(-1);
        });
        super::publish_workspace(d, ws_id).await;
        return Ok(None);
    }
    launch(d, ws_id, target, generation).await.map(Some)
}

/// Spawns the action's PTY and watches it to the end.
async fn launch(
    d: &Arc<Daemon>,
    ws_id: &str,
    target: &Target,
    generation: u64,
) -> ApiResult<RunState> {
    let action = &target.action;
    let (ws, _) = super::load(d, ws_id).await?;
    let started = async {
        let worktree = super::worktree_of(&ws)?;
        let cwd = action_dir(&ws, target, in_spotlight(d, ws_id))?;
        let log = mx_pty::script_log_path(&worktree, "run", crate::now_ms())?;
        // In a project workspace the member's repository supplies the repo
        // layer (its env files resolve in its own worktree).
        let mut env =
            crate::scriptenv::layered_env(d, &ws, &target.repo, &Default::default()).await?;
        env.insert("TERM".to_owned(), "xterm-256color".to_owned());
        env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
        if let Some((dir, path)) = &target.member {
            env.insert("MULTIPLEX_MEMBER_DIR".to_owned(), dir.clone());
            env.insert(
                "MULTIPLEX_MEMBER_PATH".to_owned(),
                path.to_string_lossy().into_owned(),
            );
        }
        // The log lives in the worktree (the project folder), also when the
        // action runs in the repository root, a member or a subfolder.
        let opts = ScriptOptions::new(ws.id.clone(), cwd, action.command.clone(), log)
            .envs(env)
            .inherit_env(false)
            .title(action.name.clone());
        ApiResult::Ok(d.ptys.run_script(opts)?)
    }
    .await;
    let run = match started {
        Ok(run) => run,
        Err(e) => {
            d.m3.panel.runs.update(ws_id, generation, |s| {
                s.state = RunStateKind::Exited;
                s.exit_code = Some(-1);
            });
            super::publish_workspace(d, ws_id).await;
            return Err(e);
        }
    };
    let pty_id = run.pty_id.clone();
    d.m3.panel.terms.set_meta(
        &pty_id,
        Meta {
            kind: PtyKind::Action,
            label: action.name.clone(),
            index: None,
            action_id: Some(action.id.clone()),
            repo_id: None,
        },
    );
    terminals::schedule_publish(d, ws_id);
    let current = d.m3.panel.runs.update(ws_id, generation, |s| {
        s.state = RunStateKind::Running;
        s.pty_id = Some(pty_id.clone());
        s.urls = d.m3.panel.terms.urls(&pty_id);
    });
    if !current {
        // Stopped meanwhile.
        let _ = d.ptys.close(&pty_id).await;
        return Err(ApiError::invalid_state("the run was stopped"));
    }
    super::publish_workspace(d, ws_id).await;
    {
        let d = d.clone();
        let ws_id = ws_id.to_owned();
        tokio::spawn(async move {
            let outcome = run.wait().await;
            if d.m3.panel.runs.update(&ws_id, generation, |s| {
                s.state = RunStateKind::Exited;
                s.exit_code = Some(outcome.code);
                s.ports.clear();
            }) {
                super::publish_workspace(&d, &ws_id).await;
            }
        });
    }
    // The previous runs' terminals of this workspace go (one Run tab).
    for p in d.ptys.list(ws_id) {
        if p.pty_id == pty_id {
            continue;
        }
        let kind = d.m3.panel.terms.meta(&p.pty_id).map(|m| m.kind);
        if kind == Some(PtyKind::Action) {
            let d = d.clone();
            tokio::spawn(async move {
                let _ = d.ptys.close(&p.pty_id).await;
            });
        }
    }
    Ok(d.m3.panel.runs.get(ws_id).unwrap_or_default())
}

/// `action.stop`: ends the workspace's run (its output stays). No run is
/// not an error.
pub async fn stop(d: &Arc<Daemon>, ws_id: &str) -> ApiResult<()> {
    let Some(state) = d.m3.panel.runs.get(ws_id) else {
        return Ok(());
    };
    if !is_active(state.state) {
        return Ok(());
    }
    let generation = d.m3.panel.runs.begin(
        ws_id,
        RunState {
            state: RunStateKind::Stopping,
            ..state.clone()
        },
    );
    super::publish_workspace(d, ws_id).await;
    let code = match &state.pty_id {
        Some(id) => d.ptys.terminate(id).await.ok(),
        None => None,
    };
    d.m3.panel.runs.update(ws_id, generation, |s| {
        s.state = RunStateKind::Exited;
        s.exit_code = code.or(Some(-1));
        s.ports.clear();
    });
    super::publish_workspace(d, ws_id).await;
    Ok(())
}

/// Nonconcurrent mode: stops runs in the repo's other workspaces.
async fn stop_others(d: &Arc<Daemon>, repo: &Repo, ws_id: &str) {
    let active = d.m3.panel.runs.active();
    if active.iter().all(|(id, _)| id == ws_id) {
        return;
    }
    let Ok(all) = d.store.read_async(|r| r.list_workspaces(None)).await else {
        return;
    };
    for (id, state) in active {
        if id == ws_id {
            continue;
        }
        let Some(other) = all.iter().find(|w| w.id == id) else {
            continue;
        };
        // Only a run of one of this repo's actions (in a project workspace
        // the member's action that runs).
        let Some(bare) = run_action_of_repo(other, state.action_id.as_deref(), &repo.id) else {
            continue;
        };
        if stop(d, &id).await.is_err() {
            continue;
        }
        let action = bare
            .and_then(|a| repo_actions(repo).into_iter().find(|x| x.id == a))
            .map(|a| a.name)
            .unwrap_or_else(|| "the run".to_owned());
        let name = if other.title.trim().is_empty() {
            other.dir_name.clone()
        } else {
            other.title.clone()
        };
        let mut t = crate::m3::toast::toast(
            ToastLevel::Info,
            format!("Stopped {action} in {name}"),
            None,
        );
        t.workspace_id = Some(id.clone());
        crate::m3::toast::send(d, t);
    }
}

/// Whether a workspace's run (of `action_id`) is one of `repo_id`'s
/// actions: `Some` with the action's own id (without the member folder),
/// `None` when the run belongs to another repository.
fn run_action_of_repo<'a>(
    ws: &Workspace,
    action_id: Option<&'a str>,
    repo_id: &str,
) -> Option<Option<&'a str>> {
    let members = ws.members.as_deref().unwrap_or_default();
    if ws.project_id.is_none() || members.is_empty() {
        return (ws.repo_id == repo_id).then_some(action_id);
    }
    let id = action_id?;
    members.iter().find_map(|m| {
        let rest = id.strip_prefix(m.dir.as_str())?.strip_prefix(' ')?;
        (m.repo_id == repo_id).then_some(Some(rest))
    })
}

/// Archive: stops the run, closes its terminal and forgets it.
pub async fn forget(d: &Arc<Daemon>, ws_id: &str) {
    let _ = stop(d, ws_id).await;
    d.m3.panel.runs.remove(ws_id);
}

/// `workspace.runScript`: `which: "setup"` runs the setup script in a PTY
/// (as in M2); `which: "run"` starts the default action (M3).
pub async fn run_script(
    d: &Arc<Daemon>,
    client: &Arc<Client>,
    p: WorkspaceRunScriptParams,
) -> ApiResult<PtyIdResult> {
    let (ws, repo) = super::load(d, &p.id).await?;
    if !std::path::Path::new(&ws.path).is_dir() {
        return Err(ApiError::invalid_state("the workspace has no worktree"));
    }
    let pty_id = match p.which {
        ScriptKind::Setup => {
            let script = repo.settings.setup_script.trim().to_owned();
            if script.is_empty() {
                return Err(ApiError::invalid_state("the repo has no setup script"));
            }
            workspace::start_script(d, &ws, &repo, "setup", &script, "Setup")
                .await?
                .pty_id
        }
        ScriptKind::Run => {
            let target = pick(d, &ws, &repo, None)
                .await
                .map_err(|_| ApiError::invalid_state("the repo has no run script"))?;
            // The same path as `action.start`, including the setup wait; the
            // caller needs the terminal, so this waits for setup inline.
            let (_, generation, waiting) = begin_run(d, &ws.id, &target).await?;
            let state = if waiting {
                after_setup(d, &ws.id, &target, generation)
                    .await?
                    .ok_or_else(|| {
                        ApiError::invalid_state("the run didn't start: setup didn't succeed")
                    })?
            } else {
                launch(d, &ws.id, &target, generation).await?
            };
            state
                .pty_id
                .ok_or_else(|| ApiError::internal("the run has no terminal"))?
        }
    };
    // The caller watches it.
    client.subscribe(&[Topic::pty(pty_id.clone())]);
    if let Ok(att) = d.ptys.attach(&pty_id) {
        crate::pty::forward(client, &pty_id, att.events);
    }
    Ok(PtyIdResult { pty_id })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repo(id: &str, actions: serde_json::Value) -> Repo {
        serde_json::from_value(json!({
            "id": id, "name": id, "path": format!("/r/{id}"), "defaultBranch": "main",
            "settings": {"actions": actions}, "createdAt": 0, "updatedAt": 0,
        }))
        .unwrap()
    }

    fn action(id: &str, default: bool, hidden: bool) -> serde_json::Value {
        json!({"id": id, "name": id.to_uppercase(), "command": "true", "icon": "play.fill",
               "isDefault": default, "hidden": hidden})
    }

    fn members(api: serde_json::Value, web: serde_json::Value) -> Vec<(String, PathBuf, Repo)> {
        vec![
            ("api".into(), PathBuf::from("/f/api"), repo("r-api", api)),
            (
                "web app".into(),
                PathBuf::from("/f/web app"),
                repo("r-web", web),
            ),
        ]
    }

    #[test]
    fn project_actions_are_keyed_by_member_folder() {
        let m = members(
            json!([action("dev", false, false)]),
            json!([action("dev", true, false), action("test", false, true)]),
        );
        // The first member (in order) with a default action supplies it.
        let t = pick_member_action(&m, None).unwrap();
        assert_eq!(t.action.id, "web app dev");
        assert_eq!(t.action.name, "DEV");
        assert_eq!(t.repo.id, "r-web");
        assert_eq!(
            t.member,
            Some(("web app".into(), PathBuf::from("/f/web app")))
        );
        // Keyed ids pick the member; a hidden action still runs by id.
        let t = pick_member_action(&m, Some("api dev")).unwrap();
        assert_eq!(
            (t.action.id.as_str(), t.repo.id.as_str()),
            ("api dev", "r-api")
        );
        let t = pick_member_action(&m, Some("web app test")).unwrap();
        assert_eq!(t.action.id, "web app test");
        // A bare id: the first member with it.
        let t = pick_member_action(&m, Some("test")).unwrap();
        assert_eq!(t.action.id, "web app test");
        let e = pick_member_action(&m, Some("api test")).unwrap_err();
        assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    }

    #[test]
    fn project_default_falls_back_to_the_first_visible_action() {
        let m = members(
            json!([action("hidden", false, true)]),
            json!([action("serve", false, false)]),
        );
        assert_eq!(
            pick_member_action(&m, None).unwrap().action.id,
            "web app serve"
        );
        let m = members(json!([]), json!([]));
        let e = pick_member_action(&m, None).unwrap_err();
        assert_eq!(e.kind(), Some("noActions"));
        let m = members(json!([action("h", false, true)]), json!([]));
        assert_eq!(
            pick_member_action(&m, None).unwrap_err().kind(),
            Some("noActions")
        );
    }

    #[test]
    fn migrated_run_script_counts_in_a_project() {
        let mut m = members(json!([]), json!([]));
        m[1].2.settings.run_script = "npm run dev".into();
        let t = pick_member_action(&m, None).unwrap();
        assert_eq!(
            t.action.id,
            format!("web app {}", RepoAction::MIGRATED_RUN_ID)
        );
        assert_eq!(t.action.command, "npm run dev");
    }

    #[test]
    fn runs_belong_to_the_member_repository() {
        let ws: Workspace = serde_json::from_value(json!({
            "id": "w", "repoId": "r-api", "number": 1, "dirName": "d", "branch": "b",
            "targetBranch": "main", "baseCommit": "c", "portBase": 4000, "revision": 1,
            "path": "/f", "state": "ready", "createdAt": 0, "updatedAt": 0, "title": "",
            "projectId": "p",
            "members": [
                {"repoId": "r-api", "path": "/f/api", "dir": "api", "branch": "b", "baseBranch": "main", "state": "ready"},
                {"repoId": "r-web", "path": "/f/web app", "dir": "web app", "branch": "b", "baseBranch": "main", "state": "ready"}
            ]
        }))
        .unwrap();
        assert_eq!(
            run_action_of_repo(&ws, Some("web app dev"), "r-web"),
            Some(Some("dev"))
        );
        assert_eq!(run_action_of_repo(&ws, Some("web app dev"), "r-api"), None);
        assert_eq!(run_action_of_repo(&ws, None, "r-api"), None);
        let mut single = ws.clone();
        single.project_id = None;
        single.members = None;
        assert_eq!(
            run_action_of_repo(&single, Some("dev"), "r-api"),
            Some(Some("dev"))
        );
        assert_eq!(run_action_of_repo(&single, Some("dev"), "r-web"), None);
    }
}
