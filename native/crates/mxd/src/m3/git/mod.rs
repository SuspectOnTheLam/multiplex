//! Git area (m3-parity §7.5; owner: git): PR actions, checks and logs,
//! review threads, review comments, discard, merge check, AI review, GitHub
//! auth, archive on merge, the gitdir watcher and rate-limit back-off.
//!
//! - [`diff`]: `workspace.diff` (scopes, whitespace, context, PR base),
//!   `workspace.diffTurn`, `discardFiles`, `mergeCheck`, §4.6 `diff_text`;
//! - [`pr`]: `workspace.createPr` and the `workspace.pr*` actions, check
//!   logs, re-runs, review threads, §4.6 `link_pr`;
//! - [`comments`]: `reviewComments.*` and the §4.6 `comments::{add, list}`;
//! - [`review`]: `workspace.review`, `workspace.suggestCommitMessage`;
//! - [`auth`]: `github.authStatus`, `github.setToken`, token injection;
//! - [`merge`]: archive on merge; [`watch`]: the gitdir watcher;
//!   [`rate`]: the poller's rate-limit back-off.

pub mod auth;
pub mod comments;
pub mod diff;
pub mod merge;
pub mod pr;
pub mod rate;
pub mod review;
pub mod watch;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use mx_proto::Topic;
use mx_proto::Workspace;
use mx_proto::features::m3 as feat;
use mx_proto::local::{DiffScope, IdParams};
use mx_proto::m3::git::{PrProvenance, PrRef, WorkspacePrLinkParams};
use serde_json::Value;

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::ApiResult;
use crate::hub::Client;

/// Git's daemon-wide state.
#[derive(Default)]
pub struct State {
    /// The GitHub token (Keychain), read once.
    pub token: auth::TokenCache,
    pub watch: watch::WatchState,
    pub rate: rate::RateState,
    /// Context notes waiting for each workspace's next message. Discard
    /// returns its note to the app instead (which attaches it to the next
    /// message); this queue stays for daemon-side senders.
    pub notes: Mutex<HashMap<String, Vec<String>>>,
    /// The base of each workspace's open PR as last seen (the diff base),
    /// kept until the PR closes, merges or is unlinked.
    pub pr_bases: Mutex<HashMap<String, String>>,
    /// Merged workspaces whose archive waited for a working agent.
    pub pending_archive: Mutex<HashSet<String>>,
}

/// The base branch of the workspace's open PR, when known.
pub fn pr_base(d: &Daemon, ws_id: &str) -> Option<String> {
    d.m3.git
        .pr_bases
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(ws_id)
        .cloned()
}

/// Records (or, with `None`, forgets) the base of the workspace's open PR.
pub fn set_pr_base(d: &Daemon, ws_id: &str, base: Option<String>) {
    let mut m = d.m3.git.pr_bases.lock().unwrap_or_else(|e| e.into_inner());
    match base.filter(|b| !b.is_empty()) {
        Some(b) => {
            m.insert(ws_id.to_owned(), b);
        }
        None => {
            m.remove(ws_id);
        }
    }
}

