//! `workspace.create {source, attachments, fetch}` (feature `createFrom`,
//! `draftAttachments`; protocols §5.4.1): where the branch comes from, the
//! fetch before create, branch naming (prefix, placeholder) and draft
//! attachments. `workspace::create` records the result and runs the
//! phases.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mx_git::cmd::Cmd;
use mx_proto::local::{Attachment, AttachmentSource};
use mx_proto::m3::git::{LinkedPr, PrProvenance};
use mx_proto::m3::lifecycle::{
    BranchPrefixType, FetchOutcome, IssueProvider, WorkspaceSource, WorkspaceSourceInput,
};
use mx_proto::{ErrorData, ErrorReason, Repo, Settings, Workspace, WorkspaceState};
use mx_store::Queries;
use serde::{Deserialize, Serialize};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::naming;
use crate::workspace::CheckpointCopy;

/// `git fetch --prune` before a create.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// How long unused draft attachments are kept.
pub const DRAFT_TTL: Duration = Duration::from_secs(24 * 3600);
/// The toast when the pre-create fetch fails.
pub const FETCH_FAILED_TOAST: &str =
    "Couldn't fetch remote updates. Creating the workspace from the latest local revision.";

/// What a source resolves to.
#[derive(Debug, Clone)]
pub struct Plan {
    pub branch: String,
    pub base_commit: String,
    pub target: String,
    /// Check the branch out instead of creating it.
    pub existing_branch: bool,
    pub created_branch: bool,
    pub branch_named: bool,
    pub branched_from: String,
    pub source: WorkspaceSource,
    pub linked_pr: Option<LinkedPr>,
    pub title_hint: Option<String>,
    pub task: Option<String>,
    pub checkpoint: Option<CheckpointCopy>,
    /// M4 (`source: stack`): the workspace this one is stacked on.
    pub stack_parent_id: Option<String>,
}

/// What [`plan`] works from.
pub struct PlanInput<'a> {
    pub repo: &'a Repo,
    pub existing: &'a [Workspace],
    pub settings: &'a Settings,
    pub source: WorkspaceSourceInput,
    pub task: Option<String>,
    pub title: Option<String>,
    pub target: Option<String>,
    pub dir_name: String,
}

// ---- fetch ------------------------------------------------------------------------------

/// `git fetch --prune <remote>` (30 s). `skipped` when the repo has no such
/// remote.
pub async fn fetch_remote(d: &Daemon, repo: &Repo) -> FetchOutcome {
    let path = PathBuf::from(&repo.path);
    let remote = repo.remote.clone();
    let env = crate::m2::net_env(d).await;
    let r = blocking(move || -> mx_git::Result<FetchOutcome> {
        if !mx_git::repo::remote_names(&path)?.contains(&remote) {
            return Ok(FetchOutcome::Skipped);
        }
        let mut cmd = Cmd::git(&path);
        cmd.args(["fetch", "--prune", "--quiet", &remote])
            .timeout(FETCH_TIMEOUT)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
        for (k, v) in &env {
            if k == "PATH" || k == "HOME" || k == "SSH_AUTH_SOCK" {
                cmd.env(k, v);
            }
        }
        cmd.run()?;
        Ok(FetchOutcome::Ok)
    })
    .await;
    match r {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(repo = %repo.id, "fetch before create failed: {}", e.message());
            FetchOutcome::Failed
        }
    }
}

// ---- naming -------------------------------------------------------------------------

/// The branch prefix of new workspaces: the repo's type (falling back to the
/// user's default when the repo has none), `githubUsername` = `<login>/`.
pub async fn branch_prefix(d: &Arc<Daemon>, repo: &Repo, settings: &Settings) -> String {
    let (kind, custom) = match repo.settings.branch_prefix_type {
        BranchPrefixType::None if repo.settings.branch_prefix.is_empty() => (
            settings.m3.default_branch_prefix_type,
            settings.m3.default_branch_prefix.clone(),
        ),
        k => (k, repo.settings.branch_prefix.clone()),
    };
    match kind {
        BranchPrefixType::None => String::new(),
        BranchPrefixType::Custom => custom,
        BranchPrefixType::GithubUsername => match super::github::viewer_login(d).await {
            Ok(login) => format!("{}/", naming::branch_slug(&login)),
            Err(e) => {
                tracing::debug!("no GitHub username for the branch prefix: {}", e.message());
                String::new()
            }
        },
    }
}

/// A placeholder branch: `<prefix><city>-<5 random [a-z0-9]>`.
pub fn placeholder_branch(prefix: &str, dir_name: &str) -> String {
    use rand::Rng;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    let tail: String = (0..5)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect();
    format!("{prefix}{dir_name}-{tail}")
}

