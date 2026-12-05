//! Branch naming after creation (features `branchRename`; protocols
//! §5.4.1 "Auto-rename"): the generated name after the first user message,
//! `workspace.renameBranch`, and the folder alias of renamed workspaces
//! (`workspace-dir-alias`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mx_proto::sidecar::CompleteParams;
use mx_proto::{ErrorReason, SessionEvent, Workspace, WorkspaceState};
use mx_store::{Queries, WorkspacePatch};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::naming;

/// Generated names stay under this many characters (before the prefix).
pub const MAX_GENERATED_CHARS: usize = 29;
/// How often the daemon looks for placeholder branches whose first message
/// arrived.
const POLL: Duration = Duration::from_secs(3);
const COMPLETE_TIMEOUT: Duration = Duration::from_secs(30);

/// Cleans a model's answer into a branch name: lowercase, `[a-z0-9-]`,
/// single hyphens, under 30 characters, cut at a hyphen.
pub fn clean_generated(raw: &str) -> String {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let line = line.trim_matches(|c: char| c == '`' || c == '"' || c == '\'');
    // A model may answer "branch: fix-login" or with a prefix like "feat/".
    let line = line.rsplit(['/', ':']).next().unwrap_or(line);
    let mut out = String::new();
    for c in line.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let mut out = out.trim_matches('-').to_owned();
    if out.len() > MAX_GENERATED_CHARS {
        let cut = &out[..MAX_GENERATED_CHARS];
        out = match cut.rfind('-') {
            Some(i) if i >= 8 => cut[..i].to_owned(),
            _ => cut.to_owned(),
        };
    }
    out.trim_matches('-').to_owned()
}

/// A title from a branch name: `fix-login-bug` → `Fix login bug`.
pub fn title_from_branch(name: &str) -> String {
    let words = name
        .rsplit('/')
        .next()
        .unwrap_or(name)
        .replace(['-', '_'], " ");
    let mut c = words.trim().chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// The prompt for a generated branch name.
pub fn rename_prompt(message: &str, extra: &[&str]) -> String {
    let msg: String = message.chars().take(2000).collect();
    let mut p = String::from(
        "Name a git branch for the work described below. Answer with the branch name only: \
         lowercase words joined by hyphens, under 30 characters, no prefix, no quotes.\n",
    );
    for e in extra.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
        p.push_str("\n<instructions>\n");
        p.push_str(e);
        p.push_str("\n</instructions>\n");
    }
    p.push_str("\n<request>\n");
    p.push_str(&msg);
    p.push_str("\n</request>");
    p
}

/// Why a branch may not be renamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    PrExists,
    HasUpstream,
    HeadMoved,
}

impl Skip {
    pub fn kind(self) -> &'static str {
        match self {
            Skip::PrExists => "prExists",
            Skip::HasUpstream => "hasUpstream",
            Skip::HeadMoved => "headMoved",
        }
    }
}

/// The skip rules (blocking): a PR, an upstream, or HEAD no longer on the
/// branch.
fn skip_reason(ws: &Workspace) -> mx_git::Result<Option<Skip>> {
    if ws.pr.is_some() || ws.linked_pr.is_some() || ws.pr_url.is_some() {
        return Ok(Some(Skip::PrExists));
    }
    let path = Path::new(&ws.path);
    if mx_git::repo::upstream_of(path, &ws.branch)?.is_some() {
        return Ok(Some(Skip::HasUpstream));
    }
    if mx_git::repo::current_branch(path)?.as_deref() != Some(ws.branch.as_str()) {
        return Ok(Some(Skip::HeadMoved));
    }
    Ok(None)
}

async fn generate(d: &Arc<Daemon>, ws: &Workspace, message: &str) -> ApiResult<String> {
    let rid = ws.repo_id.clone();
    let (repo, settings) = d
        .store
        .read_async(move |r| Ok((r.get_repo(&rid)?, r.get_settings()?)))
        .await?;
    let user = settings
        .m3
        .prompts
        .rename_branch
        .clone()
        .unwrap_or_default();
    let repo_p = repo
        .settings
        .prompts
        .rename_branch
        .clone()
        .unwrap_or_default();
    let v = d
        .sidecar
        .request(
            "complete",
            &CompleteParams {
                prompt: rename_prompt(message, &[&user, &repo_p]),
                model: None,
                max_tokens: Some(40),
            },
            COMPLETE_TIMEOUT,
        )
        .await?;
    let text = v.get("text").and_then(|t| t.as_str()).unwrap_or_default();
    let name = clean_generated(text);
    if name.len() < 3 {
        return Err(ApiError::internal("the generated branch name was empty"));
    }
    Ok(name)
}

