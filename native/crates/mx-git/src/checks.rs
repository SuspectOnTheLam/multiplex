//! PR checks beyond `gh pr view` (protocols.md §5.4.4): the extras of an
//! open PR from one GraphQL query (required checks, Actions run and job
//! ids, durations, deployments, reviewers, auto-merge, the merge queue,
//! the head repository), check logs and re-running failed jobs.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use mx_proto::ErrorReason;
use mx_proto::local::{CheckState, MergeMethod, PrCheck, PrStatus};
use mx_proto::m3::git::{
    AutoMerge, CheckLog, CheckLogSource, DeploymentState, MergeQueue, MergeQueueState,
    PrDeployment, PrReviewer, ReviewerState,
};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::gh::{gh_failure, parse_time, run_gh};
use crate::pr::GhConfig;

/// Default lines of a check log.
pub const DEFAULT_LOG_LINES: u32 = 1000;
/// The most lines a caller may ask for.
pub const MAX_LOG_LINES: u32 = 20_000;

const EXTRAS_QUERY: &str = r#"query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      isCrossRepository
      viewerDidAuthor
      headRepository { nameWithOwner }
      autoMergeRequest { enabledBy { login } mergeMethod }
      mergeQueueEntry { state position }
      latestOpinionatedReviews(first: 50) { nodes { state author { login avatarUrl } } }
      reviewRequests(first: 50) {
        nodes { requestedReviewer { __typename ... on User { login avatarUrl } ... on Team { slug } } }
      }
      commits(last: 1) { nodes { commit {
        deployments(first: 20, orderBy: {field: CREATED_AT, direction: DESC}) {
          nodes { environment state updatedAt latestStatus { state environmentUrl updatedAt } }
        }
        statusCheckRollup { contexts(first: 100) { pageInfo { hasNextPage endCursor } nodes {
          __typename
          ... on CheckRun { name databaseId startedAt completedAt isRequired(pullRequestNumber: $number)
                            checkSuite { workflowRun { databaseId workflow { name } } } }
          ... on StatusContext { context isRequired(pullRequestNumber: $number) }
        } } }
      } } }
    }
  }
}"#;

/// The next pages of the head commit's check contexts (M4 L13).
const CONTEXTS_QUERY: &str = r#"query($owner: String!, $name: String!, $number: Int!, $after: String!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      commits(last: 1) { nodes { commit {
        statusCheckRollup { contexts(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes {
          __typename
          ... on CheckRun { name databaseId startedAt completedAt isRequired(pullRequestNumber: $number)
                            checkSuite { workflowRun { databaseId workflow { name } } } }
          ... on StatusContext { context isRequired(pullRequestNumber: $number) }
        } } }
      } } }
    }
  }
}"#;

/// Check contexts read per PR, at most (10 pages of 100).
pub const MAX_CHECK_CONTEXTS: usize = 1000;
const CONTEXTS_PAGE: usize = 100;

/// What [`pr_extras`] adds to a [`PrStatus`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrExtras {
    pub auto_merge: Option<AutoMerge>,
    pub merge_queue: Option<MergeQueue>,
    pub reviewers: Vec<PrReviewer>,
    pub deployments: Vec<PrDeployment>,
    pub head_repository: Option<String>,
    pub viewer_did_author: Option<bool>,
    /// Per (workflow name, check name): required, Actions run id, job id.
    /// Two workflows may each have a job called `test`, so the name alone
    /// is not a key. Status contexts have no workflow (`""`).
    pub checks: HashMap<(String, String), CheckExtra>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CheckExtra {
    pub required: Option<bool>,
    pub run_id: Option<u64>,
    pub job_id: Option<u64>,
}

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for k in path {
        cur = cur.get(*k)?;
    }
    cur.as_str()
}

fn nodes<'a>(v: &'a Value, path: &[&str]) -> Vec<&'a Value> {
    let mut cur = v;
    for k in path {
        match cur.get(*k) {
            Some(n) => cur = n,
            None => return Vec::new(),
        }
    }
    cur.get("nodes")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

fn merge_method(s: &str) -> MergeMethod {
    match s {
        "REBASE" => MergeMethod::Rebase,
        "MERGE" => MergeMethod::Merge,
        _ => MergeMethod::Squash,
    }
}