/// `base` made unique against local and remote branches and `taken`.
pub fn unique_branch(repo: &Path, base: &str, taken: &HashSet<String>) -> mx_git::Result<String> {
    let mut err = None;
    let branch = naming::dedupe(base, |b| {
        if taken.contains(b) {
            return true;
        }
        match mx_git::repo::branch_exists(repo, b) {
            Ok(p) => p.local || p.remote,
            Err(e) => {
                err = Some(e);
                false
            }
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    mx_git::repo::validate_branch_name(repo, &branch)?;
    Ok(branch)
}

/// `BRANCH_CHECKED_OUT` when `branch` is checked out in a worktree (the main
/// checkout included) or used by another live workspace.
pub fn ensure_free(repo: &Path, branch: &str, existing: &[Workspace]) -> ApiResult<()> {
    if let Some(ws) = existing
        .iter()
        .find(|w| w.branch == branch && w.state != WorkspaceState::Archived)
    {
        return Err(checked_out(branch, &ws.path));
    }
    if let Some(at) = mx_git::worktree::branch_checked_out_at(repo, branch)? {
        return Err(checked_out(branch, &at.to_string_lossy()));
    }
    Ok(())
}

fn checked_out(branch: &str, path: &str) -> ApiError {
    ApiError::with_data(
        ErrorData::new(ErrorReason::BranchCheckedOut)
            .with("branch", branch)
            .with("path", path),
        format!("{branch} is already checked out at {path}"),
    )
}

fn live_branches(existing: &[Workspace]) -> HashSet<String> {
    existing
        .iter()
        .filter(|w| w.state != WorkspaceState::Archived)
        .map(|w| w.branch.clone())
        .collect()
}

/// The revision to show for a base: the remote branch
/// (`refs/remotes/<remote>/<branch>`) when it points at the same commit as
/// the local one that was picked (V9: the intro reads `origin/main` when
/// the base came from, or equals, the remote), else `rev` itself.
pub fn remote_qualified(
    repo: &Path,
    remote: &str,
    branch: &str,
    rev: &str,
    commit: &str,
) -> String {
    if rev.starts_with("refs/remotes/") {
        return rev.to_owned();
    }
    let remote_ref = format!("refs/remotes/{remote}/{branch}");
    match mx_git::repo::try_resolve_commit(repo, &remote_ref) {
        Ok(Some(c)) if c == commit => remote_ref,
        _ => rev.to_owned(),
    }
}

/// How the base looks in the intro: `origin/main` or `main`.
pub fn base_label(rev: &str) -> String {
    rev.strip_prefix("refs/remotes/")
        .or_else(|| rev.strip_prefix("refs/heads/"))
        .unwrap_or(rev)
        .to_owned()
}

// ---- planning ---------------------------------------------------------------------------
//
// `workspace.create` answers fast: [`plan_now`] does only local git work
// (names, local refs, `BRANCH_CHECKED_OUT`) and the row is recorded as
// `initializing`. The network part (the fetch, `gh pr view`, the PR and
// remote-branch fetches, an issue's body) is [`Pending`], which [`finish`]
// runs in the background before the worktree is added. A failure there
// fails the workspace in phase `worktree`, and a retry runs it again.

/// What a create still has to do before its worktree (kept in the
/// lifecycle record, so a retry resumes it).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    /// `git fetch --prune <remote>` first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fetch: bool,
    /// After the fetch, take the base of the new branch from the target
    /// again (the remote may have moved).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rebase: bool,
    /// A source resolved only now: `pr` or `remoteBranch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<WorkspaceSourceInput>,
    /// An issue whose body is read now; the task is built from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<PendingIssue>,
    /// The user named the workspace: a PR title doesn't replace it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_set: bool,
}

impl Pending {
    pub fn is_empty(&self) -> bool {
        !self.fetch && !self.rebase && self.source.is_none() && self.issue.is_none()
    }
}

/// An issue source whose body is still to read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingIssue {
    pub provider: IssueProvider,
    pub key: String,
    pub title: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_task: Option<String>,
}

/// Whether a placeholder branch gets a generated name after the first
/// message (so a task doesn't name it now).
pub fn renames_later(settings: &Settings) -> bool {
    settings.m3.auto_rename_branches
        && !settings.m3.enterprise_privacy
        && super::branch::autorename_enabled()
}

/// How a new branch is named.
enum Naming {
    /// `<prefix><city>-<5 random>`; renamed after the first message.
    Placeholder,
    /// `<prefix><slug of the text>`.
    Slug(String),
}

/// The task sent for an issue source.
fn issue_task(user_task: Option<&str>, context: &str, key: &str, title: &str) -> String {
    match user_task {
        Some(t) => format!("{t}\n\n{context}"),
        None => format!("Work on {key}: {title}\n\n{context}"),
    }
}

/// Resolves a source into a branch, a base commit and the intro facts using
/// local git only, plus what is left for [`finish`]. `fetch`: the create
/// asked for the pre-create fetch.
pub async fn plan_now(
    d: &Arc<Daemon>,
    input: PlanInput<'_>,
    fetch: bool,
) -> ApiResult<(Plan, Pending)> {
    let prefix = branch_prefix(d, input.repo, input.settings).await;
    let repo_path = PathBuf::from(&input.repo.path);
    let remote = input.repo.remote.clone();
    let default_target = input
        .target
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| input.repo.default_branch.clone());
    let taken = live_branches(input.existing);
    let title_set = input.title.as_deref().is_some_and(|t| !t.trim().is_empty());
    let mut pending = Pending {
        title_set,
        ..Default::default()
    };
    match input.source.clone() {
        // M4: stacked on another workspace's branch (§6.4.1, §6.4.2). The
        // base is the parent branch's local tip: no fetch.
        WorkspaceSourceInput::Stack {
            parent_workspace_id,
        } => {
            let parent =
                crate::m4::lifecycle::stack_parent(d, input.repo, &parent_workspace_id).await?;
            let task = input.task.clone().filter(|t| !t.trim().is_empty());
            let title = input.title.clone().filter(|t| !t.trim().is_empty());
            let naming = match (task, title) {
                (Some(_), _) if renames_later(input.settings) => Naming::Placeholder,
                (Some(t), _) | (None, Some(t)) => Naming::Slug(t),
                (None, None) => Naming::Placeholder,
            };
            let (rp, b) = (repo_path.clone(), parent.branch.clone());
            // A parent still being created has no branch yet: its base.
            let pending_base = (parent.state == WorkspaceState::Initializing
                && !parent.base_commit.is_empty())
            .then(|| parent.base_commit.clone());
            let tip = blocking(move || -> ApiResult<String> {
                match mx_git::repo::try_resolve_commit(&rp, &format!("refs/heads/{b}"))? {
                    Some(c) => Ok(c),
                    None => pending_base.ok_or_else(|| {
                        ApiError::not_found(format!("the parent branch {b} no longer exists"))
                    }),
                }
            })
            .await?;
            // Naming only: base and target are the parent's (below).
            let p = plan_new(
                &repo_path,
                &remote,
                &prefix,
                input.repo.default_branch.clone(),
                &taken,
                &input.dir_name,
                naming,
            )
            .await?;
            Ok((
                Plan {
                    base_commit: tip,
                    target: parent.branch.clone(),
                    branched_from: parent.branch.clone(),
                    source: WorkspaceSource::Stack {
                        parent_workspace_id: parent.id.clone(),
                    },
                    task: input.task.clone(),
                    stack_parent_id: Some(parent.id.clone()),
                    ..p
                },
                pending,
            ))
        }
        WorkspaceSourceInput::New => {
            // With auto-rename on, a task still gets a placeholder: the
            // generated name comes once the task is sent. A title alone
            // (no task) names the branch now.
            let task = input.task.clone().filter(|t| !t.trim().is_empty());
            let title = input.title.clone().filter(|t| !t.trim().is_empty());
            let naming = match (task, title) {
                (Some(_), _) if renames_later(input.settings) => Naming::Placeholder,
                (Some(t), _) | (None, Some(t)) => Naming::Slug(t),
                (None, None) => Naming::Placeholder,
            };
            let p = plan_new(
                &repo_path,
                &remote,
                &prefix,
                default_target,
                &taken,
                &input.dir_name,
                naming,
            )
            .await?;
            pending.fetch = fetch;
            pending.rebase = fetch;
            Ok((
                Plan {
                    task: input.task.clone(),
                    ..p
                },
                pending,
            ))
        }
        WorkspaceSourceInput::Branch { branch } => {
            let branch = branch.trim().to_owned();
            let (rp, b, ex) = (repo_path.clone(), branch.clone(), input.existing.to_vec());
            let base = blocking(move || -> ApiResult<String> {
                if !mx_git::repo::local_branch_exists(&rp, &b)? {
                    return Err(ApiError::not_found(format!("branch {b} not found")));
                }
                ensure_free(&rp, &b, &ex)?;
                Ok(mx_git::repo::resolve_commit(
                    &rp,
                    &format!("refs/heads/{b}"),
                )?)
            })
            .await?;
            Ok((
                Plan {
                    branch: branch.clone(),
                    base_commit: base,
                    target: default_target,
                    existing_branch: true,
                    created_branch: false,
                    branch_named: true,
                    branched_from: branch.clone(),
                    source: WorkspaceSource::Branch { branch },
                    linked_pr: None,
                    title_hint: None,
                    task: input.task.clone(),
                    checkpoint: None,
                    stack_parent_id: None,
                },
                pending,
            ))
        }
        WorkspaceSourceInput::RemoteBranch { branch } => {
            // Checked now: the name and that no workspace or checkout has
            // the local branch. The tracking branch is made after the fetch
            // (the remote branch may not be fetched yet).
            let full = branch.trim().to_owned();
            let (rp, ex, rem, f) = (
                repo_path.clone(),
                input.existing.to_vec(),
                remote.clone(),
                full.clone(),
            );
            let (name, label, local, base) = blocking(move || -> ApiResult<_> {
                let (r, name) = split_remote_branch(&rp, &rem, &f)?;
                mx_git::repo::validate_branch_name(&rp, &name)?;
                ensure_free(&rp, &name, &ex)?;
                let local = mx_git::repo::local_branch_exists(&rp, &name)?;
                let base =
                    mx_git::repo::try_resolve_commit(&rp, &format!("refs/remotes/{r}/{name}"))?
                        .or(mx_git::repo::try_resolve_commit(
                            &rp,
                            &format!("refs/heads/{name}"),
                        )?)
                        .unwrap_or_default();
                Ok((name.clone(), format!("{r}/{name}"), local, base))
            })
            .await?;
            pending.fetch = fetch;
            pending.source = Some(WorkspaceSourceInput::RemoteBranch {
                branch: full.clone(),
            });
            Ok((
                Plan {
                    branch: name,
                    base_commit: base,
                    target: default_target,
                    existing_branch: true,
                    created_branch: !local,
                    branch_named: true,
                    branched_from: label,
                    source: WorkspaceSource::RemoteBranch { branch: full },
                    linked_pr: None,
                    title_hint: None,
                    task: input.task.clone(),
                    checkpoint: None,
                    stack_parent_id: None,
                },
                pending,
            ))
        }
        WorkspaceSourceInput::Pr { number } => {
            // `gh pr view` and the PR fetch run in the background; until
            // then the row shows `pr-<n>` on the default target.
            let (rp, t, tgt, rem) = (
                repo_path.clone(),
                taken.clone(),
                default_target.clone(),
                remote.clone(),
            );
            let (branch, base) = blocking(move || -> mx_git::Result<(String, String)> {
                let branch = unique_branch(&rp, &format!("pr-{number}"), &t)?;
                let base = mx_git::repo::target_rev_on(&rp, &rem, &tgt)
                    .and_then(|rev| mx_git::repo::try_resolve_commit(&rp, &rev))
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                Ok((branch, base))
            })
            .await?;
            pending.source = Some(WorkspaceSourceInput::Pr { number });
            Ok((
                Plan {
                    branch,
                    base_commit: base,
                    target: default_target,
                    existing_branch: true,
                    created_branch: false,
                    branch_named: true,
                    branched_from: format!("PR #{number}"),
                    source: WorkspaceSource::Pr {
                        number,
                        url: String::new(),
                        head_ref: String::new(),
                        base_ref: String::new(),
                        fork: false,
                    },
                    linked_pr: None,
                    title_hint: None,
                    task: input.task.clone(),
                    checkpoint: None,
                    stack_parent_id: None,
                },
                pending,
            ))
        }
        WorkspaceSourceInput::Issue {
            provider,
            key,
            title,
            url,
            body,
        } => {
            let key_slug = key.trim_start_matches('#');
            let p = plan_new(
                &repo_path,
                &remote,
                &prefix,
                default_target,
                &taken,
                &input.dir_name,
                Naming::Slug(format!("{key_slug} {title}")),
            )
            .await?;
            let task = match body.filter(|b| !b.trim().is_empty()) {
                Some(b) => {
                    let context = issue_context(provider, &key, &title, &url, Some(&b));
                    Some(issue_task(input.task.as_deref(), &context, &key, &title))
                }
                None => {
                    // The body (GitHub through gh, Linear through cloud) is
                    // read in the background.
                    pending.issue = Some(PendingIssue {
                        provider,
                        key: key.clone(),
                        title: title.clone(),
                        url: url.clone(),
                        user_task: input.task.clone(),
                    });
                    None
                }
            };
            pending.fetch = fetch;
            pending.rebase = fetch;
            Ok((
                Plan {
                    source: WorkspaceSource::Issue {
                        provider,
                        key,
                        title: title.clone(),
                        url,
                    },
                    title_hint: Some(title),
                    task,
                    ..p
                },
                pending,
            ))
        }
        WorkspaceSourceInput::Checkpoint {
            workspace_id,
            session_id,
            turn_id,
        } => {
            let wid = workspace_id.clone();
            let src = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
            // M4 (§6.4.1): a fork is a single worktree; a project
            // workspace's checkpoints span several.
            if src.project_id.is_some() {
                return Err(crate::m4::lifecycle::invalid_params_kinded(
                    "projectSource",
                    "forking a multi-repo workspace isn't supported",
                ));
            }
            if src.repo_id != input.repo.id {
                return Err(ApiError::invalid_params(
                    "the source workspace belongs to another repository",
                ));
            }
            let cp_id = crate::session::checkpoint_id(
                &session_id,
                &turn_id,
                mx_store::CheckpointPhase::End,
            );
            let (rp, id) = (repo_path.clone(), cp_id.clone());
            let head = blocking(move || -> ApiResult<String> {
                let cp = mx_git::checkpoint::load(&rp, &id).map_err(|e| {
                    if e.reason() == ErrorReason::NotFound {
                        ApiError::not_found("that turn's checkpoint no longer exists")
                    } else {
                        ApiError::from(e)
                    }
                })?;
                cp.head
                    .ok_or_else(|| ApiError::invalid_state("that turn has no commit to start from"))
            })
            .await?;
            let base = format!("{prefix}{}-fork", src.branch.trim_start_matches(&prefix));
            let (rp, t) = (repo_path.clone(), taken.clone());
            let branch = blocking(move || unique_branch(&rp, &base, &t)).await?;
            let task = input.task.clone().map(|t| {
                format!(
                    "{t}\n\n(This workspace was forked from {} (W-{}) at the end of one of its turns; its files are as they were then.)",
                    src.title, src.short_id
                )
            });
            Ok((
                Plan {
                    branch,
                    base_commit: head,
                    target: src.target_branch.clone(),
                    existing_branch: false,
                    created_branch: true,
                    branch_named: true,
                    branched_from: format!("{} (W-{})", src.title, src.short_id),
                    source: WorkspaceSource::Checkpoint {
                        workspace_id,
                        session_id,
                        turn_id,
                    },
                    linked_pr: None,
                    title_hint: Some(format!("{} (fork)", src.title)),
                    task,
                    checkpoint: Some(CheckpointCopy {
                        checkpoint_id: cp_id,
                        source_path: src.path.clone(),
                    }),
                    stack_parent_id: None,
                },
                pending,
            ))
        }
    }
}