macro_rules! route {
    ($p:expr, $f:expr) => {
        match params($p) {
            Ok(p) => $f(p).await.and_then(to_value),
            Err(e) => Err(e),
        }
    };
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    // M4 git: every git method takes `repoId?` (a member of a project
    // workspace; protocols §6.4.2). Params without the field read it raw.
    let repo = crate::m4::git::member::repo_param(p);
    let repo = repo.as_deref();
    Some(match method {
        "workspace.diff" => route!(p, |p| diff::workspace_diff(d, p)),
        "workspace.diffTurn" => route!(p, |p| diff::diff_turn(d, p)),
        "workspace.createPr" => route!(p, |p| pr::create_pr(d, p)),
        "workspace.discardFiles" => route!(p, |p| diff::discard_files(d, p)),
        "workspace.mergeCheck" => {
            route!(p, |p: IdParams| async move {
                diff::merge_check(d, &p.id, repo).await
            })
        }
        "workspace.prReady" => route!(p, |p| pr::ready(d, p)),
        "workspace.prEdit" => route!(p, |p| pr::edit(d, p, repo)),
        "workspace.prAutoMerge" => route!(p, |p| pr::auto_merge(d, p)),
        "workspace.prApprove" => route!(p, |p| pr::approve(d, p, repo)),
        "workspace.prRequestReview" => route!(p, |p| pr::request_review(d, p, repo)),
        "workspace.prReviewerCandidates" => route!(p, |p| pr::reviewer_candidates(d, p, repo)),
        "workspace.prLink" => route!(p, |p: WorkspacePrLinkParams| async move {
            pr::link_pr_member(d, &p.id, p.repo_id.as_deref(), p.pr, PrProvenance::User).await
        }),
        "workspace.prUnlink" => {
            route!(
                p,
                |p: IdParams| async move { pr::unlink(d, &p.id, repo).await }
            )
        }
        "workspace.checkLogs" => route!(p, |p| pr::check_logs(d, p)),
        "workspace.rerunChecks" => {
            route!(p, |p: IdParams| async move {
                pr::rerun_checks(d, &p.id, repo).await
            })
        }
        "workspace.reviewThreads" => route!(p, |p: IdParams| async move {
            pr::review_threads(d, &p.id, repo).await
        }),
        "workspace.resolveThread" => route!(p, |p| pr::resolve_thread(d, p, repo)),
        "reviewComments.list" => route!(p, |p| comments::list_method(d, p)),
        "reviewComments.add" => route!(p, |p| comments::add_method(d, p)),
        "reviewComments.update" => route!(p, |p| comments::update_method(d, p)),
        "reviewComments.delete" => route!(p, |p| async move {
            comments::delete_method(d, p)
                .await
                .map(|()| serde_json::json!({}))
        }),
        "reviewComments.markSent" => route!(p, |p| async move {
            comments::mark_sent_method(d, p)
                .await
                .map(|()| serde_json::json!({}))
        }),
        "workspace.review" => route!(p, |p| review::review(d, p)),
        "workspace.suggestCommitMessage" => route!(p, |p: IdParams| async move {
            review::suggest_commit_message(d, &p.id, repo).await
        }),
        "github.authStatus" => auth::status(d).await.and_then(to_value),
        "github.setToken" => route!(p, |p| auth::set_token(d, p)),
        _ => return None,
    })
}

/// Unified diff text of a workspace (§4.6; agent's `GetWorkspaceDiff`), cut
/// at `max_bytes`.
pub async fn diff_text(
    d: &Arc<Daemon>,
    ws_id: &str,
    scope: DiffScope,
    paths: &[String],
    max_bytes: usize,
) -> ApiResult<String> {
    diff::diff_text(d, ws_id, scope, paths, max_bytes).await
}

/// Links a PR to a workspace (§4.6; agent's `LinkPullRequest`).
pub async fn link_pr(
    d: &Arc<Daemon>,
    ws_id: &str,
    pr: PrRef,
    provenance: PrProvenance,
) -> ApiResult<Workspace> {
    pr::link_pr(d, ws_id, pr, provenance).await
}

/// Queues a note the workspace's agent should see with the next message
/// (for example after files were discarded under it).
pub fn queue_context_note(d: &Daemon, ws_id: &str, note: String) {
    let mut n = d.m3.git.notes.lock().unwrap_or_else(|e| e.into_inner());
    let list = n.entry(ws_id.to_owned()).or_default();
    list.push(note);
    // Keep the newest few.
    let excess = list.len().saturating_sub(5);
    list.drain(..excess);
}

/// Takes the workspace's queued context notes (chat prepends them to the
/// next message it sends to the agent).
pub fn take_context_notes(d: &Daemon, ws_id: &str) -> Vec<String> {
    d.m3.git
        .notes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(ws_id)
        .unwrap_or_default()
}

pub fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![
        feat::PR_ACTIONS,
        feat::CHECK_LOGS,
        feat::RERUN_CHECKS,
        feat::REVIEW_THREADS,
        feat::REVIEW_COMMENTS,
        feat::DISCARD,
        feat::DIFF_OPTIONS,
        feat::MERGE_CHECK,
        feat::AGENT_REVIEW,
        feat::ARCHIVE_ON_MERGE,
        feat::GITHUB_AUTH,
    ]
}

pub fn start(d: &Arc<Daemon>) {
    watch::start(d);
    merge::start(d);
}

pub async fn shutdown(_d: &Arc<Daemon>) {}

/// `workspace:<id>` subscriptions: a new subscriber gets the current review
/// comments right away.
pub fn subscribed(d: &Arc<Daemon>, _client: &Arc<Client>, topics: &[Topic]) {
    for t in topics {
        if let Topic::Workspace(ws) = t {
            let (d, ws) = (d.clone(), ws.clone());
            tokio::spawn(async move { comments::publish(&d, &ws).await });
        }
    }
}

pub fn unsubscribed(_d: &Arc<Daemon>, _client: &Arc<Client>, _topics: &[Topic]) {}