/// Branch names of open or merged PRs with `name` as head (best effort).
async fn pr_heads_taken(d: &Arc<Daemon>, repo_path: &Path, name: &str) -> bool {
    let gh = crate::m2::gh_config(d).await;
    let (p, n) = (repo_path.to_path_buf(), name.to_owned());
    blocking(move || {
        super::github::gh_json(
            &p,
            &gh,
            &[
                "pr",
                "list",
                "--state",
                "all",
                "--head",
                &n,
                "--json",
                "number,state",
            ],
        )
    })
    .await
    .ok()
    .and_then(|v| {
        v.as_array().map(|a| {
            a.iter().any(|pr| {
                matches!(
                    pr.get("state").and_then(|s| s.as_str()),
                    Some("OPEN") | Some("MERGED")
                )
            })
        })
    })
    .unwrap_or(false)
}

/// Other live workspaces' branches in the repository.
async fn other_branches(d: &Daemon, ws: &Workspace) -> ApiResult<HashSet<String>> {
    let (rid, wid) = (ws.repo_id.clone(), ws.id.clone());
    Ok(d.store
        .read_async(move |r| {
            Ok(r.list_workspaces(Some(&rid))?
                .into_iter()
                .filter(|w| w.id != wid && w.state != WorkspaceState::Archived)
                .map(|w| w.branch)
                .collect())
        })
        .await?)
}

/// The branch a rename of `ws` to `wanted` lands on (`None`: it already
/// has it). Slow parts (the prefix, PR heads through gh) run here, before
/// the workspace is claimed. A generated name is deduplicated against
/// branches and PR heads; a manual one is validated (`BRANCH_EXISTS`).
async fn plan_rename(
    d: &Arc<Daemon>,
    ws: &Workspace,
    wanted: &str,
    generated: bool,
) -> ApiResult<Option<String>> {
    let rid = ws.repo_id.clone();
    let (repo, settings) = d
        .store
        .read_async(move |r| Ok((r.get_repo(&rid)?, r.get_settings()?)))
        .await?;
    let others = other_branches(d, ws).await?;
    let repo_path = PathBuf::from(&repo.path);
    let prefix = super::create::branch_prefix(d, &repo, &settings).await;
    let full = if generated || !wanted.starts_with(&prefix) {
        format!("{prefix}{wanted}")
    } else {
        wanted.to_owned()
    };
    if full == ws.branch {
        return Ok(None);
    }
    if generated {
        let (rp, base, taken) = (repo_path.clone(), full.clone(), others.clone());
        let mut cand = blocking(move || super::create::unique_branch(&rp, &base, &taken)).await?;
        let mut n = 2;
        while pr_heads_taken(d, &repo_path, &cand).await && n < 10 {
            let (rp, base, taken) = (repo_path.clone(), format!("{full}-{n}"), others.clone());
            cand = blocking(move || super::create::unique_branch(&rp, &base, &taken)).await?;
            n += 1;
        }
        return Ok(Some(cand));
    }
    check_free(&repo_path, &full, &others).await?;
    Ok(Some(full))
}

/// `BRANCH_EXISTS` when `b` is a branch already or another workspace's.
async fn check_free(repo_path: &Path, b: &str, others: &HashSet<String>) -> ApiResult<()> {
    let (rp, b2) = (repo_path.to_path_buf(), b.to_owned());
    blocking(move || -> ApiResult<()> {
        mx_git::repo::validate_branch_name(&rp, &b2)?;
        let p = mx_git::repo::branch_exists(&rp, &b2)?;
        if p.local || p.remote {
            return Err(ApiError::new(
                ErrorReason::BranchExists,
                format!("a branch named {b2} already exists"),
            ));
        }
        Ok(())
    })
    .await?;
    if others.contains(b) {
        return Err(ApiError::new(
            ErrorReason::BranchExists,
            format!("another workspace uses {b}"),
        ));
    }
    Ok(())
}