async fn plan_new(
    repo_path: &Path,
    remote: &str,
    prefix: &str,
    target: String,
    taken: &HashSet<String>,
    dir_name: &str,
    naming: Naming,
) -> ApiResult<Plan> {
    let (rp, t, rem) = (repo_path.to_path_buf(), target.clone(), remote.to_owned());
    let (base_commit, base_rev) = blocking(move || -> mx_git::Result<(String, String)> {
        let rev = mx_git::repo::target_rev_on(&rp, &rem, &t)?;
        let commit = mx_git::repo::resolve_commit(&rp, &rev)?;
        Ok((
            commit.clone(),
            remote_qualified(&rp, &rem, &t, &rev, &commit),
        ))
    })
    .await
    .map_err(|e| {
        if e.is(ErrorReason::NotFound) || e.is(ErrorReason::GitFailed) {
            ApiError::not_found(format!("target branch {target} not found"))
        } else {
            e
        }
    })?;
    let (named, base) = match naming {
        Naming::Slug(text) => (
            true,
            Some(naming::branch_slug(&text))
                .filter(|s| !s.is_empty())
                .map(|s| format!("{prefix}{s}"))
                .unwrap_or_else(|| format!("{prefix}{dir_name}")),
        ),
        Naming::Placeholder => (false, placeholder_branch(prefix, dir_name)),
    };
    let fallback = format!("{prefix}{dir_name}");
    let (rp, t) = (repo_path.to_path_buf(), taken.clone());
    let branch = blocking(move || -> mx_git::Result<String> {
        match unique_branch(&rp, &base, &t) {
            Ok(b) => Ok(b),
            Err(_) => unique_branch(&rp, &fallback, &t),
        }
    })
    .await?;
    Ok(Plan {
        branch,
        base_commit,
        target,
        existing_branch: false,
        created_branch: true,
        branch_named: named,
        branched_from: base_label(&base_rev),
        source: WorkspaceSource::New,
        linked_pr: None,
        title_hint: None,
        task: None,
        checkpoint: None,
        stack_parent_id: None,
    })
}