/// Parses the GraphQL answer of the extras query (`{"data": …}` or the
/// `pullRequest` object itself).
pub fn parse_extras(v: &Value) -> PrExtras {
    let pr = v
        .pointer("/data/repository/pullRequest")
        .or_else(|| v.pointer("/repository/pullRequest"))
        .unwrap_or(v);
    let mut x = PrExtras::default();
    if let Some(a) = pr.get("autoMergeRequest").filter(|a| a.is_object()) {
        x.auto_merge = Some(AutoMerge {
            enabled_by: s(a, &["enabledBy", "login"]).map(str::to_owned),
            method: merge_method(s(a, &["mergeMethod"]).unwrap_or("")),
        });
    }
    if let Some(q) = pr.get("mergeQueueEntry").filter(|q| q.is_object()) {
        let state = match s(q, &["state"]).unwrap_or("") {
            "QUEUED" => MergeQueueState::Queued,
            "AWAITING_CHECKS" => MergeQueueState::AwaitingChecks,
            "MERGEABLE" => MergeQueueState::Mergeable,
            "LOCKED" => MergeQueueState::Locked,
            _ => MergeQueueState::Blocked,
        };
        x.merge_queue = Some(MergeQueue {
            state,
            position: q
                .get("position")
                .and_then(Value::as_u64)
                .and_then(|p| u32::try_from(p).ok()),
        });
    }
    x.viewer_did_author = pr.get("viewerDidAuthor").and_then(Value::as_bool);
    if pr.get("isCrossRepository").and_then(Value::as_bool) == Some(true) {
        x.head_repository = s(pr, &["headRepository", "nameWithOwner"]).map(str::to_owned);
    }
    // Reviewers: their latest opinionated review, then pending requests.
    for r in nodes(pr, &["latestOpinionatedReviews"]) {
        let Some(login) = s(r, &["author", "login"]) else {
            continue;
        };
        let state = match s(r, &["state"]).unwrap_or("") {
            "APPROVED" => ReviewerState::Approved,
            "CHANGES_REQUESTED" => ReviewerState::ChangesRequested,
            "DISMISSED" => ReviewerState::Dismissed,
            "PENDING" => ReviewerState::Pending,
            _ => ReviewerState::Commented,
        };
        x.reviewers.push(PrReviewer {
            login: login.to_owned(),
            avatar_url: s(r, &["author", "avatarUrl"]).map(str::to_owned),
            state,
        });
    }
    for r in nodes(pr, &["reviewRequests"]) {
        let who = r.get("requestedReviewer").unwrap_or(&Value::Null);
        let login = s(who, &["login"]).or_else(|| s(who, &["slug"]));
        let Some(login) = login else { continue };
        // A re-requested reviewer shows as pending again.
        x.reviewers.retain(|p| p.login != login);
        x.reviewers.push(PrReviewer {
            login: login.to_owned(),
            avatar_url: s(who, &["avatarUrl"]).map(str::to_owned),
            state: ReviewerState::Pending,
        });
    }
    let commit = nodes(pr, &["commits"])
        .first()
        .and_then(|n| n.get("commit"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut seen_env = BTreeSet::new();
    for dep in nodes(&commit, &["deployments"]) {
        let env = s(dep, &["environment"]).unwrap_or("").to_owned();
        if env.is_empty() || !seen_env.insert(env.clone()) {
            continue;
        }
        let raw = s(dep, &["latestStatus", "state"])
            .or_else(|| s(dep, &["state"]))
            .unwrap_or("");
        let state = match raw {
            "SUCCESS" | "ACTIVE" => DeploymentState::Success,
            "FAILURE" => DeploymentState::Failure,
            "ERROR" => DeploymentState::Error,
            "INACTIVE" | "DESTROYED" => DeploymentState::Inactive,
            _ => DeploymentState::Pending,
        };
        let updated = s(dep, &["latestStatus", "updatedAt"])
            .or_else(|| s(dep, &["updatedAt"]))
            .and_then(parse_time)
            .unwrap_or(0);
        x.deployments.push(PrDeployment {
            environment: env,
            state,
            url: s(dep, &["latestStatus", "environmentUrl"])
                .filter(|u| !u.is_empty())
                .map(str::to_owned),
            updated_at: updated,
        });
    }
    add_contexts(&mut x, &commit);
    x
}

/// Adds the check contexts of a commit node to `x`.
fn add_contexts(x: &mut PrExtras, commit: &Value) {
    for c in nodes(commit, &["statusCheckRollup", "contexts"]) {
        let name = s(c, &["name"]).or_else(|| s(c, &["context"]));
        let Some(name) = name else { continue };
        let workflow = s(c, &["checkSuite", "workflowRun", "workflow", "name"]).unwrap_or("");
        x.checks.insert(
            (workflow.to_owned(), name.to_owned()),
            CheckExtra {
                required: c.get("isRequired").and_then(Value::as_bool),
                run_id: c
                    .pointer("/checkSuite/workflowRun/databaseId")
                    .and_then(Value::as_u64),
                job_id: c.get("databaseId").and_then(Value::as_u64),
            },
        );
    }
}

/// The head commit node of an extras or contexts answer.
fn head_commit(v: &Value) -> Value {
    let pr = v
        .pointer("/data/repository/pullRequest")
        .or_else(|| v.pointer("/repository/pullRequest"))
        .unwrap_or(v);
    nodes(pr, &["commits"])
        .first()
        .and_then(|n| n.get("commit"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// The cursor of the next contexts page, when GitHub has more (M4 L13).
pub fn next_contexts_cursor(v: &Value) -> Option<String> {
    let info = head_commit(v)
        .pointer("/statusCheckRollup/contexts/pageInfo")?
        .clone();
    if info.get("hasNextPage").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    info.get("endCursor")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_owned)
}

/// Adds one follow-up contexts page (an answer of the contexts query).
pub fn add_contexts_page(x: &mut PrExtras, v: &Value) {
    add_contexts(x, &head_commit(v));
}

/// Fills a [`PrStatus`]'s M3 fields from [`PrExtras`], and each check's
/// duration from its times. A check's extra is found by (workflow, name),
/// else by name when only one check has it; an Actions check's run and job
/// ids come from its details URL first, which names the job exactly.
pub fn apply_extras(pr: &mut PrStatus, x: PrExtras) {
    pr.auto_merge = x.auto_merge;
    pr.merge_queue = x.merge_queue;
    pr.reviewers = x.reviewers;
    pr.deployments = x.deployments;
    pr.head_repository = x.head_repository;
    pr.viewer_did_author = x.viewer_did_author;
    for c in &mut pr.checks {
        let key = (c.workflow.clone().unwrap_or_default(), c.name.clone());
        let extra = x.checks.get(&key).copied().or_else(|| {
            let mut same = x.checks.iter().filter(|((_, n), _)| *n == c.name);
            match (same.next(), same.next()) {
                (Some((_, e)), None) => Some(*e),
                _ => None,
            }
        });
        if let Some(e) = extra {
            c.required = e.required;
            c.run_id = e.run_id;
            c.job_id = e.job_id;
        }
        if let Some((run, job)) = c.url.as_deref().and_then(actions_ids_from_url) {
            c.run_id = Some(run);
            c.job_id = Some(job);
        }
    }
    fill_durations(&mut pr.checks);
}

/// `…/actions/runs/<run>/job/<job>` → (run, job).
pub fn actions_ids_from_url(url: &str) -> Option<(u64, u64)> {
    let path = url.split(['?', '#']).next()?;
    let mut it = path.split('/').skip_while(|p| *p != "runs");
    it.next()?;
    let run = it.next()?.parse().ok()?;
    if it.next()? != "job" {
        return None;
    }
    let job = it.next()?.parse().ok()?;
    Some((run, job))
}

/// `durationMs` from `startedAt` / `completedAt` where both are known.
pub fn fill_durations(checks: &mut [PrCheck]) {
    for c in checks {
        if let (Some(a), Some(b)) = (c.started_at, c.completed_at)
            && b >= a
        {
            c.duration_ms = u64::try_from(b - a).ok();
        }
    }
}

/// The extras of PR `number` (one GraphQL call).
pub fn pr_extras(cwd: &Path, number: u64, gh: &GhConfig) -> Result<PrExtras> {
    let n = format!("number={number}");
    let q = format!("query={EXTRAS_QUERY}");
    let out = run_gh(
        cwd,
        gh,
        &[
            "api",
            "graphql",
            "-F",
            "owner={owner}",
            "-F",
            "name={repo}",
            "-F",
            &n,
            "-f",
            &q,
        ],
    )?;
    if !out.success() {
        return Err(gh_failure("api graphql", &out));
    }
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Unexpected(format!("gh api graphql JSON: {e}")))?;
    let mut x = parse_extras(&v);
    // M4 L13: the rest of the check contexts, 100 per page, up to 1,000.
    let mut cursor = next_contexts_cursor(&v);
    let mut read = CONTEXTS_PAGE;
    while let Some(after) = cursor.take() {
        if read >= MAX_CHECK_CONTEXTS {
            break;
        }
        let a = format!("after={after}");
        let q = format!("query={CONTEXTS_QUERY}");
        let out = run_gh(
            cwd,
            gh,
            &[
                "api",
                "graphql",
                "-F",
                "owner={owner}",
                "-F",
                "name={repo}",
                "-F",
                &n,
                "-f",
                &a,
                "-f",
                &q,
            ],
        )?;
        if !out.success() {
            // The pages read so far stand; later checks lose their extras.
            break;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else {
            break;
        };
        add_contexts_page(&mut x, &v);
        cursor = next_contexts_cursor(&v);
        read += CONTEXTS_PAGE;
    }
    Ok(x)
}

/// The last `max_lines` lines of `text`, and whether lines were cut.
pub fn tail_lines(text: &str, max_lines: usize) -> (String, bool) {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines {
        return (text.trim_end().to_owned(), false);
    }
    (lines[lines.len() - max_lines..].join("\n"), true)
}

/// Strips the `<job>\t<step>\t<timestamp> ` prefix `gh run view --log`
/// puts on every line, keeping the message.
pub fn clean_actions_log(text: &str) -> String {
    text.lines()
        .map(|l| {
            let mut parts = l.splitn(3, '\t');
            match (parts.next(), parts.next(), parts.next()) {
                (Some(_), Some(_), Some(rest)) => {
                    // "2025-01-02T03:04:05.1234567Z message"
                    match rest.split_once(' ') {
                        Some((ts, msg)) if ts.len() >= 20 && ts.ends_with('Z') => msg,
                        _ => rest,
                    }
                }
                _ => l,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The log of one check: the failed steps of its Actions job (all steps
/// when none failed), else the check run's annotations, else nothing but
/// its link.
pub fn check_log(cwd: &Path, check: &PrCheck, max_lines: u32, gh: &GhConfig) -> Result<CheckLog> {
    let max = max_lines.clamp(1, MAX_LOG_LINES) as usize;
    if let (Some(run), Some(job)) = (check.run_id, check.job_id) {
        let (run, job) = (run.to_string(), job.to_string());
        let mut text = String::new();
        for flag in ["--log-failed", "--log"] {
            let out = run_gh(cwd, gh, &["run", "view", &run, "--job", &job, flag])?;
            if !out.success() {
                return Err(gh_failure("run view", &out));
            }
            text = clean_actions_log(&String::from_utf8_lossy(&out.stdout));
            if !text.trim().is_empty() {
                break;
            }
        }
        let (text, truncated) = tail_lines(&text, max);
        return Ok(CheckLog {
            text,
            truncated,
            source: CheckLogSource::Actions,
            url: check.url.clone(),
            job_name: Some(check.name.clone()),
        });
    }
    if let Some(id) = check.job_id {
        let path = format!("repos/{{owner}}/{{repo}}/check-runs/{id}/annotations");
        let out = run_gh(cwd, gh, &["api", &path])?;
        if !out.success() {
            return Err(gh_failure("api annotations", &out));
        }
        let v: Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| Error::Unexpected(format!("annotations JSON: {e}")))?;
        let text = format_annotations(&v);
        let (text, truncated) = tail_lines(&text, max);
        return Ok(CheckLog {
            source: if text.is_empty() {
                CheckLogSource::None
            } else {
                CheckLogSource::Annotations
            },
            text,
            truncated,
            url: check.url.clone(),
            job_name: Some(check.name.clone()),
        });
    }
    Ok(CheckLog {
        text: String::new(),
        truncated: false,
        source: CheckLogSource::None,
        url: check.url.clone(),
        job_name: Some(check.name.clone()),
    })
}

/// Check-run annotations as `path:line: level: message` lines.
pub fn format_annotations(v: &Value) -> String {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|n| {
                    let path = n.get("path").and_then(Value::as_str).unwrap_or("");
                    let line = n.get("start_line").and_then(Value::as_u64).unwrap_or(0);
                    let level = n
                        .get("annotation_level")
                        .and_then(Value::as_str)
                        .unwrap_or("notice");
                    let msg = n.get("message").and_then(Value::as_str).unwrap_or("");
                    if path.is_empty() {
                        format!("{level}: {msg}")
                    } else {
                        format!("{path}:{line}: {level}: {msg}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// The Actions runs with a failed or cancelled check, once each.
pub fn failed_runs(checks: &[PrCheck]) -> Vec<u64> {
    let mut runs: Vec<u64> = checks
        .iter()
        .filter(|c| matches!(c.state, CheckState::Failure | CheckState::Cancelled))
        .filter_map(|c| c.run_id)
        .collect();
    runs.sort_unstable();
    runs.dedup();
    runs
}

/// `gh run rerun <run> --failed` for each run; returns how many reran.
pub fn rerun_failed(cwd: &Path, runs: &[u64], gh: &GhConfig) -> Result<u32> {
    let mut n = 0;
    for run in runs {
        let r = run.to_string();
        let out = run_gh(cwd, gh, &["run", "rerun", &r, "--failed"])?;
        if !out.success() {
            let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
            // A run already re-running is not a failure.
            if all.contains("cannot be rerun") && all.contains("already") {
                continue;
            }
            if n == 0 {
                return Err(gh_failure("run rerun", &out));
            }
            return Err(Error::op(
                ErrorReason::GhFailed,
                Some("failed"),
                format!("re-ran {n} run(s), then gh run rerun failed"),
                Some(all),
            ));
        }
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extras_mapping() {
        let v = json!({"data": {"repository": {"pullRequest": {
            "isCrossRepository": true,
            "headRepository": {"nameWithOwner": "fork/r"},
            "autoMergeRequest": {"enabledBy": {"login": "ann"}, "mergeMethod": "SQUASH"},
            "mergeQueueEntry": {"state": "AWAITING_CHECKS", "position": 2},
            "latestOpinionatedReviews": {"nodes": [
                {"state": "APPROVED", "author": {"login": "bob", "avatarUrl": "https://a/b"}},
                {"state": "CHANGES_REQUESTED", "author": {"login": "cy"}}
            ]},
            "reviewRequests": {"nodes": [
                {"requestedReviewer": {"__typename": "User", "login": "cy"}},
                {"requestedReviewer": {"__typename": "Team", "slug": "core"}}
            ]},
            "commits": {"nodes": [{"commit": {
                "deployments": {"nodes": [
                    {"environment": "preview", "state": "ACTIVE", "updatedAt": "2025-01-02T03:04:05Z",
                     "latestStatus": {"state": "SUCCESS", "environmentUrl": "https://p", "updatedAt": "2025-01-02T03:04:05Z"}},
                    {"environment": "preview", "state": "INACTIVE"}
                ]},
                "statusCheckRollup": {"contexts": {"nodes": [
                    {"__typename": "CheckRun", "name": "build", "databaseId": 11, "isRequired": true,
                     "checkSuite": {"workflowRun": {"databaseId": 5}}},
                    {"__typename": "StatusContext", "context": "legacy", "isRequired": false}
                ]}}
            }}]}
        }}}});
        let x = parse_extras(&v);
        assert_eq!(x.head_repository.as_deref(), Some("fork/r"));
        assert_eq!(
            x.auto_merge,
            Some(AutoMerge {
                enabled_by: Some("ann".into()),
                method: MergeMethod::Squash
            })
        );
        assert_eq!(
            x.merge_queue,
            Some(MergeQueue {
                state: MergeQueueState::AwaitingChecks,
                position: Some(2)
            })
        );
        let r: Vec<_> = x
            .reviewers
            .iter()
            .map(|r| (r.login.as_str(), r.state))
            .collect();
        assert_eq!(
            r,
            vec![
                ("bob", ReviewerState::Approved),
                ("cy", ReviewerState::Pending),
                ("core", ReviewerState::Pending)
            ]
        );
        assert_eq!(x.deployments.len(), 1);
        assert_eq!(x.deployments[0].state, DeploymentState::Success);
        assert_eq!(x.deployments[0].url.as_deref(), Some("https://p"));
        let key = |w: &str, n: &str| (w.to_owned(), n.to_owned());
        assert_eq!(
            x.checks[&key("", "build")],
            CheckExtra {
                required: Some(true),
                run_id: Some(5),
                job_id: Some(11)
            }
        );
        assert_eq!(x.checks[&key("", "legacy")].required, Some(false));
        // Nothing at all: defaults.
        assert_eq!(parse_extras(&json!({})), PrExtras::default());
    }

    fn check(name: &str, workflow: &str, url: Option<&str>) -> PrCheck {
        PrCheck {
            name: name.into(),
            workflow: Some(workflow.into()),
            state: CheckState::Failure,
            url: url.map(str::to_owned),
            started_at: None,
            completed_at: None,
            required: None,
            run_id: None,
            job_id: None,
            duration_ms: None,
        }
    }

    #[test]
    fn same_named_jobs_of_two_workflows() {
        let v = json!({"commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"nodes": [
            {"__typename": "CheckRun", "name": "test", "databaseId": 1, "isRequired": true,
             "checkSuite": {"workflowRun": {"databaseId": 10, "workflow": {"name": "CI"}}}},
            {"__typename": "CheckRun", "name": "test", "databaseId": 2, "isRequired": false,
             "checkSuite": {"workflowRun": {"databaseId": 20, "workflow": {"name": "Nightly"}}}},
            {"__typename": "CheckRun", "name": "lint", "databaseId": 3,
             "checkSuite": {"workflowRun": {"databaseId": 30, "workflow": {"name": "CI"}}}}
        ]}}}}]}, "viewerDidAuthor": true});
        let x = parse_extras(&v);
        let mut pr = crate::gh::parse_pr_view(&json!({"number": 1}), Vec::new()).unwrap();
        pr.checks = vec![
            check("test", "Nightly", None),
            check("test", "CI", None),
            // gh named the workflow differently: the unique name still matches.
            check("lint", "", None),
            // The details URL names the job exactly.
            check(
                "ext",
                "X",
                Some("https://github.com/o/r/actions/runs/40/job/4?pr=1"),
            ),
        ];
        apply_extras(&mut pr, x);
        let ids: Vec<_> = pr
            .checks
            .iter()
            .map(|c| (c.run_id, c.job_id, c.required))
            .collect();
        assert_eq!(
            ids,
            vec![
                (Some(20), Some(2), Some(false)),
                (Some(10), Some(1), Some(true)),
                (Some(30), Some(3), None),
                (Some(40), Some(4), None),
            ]
        );
        assert_eq!(pr.viewer_did_author, Some(true));
        assert_eq!(actions_ids_from_url("https://x/1"), None);
    }

    #[test]
    fn logs_are_cleaned_and_cut() {
        let raw = "build\tRun tests\t2025-01-02T03:04:05.1234567Z error: boom\nbuild\tRun tests\t2025-01-02T03:04:06.0000000Z done";
        assert_eq!(clean_actions_log(raw), "error: boom\ndone");
        assert_eq!(clean_actions_log("plain"), "plain");
        let (t, cut) = tail_lines("a\nb\nc", 2);
        assert_eq!((t.as_str(), cut), ("b\nc", true));
        let (t, cut) = tail_lines("a\nb\n", 5);
        assert_eq!((t.as_str(), cut), ("a\nb", false));
    }

    #[test]
    fn annotations_and_failed_runs() {
        let v = json!([{"path": "src/a.rs", "start_line": 3, "annotation_level": "failure", "message": "bad"},
                       {"message": "general"}]);
        assert_eq!(
            format_annotations(&v),
            "src/a.rs:3: failure: bad\nnotice: general"
        );
        let c = |state, run| PrCheck {
            name: "x".into(),
            workflow: None,
            state,
            url: None,
            started_at: Some(1000),
            completed_at: Some(3500),
            required: None,
            run_id: run,
            job_id: None,
            duration_ms: None,
        };
        let mut checks = vec![
            c(CheckState::Failure, Some(9)),
            c(CheckState::Failure, Some(9)),
            c(CheckState::Cancelled, Some(4)),
            c(CheckState::Success, Some(1)),
            c(CheckState::Failure, None),
        ];
        assert_eq!(failed_runs(&checks), vec![4, 9]);
        fill_durations(&mut checks);
        assert_eq!(checks[0].duration_ms, Some(2500));
    }
}