/// Renames the branch with `git branch -m` (and the title when the setting
/// says so and the user never set one). Runs under the workspace claim on
/// a fresh `ws`: the planned name is checked again (a branch made
/// meanwhile gets the next free name when generated, `BRANCH_EXISTS` by
/// hand).
async fn commit_rename(
    d: &Arc<Daemon>,
    ws: &Workspace,
    planned: String,
    generated: bool,
) -> ApiResult<Workspace> {
    let rid = ws.repo_id.clone();
    let (repo, settings) = d
        .store
        .read_async(move |r| Ok((r.get_repo(&rid)?, r.get_settings()?)))
        .await?;
    let others = other_branches(d, ws).await?;
    let repo_path = PathBuf::from(&repo.path);
    let new = if generated {
        let (rp, taken) = (repo_path.clone(), others);
        blocking(move || super::create::unique_branch(&rp, &planned, &taken)).await?
    } else {
        check_free(&repo_path, &planned, &others).await?;
        planned
    };
    let (wt, old, nb) = (PathBuf::from(&ws.path), ws.branch.clone(), new.clone());
    blocking(move || {
        mx_git::cmd::Cmd::git(&wt)
            .args(["branch", "-m", "--", &old, &nb])
            .run()
            .map(|_| ())
    })
    .await?;
    let new_title = settings
        .m3
        .rename_workspace_on_branch_name
        .then(|| title_from_branch(&new))
        .and_then(|t| naming::clean_title(&t));
    let id = ws.id.clone();
    let ws = d
        .store
        .write_async(move |w| {
            // The title is checked in the same write: a title the user set
            // meanwhile (`workspace.update` takes no claim) is kept.
            let cur = w.get_workspace(&id)?;
            let user_titled = cur.title != naming::display_city(&cur.dir_name);
            // M4 stacks: children based on the old name follow the rename
            // (their diff base, PR target and status read `targetBranch`).
            for child in w.list_workspaces(Some(&cur.repo_id))? {
                if child.stack_parent_id.as_deref() == Some(id.as_str())
                    && child.target_branch == cur.branch
                {
                    w.update_workspace(
                        &child.id,
                        WorkspacePatch {
                            target_branch: Some(new.clone()),
                            ..Default::default()
                        },
                    )?;
                }
            }
            w.update_workspace(
                &id,
                WorkspacePatch {
                    branch: Some(new),
                    branch_named: Some(true),
                    title: new_title.filter(|_| !user_titled),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(ws)
}

/// Why [`apply_claimed`] didn't rename.
enum Stale {
    /// The workspace changed while the name was generated (archived,
    /// renamed by hand, HEAD moved…): nothing to do.
    Gone(String),
    Error(ApiError),
}

impl From<ApiError> for Stale {
    fn from(e: ApiError) -> Self {
        Stale::Error(e)
    }
}

/// Renames under the workspace claim. Generating a name and checking PR
/// heads take seconds and hold no claim, so the workspace is read again
/// under it before `git branch -m`: it must still be
/// ready, still on `expected` (no manual rename or other auto-rename won),
/// unnamed when `auto`, and pass the skip rules. An archive, restore or
/// root move that holds the workspace makes this wait, then see the new
/// state; one that starts later waits for the rename to finish.
async fn apply_claimed(
    d: &Arc<Daemon>,
    id: &str,
    expected: &str,
    wanted: &str,
    generated: bool,
    auto: bool,
) -> Result<Workspace, Stale> {
    let snapshot = {
        let wid = id.to_owned();
        d.store
            .read_async(move |r| r.get_workspace(&wid))
            .await
            .map_err(ApiError::from)?
    };
    if snapshot.branch != expected {
        return Err(Stale::Gone(format!(
            "the branch was renamed to {} meanwhile",
            snapshot.branch
        )));
    }
    let Some(planned) = plan_rename(d, &snapshot, wanted, generated).await? else {
        return Ok(snapshot);
    };
    let _claim = d
        .claim_workspace_wait(id, crate::workspace::CLAIM_WAIT)
        .await
        .map_err(|_| Stale::Gone("another operation holds the workspace".to_owned()))?;
    let wid = id.to_owned();
    let ws = d
        .store
        .read_async(move |r| r.get_workspace(&wid))
        .await
        .map_err(ApiError::from)?;
    if ws.state != WorkspaceState::Ready {
        return Err(Stale::Gone(format!("the workspace is {:?}", ws.state)));
    }
    if ws.branch != expected {
        return Err(Stale::Gone(format!(
            "the branch was renamed to {} meanwhile",
            ws.branch
        )));
    }
    if auto && ws.branch_named {
        return Err(Stale::Gone("the branch was named meanwhile".to_owned()));
    }
    let ws2 = ws.clone();
    if let Some(skip) = blocking(move || skip_reason(&ws2)).await? {
        return Err(Stale::Gone(format!("skip rule {}", skip.kind())));
    }
    Ok(commit_rename(d, &ws, planned, generated).await?)
}

async fn mark_named(d: &Daemon, id: &str) {
    let id = id.to_owned();
    let _ = d
        .store
        .write_async(move |w| {
            w.update_workspace(
                &id,
                WorkspacePatch {
                    branch_named: Some(true),
                    ..Default::default()
                },
            )
        })
        .await;
    d.state_changed();
}

/// Auto-rename after the first user message (protocols §5.4.1). Skipped
/// (and the branch kept) when the setting is off, under enterprise privacy,
/// or when a skip rule applies; the workspace is then marked named.
///
/// `from_task`: the message is the task given at create time. Its slug is
/// then the fallback name when no name can be generated (or the setting
/// was turned off meanwhile), as it would have been without auto-rename.
pub async fn autorename(d: &Arc<Daemon>, id: &str, message: &str, from_task: bool) {
    let wid = id.to_owned();
    let Ok((ws, settings)) = d
        .store
        .read_async(move |r| Ok((r.get_workspace(&wid)?, r.get_settings()?)))
        .await
    else {
        return;
    };
    if ws.branch_named || ws.state != WorkspaceState::Ready {
        return;
    }
    // M4 integration: an org-forced enterprise privacy also stops renaming.
    let settings = crate::m4::cloud::effective(d, settings);
    let off = !settings.m3.auto_rename_branches || settings.m3.enterprise_privacy;
    if off && !from_task {
        mark_named(d, id).await;
        return;
    }
    let ws2 = ws.clone();
    match blocking(move || skip_reason(&ws2)).await {
        Ok(None) => {}
        Ok(Some(skip)) => {
            tracing::info!(workspace = %id, "branch not renamed: {}", skip.kind());
            mark_named(d, id).await;
            return;
        }
        Err(e) => {
            tracing::warn!(workspace = %id, "branch rename check: {}", e.message());
            return;
        }
    }
    let generated = if off {
        Err(ApiError::invalid_state("branch renaming is off"))
    } else {
        generate(d, &ws, message).await
    };
    let name = match generated {
        Ok(name) => name,
        Err(e) => {
            tracing::warn!(workspace = %id, "no branch name generated: {}", e.message());
            let slug = fallback_name(message);
            if !from_task || slug.is_empty() {
                return;
            }
            slug
        }
    };
    match apply_claimed(d, id, &ws.branch, &name, true, true).await {
        Ok(w) => tracing::info!(workspace = %id, "branch renamed to {}", w.branch),
        Err(Stale::Gone(why)) => tracing::info!(workspace = %id, "branch not renamed: {why}"),
        Err(Stale::Error(e)) => tracing::warn!(workspace = %id, "branch rename: {}", e.message()),
    }
}

/// The deterministic name of a message: its stop-word slug.
pub fn fallback_name(message: &str) -> String {
    let slug = naming::branch_slug(message);
    if slug.len() < 3 { String::new() } else { slug }
}

/// Whether auto-rename runs in this process. With the scripted fake agent
/// (`MX_AGENT_SCRIPT`, tests only) it is off unless
/// `MULTIPLEX_INTERNAL_AUTORENAME=1`, so other tests keep their branch
/// names.
pub fn autorename_enabled() -> bool {
    std::env::var_os("MX_AGENT_SCRIPT").is_none_or(|s| s.is_empty())
        || std::env::var("MULTIPLEX_INTERNAL_AUTORENAME").as_deref() == Ok("1")
}

/// Starts [`autorename`] once per workspace and daemon run.
pub fn schedule_autorename(d: &Arc<Daemon>, id: &str, message: String) {
    schedule(d, id, message, false);
}

/// [`schedule_autorename`] for the task sent at create time (its slug is
/// the fallback name).
pub fn schedule_task_autorename(d: &Arc<Daemon>, id: &str, task: String) {
    schedule(d, id, task, true);
}

fn schedule(d: &Arc<Daemon>, id: &str, message: String, from_task: bool) {
    if !autorename_enabled() {
        return;
    }
    {
        let mut tried =
            d.m3.lifecycle
                .renamed
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        if !tried.insert(id.to_owned()) {
            return;
        }
    }
    let (d, id) = (d.clone(), id.to_owned());
    tokio::spawn(async move { autorename(&d, &id, &message, from_task).await });
}

/// The first user message of a workspace's sessions, if any.
fn first_user_message(r: &impl Queries, ws_id: &str) -> mx_store::Result<Option<String>> {
    for s in r.list_sessions(Some(ws_id))? {
        for e in r.list_events(&s.id, false)? {
            if let SessionEvent::UserMessage { text, .. } = e.event {
                return Ok(Some(text));
            }
        }
    }
    Ok(None)
}

/// Watches ready workspaces with a placeholder branch for their first user
/// message (messages sent through chat's `session.send`).
pub async fn poller(d: Arc<Daemon>) {
    if !autorename_enabled() {
        return;
    }
    let mut shutdown = d.shutdown_signal();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(POLL) => {}
            _ = shutdown.changed() => return,
        }
        if d.is_shutting_down() {
            return;
        }
        let tried: HashSet<String> =
            d.m3.lifecycle
                .renamed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
        let found = d
            .store
            .read_async(move |r| {
                let mut out = Vec::new();
                for ws in r.list_workspaces(None)? {
                    if ws.branch_named
                        || ws.state != WorkspaceState::Ready
                        || tried.contains(&ws.id)
                    {
                        continue;
                    }
                    if let Some(text) = first_user_message(r, &ws.id)? {
                        out.push((ws.id, text));
                    }
                }
                Ok(out)
            })
            .await;
        if let Ok(found) = found {
            for (id, text) in found {
                schedule_autorename(&d, &id, text);
            }
        }
    }
}

/// `workspace.renameBranch {branch?}`: by hand, or generated from the first
/// message (or the title) when `branch` is absent.
pub async fn rename_branch(
    d: &Arc<Daemon>,
    id: &str,
    branch: Option<String>,
) -> ApiResult<Workspace> {
    let wid = id.to_owned();
    let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    if ws.state != WorkspaceState::Ready {
        return Err(ApiError::invalid_state(format!(
            "workspace is {:?}; branches are renamed in ready workspaces",
            ws.state
        )));
    }
    if ws.project_id.is_some() {
        // M4: one branch name spans several repositories.
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "projectWorkspace",
            "multi-repo workspaces keep one branch name across their repositories",
        ));
    }
    let ws2 = ws.clone();
    match blocking(move || skip_reason(&ws2)).await? {
        Some(Skip::PrExists) => {
            return Err(ApiError::kinded(
                ErrorReason::InvalidState,
                "prExists",
                "this branch has a pull request; rename it on GitHub instead",
            ));
        }
        Some(Skip::HasUpstream) => {
            return Err(ApiError::kinded(
                ErrorReason::InvalidState,
                "hasUpstream",
                "this branch was pushed; renaming it here would not rename it on the remote",
            ));
        }
        Some(Skip::HeadMoved) => {
            return Err(ApiError::kinded(
                ErrorReason::InvalidState,
                "headMoved",
                "the worktree is no longer on this branch",
            ));
        }
        None => {}
    }
    match branch
        .map(|b| b.trim().to_owned())
        .filter(|b| !b.is_empty())
    {
        Some(b) => manual(apply_claimed(d, id, &ws.branch, &b, false, false).await),
        None => {
            let wid = ws.id.clone();
            let msg = d
                .store
                .read_async(move |r| first_user_message(r, &wid))
                .await?
                .unwrap_or_else(|| ws.title.clone());
            let name = generate(d, &ws, &msg).await?;
            manual(apply_claimed(d, id, &ws.branch, &name, true, false).await)
        }
    }
}