/// `origin/feature` → (`origin`, `feature`); a bare name uses `remote`.
fn split_remote_branch(repo: &Path, remote: &str, full: &str) -> ApiResult<(String, String)> {
    let remotes = mx_git::repo::remote_names(repo)?;
    let (rem, name) = match full.split_once('/') {
        Some((r, n)) if remotes.iter().any(|x| x == r) => (r.to_owned(), n.to_owned()),
        _ => (remote.to_owned(), full.to_owned()),
    };
    if name.is_empty() {
        return Err(ApiError::invalid_params("branch is empty"));
    }
    Ok((rem, name))
}

/// `remoteBranch`: `<remote>/<name>` (or a bare name) → the local tracking
/// branch `<name>`, created when missing. Returns (local, created, commit,
/// remote ref label).
fn track_remote_branch(
    repo: &Path,
    remote: &str,
    full: &str,
    existing: &[Workspace],
) -> ApiResult<(String, bool, String, String)> {
    let (rem, name) = split_remote_branch(repo, remote, full)?;
    let remote_ref = format!("refs/remotes/{rem}/{name}");
    if !mx_git::repo::ref_exists(repo, &remote_ref)? {
        return Err(ApiError::not_found(format!("{rem}/{name} not found")));
    }
    let label = format!("{rem}/{name}");
    if mx_git::repo::local_branch_exists(repo, &name)? {
        ensure_free(repo, &name, existing)?;
        // Bring a stale local branch up to the remote when that's a
        // fast-forward; otherwise keep the local commits.
        let local_ref = format!("refs/heads/{name}");
        if mx_git::repo::is_ancestor(repo, &local_ref, &remote_ref)? {
            Cmd::git(repo)
                .args(["update-ref", &local_ref, &remote_ref])
                .run()?;
        }
        let commit = mx_git::repo::resolve_commit(repo, &local_ref)?;
        return Ok((name, false, commit, label));
    }
    mx_git::repo::validate_branch_name(repo, &name)?;
    Cmd::git(repo)
        .args(["branch", "--track", "--", &name, &label])
        .run()?;
    let commit = mx_git::repo::resolve_commit(repo, &format!("refs/heads/{name}"))?;
    Ok((name, true, commit, label))
}

/// A PR source, resolved: the branch to check out (tracking the head branch
/// of a same-repository PR, or `pr-<n>-<slug>` for forks and PRs whose
/// branch is gone), its commit, the PR's base as the target.
async fn plan_pr(
    d: &Arc<Daemon>,
    repo: &Repo,
    number: u64,
    existing: &[Workspace],
) -> ApiResult<Plan> {
    let gh = crate::m2::gh_config(d).await;
    let env = crate::m2::net_env(d).await;
    let (rp, rem, ex, t) = (
        PathBuf::from(&repo.path),
        repo.remote.clone(),
        existing.to_vec(),
        live_branches(existing),
    );
    let (pr, branch, base, created) = blocking(move || -> ApiResult<_> {
        let pr = super::github::pr_for_create(&rp, &gh, number)?;
        if !mx_git::repo::remote_names(&rp)?.contains(&rem) {
            return Err(ApiError::invalid_state(format!(
                "the repository has no remote {rem} to fetch the pull request from"
            )));
        }
        let fetch = |refspec: &str| -> mx_git::Result<()> {
            let mut cmd = Cmd::git(&rp);
            cmd.args(["fetch", "--quiet", "--no-tags", &rem, refspec])
                .timeout(FETCH_TIMEOUT)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
            for (k, v) in &env {
                if k == "PATH" || k == "HOME" || k == "SSH_AUTH_SOCK" {
                    cmd.env(k, v);
                }
            }
            cmd.run().map(|_| ())
        };
        // Same-repository PR whose head branch still exists: track it.
        if !pr.fork
            && !pr.head_ref.is_empty()
            && fetch(&format!(
                "+refs/heads/{h}:refs/remotes/{rem}/{h}",
                h = pr.head_ref
            ))
            .is_ok()
        {
            let (local, created, commit, _) =
                track_remote_branch(&rp, &rem, &format!("{rem}/{}", pr.head_ref), &ex)?;
            return Ok((pr, local, commit, created));
        }
        // Forks (and merged PRs whose branch is gone): pull/<n>/head into a
        // temporary ref, a local branch pr-<n>-<slug>, then drop the ref.
        let tmp = format!("refs/multiplex/pr/{number}");
        fetch(&format!("+refs/pull/{number}/head:{tmp}")).map_err(|e| {
            ApiError::new(
                ErrorReason::GitFailed,
                format!("could not fetch pull request #{number}: {e}"),
            )
        })?;
        let r = (|| -> ApiResult<(String, String)> {
            let commit = mx_git::repo::resolve_commit(&rp, &tmp)?;
            let slug = naming::branch_slug(&pr.title);
            let base = if slug.is_empty() {
                format!("pr-{number}")
            } else {
                format!("pr-{number}-{slug}")
            };
            let base: String = base.chars().take(50).collect::<String>();
            let base = base.trim_end_matches('-').to_owned();
            let branch = unique_branch(&rp, &base, &t)?;
            Cmd::git(&rp)
                .args(["branch", "--no-track", "--", &branch, &commit])
                .run()?;
            Ok((branch, commit))
        })();
        let _ = Cmd::git(&rp).args(["update-ref", "-d", &tmp]).run();
        let (branch, commit) = r?;
        Ok((pr, branch, commit, true))
    })
    .await?;
    let target = if pr.base_ref.is_empty() {
        repo.default_branch.clone()
    } else {
        pr.base_ref.clone()
    };
    Ok(Plan {
        branch,
        base_commit: base,
        target,
        existing_branch: true,
        created_branch: created,
        branch_named: true,
        branched_from: format!("PR #{number}"),
        source: WorkspaceSource::Pr {
            number,
            url: pr.url.clone(),
            head_ref: pr.head_ref.clone(),
            base_ref: pr.base_ref.clone(),
            fork: pr.fork,
        },
        linked_pr: Some(LinkedPr {
            number,
            url: pr.url,
            provenance: PrProvenance::Branch,
        }),
        title_hint: Some(pr.title),
        task: None,
        checkpoint: None,
        stack_parent_id: None,
    })
}