/// `workspace.renameBranch`'s answer when the workspace changed under it.
fn manual(r: Result<Workspace, Stale>) -> ApiResult<Workspace> {
    r.map_err(|e| match e {
        Stale::Gone(why) => ApiError::invalid_state(format!("the branch wasn't renamed: {why}")),
        Stale::Error(e) => e,
    })
}

// ---- folder aliases ------------------------------------------------------------------

/// Whether `p` is a symlink pointing at `target`.
fn points_to(p: &Path, target: &Path) -> bool {
    std::fs::read_link(p).is_ok_and(|t| t == target)
}

/// Creates `<repo dir>/<slug(title)>` → the worktree (`-vN` on collision)
/// when the title differs from the folder name. Earlier aliases stay until
/// archive or delete.
pub async fn ensure_alias(d: &Arc<Daemon>, id: &str) -> ApiResult<()> {
    let wid = id.to_owned();
    let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    if matches!(
        ws.state,
        WorkspaceState::Archived | WorkspaceState::Archiving
    ) {
        return Ok(());
    }
    let target = PathBuf::from(&ws.path);
    let Some(parent) = target.parent().map(Path::to_path_buf) else {
        return Ok(());
    };
    let slug = naming::branch_slug(&ws.title);
    if slug.is_empty() || slug == ws.dir_name || !target.is_dir() {
        return Ok(());
    }
    blocking(move || -> ApiResult<()> {
        let mut name = slug.clone();
        let mut n = 2;
        loop {
            let p = parent.join(&name);
            if points_to(&p, &target) {
                return Ok(());
            }
            if std::fs::symlink_metadata(&p).is_err() {
                std::os::unix::fs::symlink(&target, &p)?;
                return Ok(());
            }
            if n > 20 {
                return Ok(());
            }
            name = format!("{slug}-v{n}");
            n += 1;
        }
    })
    .await
}

/// Removes every alias symlink in the repo folder that points at the
/// workspace (never follows them).
pub fn remove_aliases(_root: &Path, ws: &Workspace) {
    let target = PathBuf::from(&ws.path);
    let Some(parent) = target.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_symlink()) && points_to(&p, &target) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_names() {
        assert_eq!(clean_generated("fix-login-redirect"), "fix-login-redirect");
        assert_eq!(
            clean_generated("`Fix Login Redirect`\nmore"),
            "fix-login-redirect"
        );
        assert_eq!(clean_generated("feat/add_dark_mode"), "add-dark-mode");
        assert_eq!(
            clean_generated("Branch: speed up --- tests!"),
            "speed-up-tests"
        );
        let long = clean_generated("add-a-really-long-branch-name-for-everything");
        assert!(long.len() < 30, "{long}");
        assert!(!long.ends_with('-'));
    }

    #[test]
    fn titles() {
        assert_eq!(title_from_branch("me/fix-login-bug"), "Fix login bug");
        assert_eq!(title_from_branch(""), "");
    }

    #[test]
    fn prompt_includes_instructions() {
        let p = rename_prompt("Make it fast", &["Use ticket ids", " "]);
        assert!(p.contains("<instructions>\nUse ticket ids\n</instructions>"));
        assert_eq!(p.matches("<instructions>").count(), 1);
        assert!(p.ends_with("<request>\nMake it fast\n</request>"));
    }

    #[test]
    fn aliases_are_symlinks_only() {
        let dir = tempfile::tempdir().unwrap();
        let ws_dir = dir.path().join("tacoma");
        std::fs::create_dir(&ws_dir).unwrap();
        let alias = dir.path().join("fix-login");
        std::os::unix::fs::symlink(&ws_dir, &alias).unwrap();
        let other = dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let ws = Workspace {
            path: ws_dir.to_string_lossy().into_owned(),
            ..serde_json::from_value(serde_json::json!({
                "id": "w", "repoId": "r", "number": 1, "dirName": "tacoma", "title": "t",
                "branch": "b", "targetBranch": "main", "baseCommit": "", "path": "",
                "state": "ready", "portBase": 1, "createdAt": 0, "updatedAt": 0, "revision": 0
            }))
            .unwrap()
        };
        remove_aliases(dir.path(), &ws);
        assert!(std::fs::symlink_metadata(&alias).is_err());
        assert!(ws_dir.is_dir(), "the target is untouched");
        assert!(other.is_dir());
    }
}