/// What [`finish`] changed in the lifecycle record.
#[derive(Debug, Default)]
pub struct Finished {
    /// The branch now exists (a resolved PR or remote branch).
    pub existing_branch: Option<bool>,
    /// The task built from an issue's body.
    pub task: Option<String>,
}

/// Runs the network part of a create (see [`Pending`]) and records what it
/// resolved on the workspace. The repository's naming lock is held while a
/// branch is picked.
pub async fn finish(
    d: &Arc<Daemon>,
    ws: &Workspace,
    repo: &Repo,
    pending: &Pending,
) -> ApiResult<Finished> {
    use mx_store::WorkspacePatch;
    let mut out = Finished::default();
    let mut patch = WorkspacePatch::default();
    let mut base_intro = ws.intro.clone();
    let mut fetched = None;
    if pending.fetch {
        let outcome = fetch_remote(d, repo).await;
        if outcome == FetchOutcome::Failed {
            crate::m3::toast::warning(d, FETCH_FAILED_TOAST, Some(&ws.id));
        }
        // L9: the outcome is recorded now, before anything below can fail,
        // so a failed create never leaves the intro saying "Fetching…".
        base_intro = record_fetch(d, &ws.id, outcome).await?;
        fetched = Some(outcome);
    }
    let mut intro = base_intro.clone();
    let lock = d.m3.lifecycle.repo_lock(&repo.id);
    let _naming = lock.lock().await;
    let rid = repo.id.clone();
    let wid = ws.id.clone();
    let others: Vec<Workspace> = d
        .store
        .read_async(move |r| {
            Ok(r.list_workspaces(Some(&rid))?
                .into_iter()
                .filter(|w| w.id != wid)
                .collect())
        })
        .await?;
    match pending.source.clone() {
        Some(WorkspaceSourceInput::Pr { number }) => {
            let p = plan_pr(d, repo, number, &others).await?;
            patch.branch = Some(p.branch);
            patch.base_commit = Some(p.base_commit);
            patch.target_branch = Some(p.target);
            patch.source = Some(Some(p.source));
            patch.linked_pr = Some(p.linked_pr);
            if !pending.title_set
                && let Some(t) = p.title_hint.as_deref().and_then(naming::clean_title)
            {
                patch.title = Some(t);
            }
            if let Some(i) = intro.as_mut() {
                i.branched_from = p.branched_from;
                i.created_branch = p.created_branch;
            }
            out.existing_branch = Some(true);
        }
        Some(WorkspaceSourceInput::RemoteBranch { branch }) => {
            let (rp, rem) = (PathBuf::from(&repo.path), repo.remote.clone());
            let (local, created, commit, label) =
                blocking(move || track_remote_branch(&rp, &rem, &branch, &others)).await?;
            patch.branch = Some(local);
            patch.base_commit = Some(commit);
            if let Some(i) = intro.as_mut() {
                i.branched_from = label;
                i.created_branch = created;
            }
            out.existing_branch = Some(true);
        }
        _ if pending.rebase && fetched == Some(FetchOutcome::Ok) => {
            // The base of the new branch, from the freshly fetched target.
            let (rp, rem, t) = (
                PathBuf::from(&repo.path),
                repo.remote.clone(),
                ws.target_branch.clone(),
            );
            if let Ok((commit, rev)) = blocking(move || -> mx_git::Result<(String, String)> {
                let rev = mx_git::repo::target_rev_on(&rp, &rem, &t)?;
                let commit = mx_git::repo::resolve_commit(&rp, &rev)?;
                Ok((
                    commit.clone(),
                    remote_qualified(&rp, &rem, &t, &rev, &commit),
                ))
            })
            .await
            {
                patch.base_commit = Some(commit);
                if let Some(i) = intro.as_mut() {
                    i.branched_from = base_label(&rev);
                }
            }
        }
        _ => {}
    }
    if let Some(i) = &pending.issue {
        let body = issue_body(d, repo, i.provider, &i.key).await;
        let context = issue_context(i.provider, &i.key, &i.title, &i.url, body.as_deref());
        out.task = Some(issue_task(
            i.user_task.as_deref(),
            &context,
            &i.key,
            &i.title,
        ));
    }
    if intro != base_intro {
        patch.intro = Some(intro);
    }
    let id = ws.id.clone();
    d.store
        .write_async(move |w| w.update_workspace(&id, patch))
        .await?;
    d.state_changed();
    Ok(out)
}

/// Writes `intro.fetch` (read, change, write in one transaction) and
/// returns the intro as stored.
async fn record_fetch(
    d: &Daemon,
    id: &str,
    outcome: FetchOutcome,
) -> ApiResult<Option<mx_proto::m3::lifecycle::WorkspaceIntro>> {
    let id = id.to_owned();
    let ws = d
        .store
        .write_async(move |w| {
            let cur = w.get_workspace(&id)?;
            let Some(mut intro) = cur.intro.clone() else {
                return Ok(cur);
            };
            if intro.fetch == outcome {
                return Ok(cur);
            }
            intro.fetch = outcome;
            w.update_workspace(
                &id,
                mx_store::WorkspacePatch {
                    intro: Some(Some(intro)),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(ws.intro)
}

/// A workspace that failed (or was interrupted) while its fetch was
/// pending: the intro says the fetch failed rather than spinning on.
pub fn settle_pending_fetch(
    intro: Option<&mx_proto::m3::lifecycle::WorkspaceIntro>,
) -> Option<mx_proto::m3::lifecycle::WorkspaceIntro> {
    let i = intro?;
    (i.fetch == FetchOutcome::Pending).then(|| {
        let mut i = i.clone();
        i.fetch = FetchOutcome::Failed;
        i
    })
}

/// A branch planned as new that another checkout took meanwhile (or an
/// earlier attempt left behind elsewhere): the next free name.
pub async fn renamed_if_taken(
    d: &Arc<Daemon>,
    ws: &Workspace,
    repo: &Repo,
) -> ApiResult<Option<String>> {
    let (rp, b, path) = (
        PathBuf::from(&repo.path),
        ws.branch.clone(),
        PathBuf::from(&ws.path),
    );
    let elsewhere = blocking(move || -> mx_git::Result<bool> {
        Ok(match mx_git::worktree::branch_checked_out_at(&rp, &b)? {
            Some(at) => {
                let same = match (std::fs::canonicalize(&at), std::fs::canonicalize(&path)) {
                    (Ok(x), Ok(y)) => x == y,
                    _ => at == path,
                };
                !same
            }
            None => false,
        })
    })
    .await?;
    if !elsewhere {
        return Ok(None);
    }
    let lock = d.m3.lifecycle.repo_lock(&repo.id);
    let _naming = lock.lock().await;
    let (rid, wid) = (repo.id.clone(), ws.id.clone());
    let others = d
        .store
        .read_async(move |r| {
            Ok(r.list_workspaces(Some(&rid))?
                .into_iter()
                .filter(|w| w.id != wid)
                .collect::<Vec<_>>())
        })
        .await?;
    let (rp, base, taken) = (
        PathBuf::from(&repo.path),
        ws.branch.clone(),
        live_branches(&others),
    );
    let branch = blocking(move || unique_branch(&rp, &base, &taken)).await?;
    let (id, b) = (ws.id.clone(), branch.clone());
    d.store
        .write_async(move |w| {
            w.update_workspace(
                &id,
                mx_store::WorkspacePatch {
                    branch: Some(b),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(Some(branch))
}

async fn issue_body(
    d: &Arc<Daemon>,
    repo: &Repo,
    provider: IssueProvider,
    key: &str,
) -> Option<String> {
    let r = match provider {
        IssueProvider::Github => {
            let n: u64 = key.trim_start_matches('#').parse().ok()?;
            super::github::issue_detail(d, &repo.id, n)
                .await
                .map(|i| i.body)
        }
        IssueProvider::Linear => crate::m3::cloud::linear_issue_markdown(d, key).await,
    };
    match r {
        Ok(b) => Some(b),
        Err(e) => {
            tracing::debug!("issue body of {key} not read: {}", e.message());
            None
        }
    }
}

/// The issue block added to the task.
pub fn issue_context(
    provider: IssueProvider,
    key: &str,
    title: &str,
    url: &str,
    body: Option<&str>,
) -> String {
    let p = match provider {
        IssueProvider::Github => "github",
        IssueProvider::Linear => "linear",
    };
    let mut s = format!("<issue provider=\"{p}\" key=\"{key}\" url=\"{url}\">\nTitle: {title}\n");
    if let Some(b) = body.map(str::trim).filter(|b| !b.is_empty()) {
        s.push('\n');
        s.push_str(b);
        s.push('\n');
    }
    s.push_str("</issue>");
    s
}

// ---- draft attachments -----------------------------------------------------------------

/// `<dataDir>/drafts`: draft attachments live in
/// `<dataDir>/drafts/.multiplex/attachments/<id>/<name>`.
pub fn drafts_root(d: &Daemon) -> PathBuf {
    d.paths.data_dir.join("drafts")
}

/// `draft.addAttachment`.
pub async fn add_draft(
    d: &Arc<Daemon>,
    name: String,
    source: AttachmentSource,
) -> ApiResult<Attachment> {
    let root = drafts_root(d);
    let id = crate::new_id();
    let n = match source {
        AttachmentSource::Text { .. } => {
            let mut m = d.m2.pasted.lock().unwrap_or_else(|e| e.into_inner());
            let n = m.entry("draft".to_owned()).or_insert(0);
            *n += 1;
            *n
        }
        _ => 0,
    };
    blocking(move || {
        std::fs::create_dir_all(&root)?;
        let mut a = crate::m2::attachments::add(&root, &id, &name, &source, n)?;
        a.path = format!("draft:{}/{}", a.id, a.name);
        Ok::<_, ApiError>(a)
    })
    .await
}

/// `draft.removeAttachment`.
pub async fn remove_draft(d: &Arc<Daemon>, id: String) -> ApiResult<()> {
    let root = drafts_root(d);
    blocking(move || crate::m2::attachments::remove(&root, &id)).await
}

/// Moves draft attachments into the worktree; returns their worktree-relative
/// paths. Unknown ids are skipped.
pub fn move_drafts(d: &Daemon, ids: &[String], worktree: &Path) -> ApiResult<Vec<String>> {
    let src_root = drafts_root(d).join(".multiplex").join("attachments");
    let dst_root = worktree.join(".multiplex").join("attachments");
    std::fs::create_dir_all(&dst_root)?;
    let mut out = Vec::new();
    for id in ids {
        if id.is_empty() || id.contains('/') || id.contains("..") {
            continue;
        }
        let src = src_root.join(id);
        if !src.is_dir() {
            continue;
        }
        let dst = dst_root.join(id);
        if std::fs::rename(&src, &dst).is_err() {
            copy_dir(&src, &dst)?;
            let _ = std::fs::remove_dir_all(&src);
        }
        for e in std::fs::read_dir(&dst)?.flatten() {
            out.push(format!(
                ".multiplex/attachments/{id}/{}",
                e.file_name().to_string_lossy()
            ));
        }
    }
    Ok(out)
}

/// Removes draft attachments older than [`DRAFT_TTL`].
pub fn prune_drafts(d: &Daemon) -> u64 {
    let root = drafts_root(d).join(".multiplex").join("attachments");
    let mut freed = 0;
    let Ok(entries) = std::fs::read_dir(&root) else {
        return 0;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > DRAFT_TTL);
        if old {
            freed += super::disk::dir_size(&e.path());
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    freed
}

/// Copies a directory tree (no symlinks followed).
pub fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)?.flatten() {
        let ft = e.file_type()?;
        let to = dst.join(e.file_name());
        if ft.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else if ft.is_file() {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_shape() {
        let b = placeholder_branch("me/", "tacoma");
        assert!(b.starts_with("me/tacoma-"));
        let tail = b.trim_start_matches("me/tacoma-");
        assert_eq!(tail.len(), 5);
        assert!(
            tail.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        );
    }

    #[test]
    fn issue_block() {
        let s = issue_context(
            IssueProvider::Github,
            "#12",
            "Crash",
            "https://x/12",
            Some(" body "),
        );
        assert!(s.starts_with("<issue provider=\"github\" key=\"#12\""));
        assert!(s.contains("Title: Crash\n\nbody\n</issue>"));
        let s = issue_context(IssueProvider::Linear, "ENG-1", "T", "u", None);
        assert!(s.ends_with("Title: T\n</issue>"));
    }

    #[test]
    fn base_labels() {
        assert_eq!(base_label("refs/remotes/origin/main"), "origin/main");
        assert_eq!(base_label("refs/heads/main"), "main");
        assert_eq!(base_label("v1.0"), "v1.0");
    }
}
