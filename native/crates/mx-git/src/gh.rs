//! GitHub through the `gh` CLI for the M2 PR card (protocols.md
//! `workspace.prStatus`, `workspace.mergePr`): `gh pr view` with checks,
//! the repository's allowed merge methods, `gh pr merge`.

use std::path::Path;

use mx_proto::ErrorReason;
use mx_proto::local::{CheckState, MergeMethod, PrCheck, PrStatus};
use mx_proto::{ChecksSummary, Mergeable, PrState, ReviewDecision};
use serde_json::Value;

use crate::cmd::{Cmd, Output};
use crate::error::{Error, Result, summarize};
use crate::pr::GhConfig;
use crate::repo::check_rev;

/// The `--json` fields `pr_view` asks for.
pub const PR_VIEW_FIELDS: &str = "number,url,title,state,isDraft,baseRefName,headRefName,headRefOid,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup,additions,deletions,updatedAt";

/// Runs `gh <args>` in `cwd` with gh's non-interactive environment.
/// `GH_MISSING` when gh cannot be found; a timeout is `GH_FAILED`.
pub fn run_gh(cwd: &Path, gh: &GhConfig, args: &[&str]) -> Result<Output> {
    let program = gh.locate()?;
    let mut cmd = Cmd::new(&program, cwd);
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .timeout(gh.timeout);
    for (k, v) in &gh.env {
        cmd.env(k, v);
    }
    match cmd.output() {
        Ok(out) => Ok(out),
        Err(Error::Timeout { .. }) => Err(Error::op(
            ErrorReason::GhFailed,
            Some("network"),
            format!("gh {} timed out", args.first().unwrap_or(&"")),
            None,
        )),
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Err(Error::GhMissing)
        }
        Err(e) => Err(Error::GhFailed {
            message: e.to_string(),
        }),
    }
}

/// Whether gh's output says it is not signed in.
pub fn is_auth_error(text: &str) -> bool {
    let s = text.to_ascii_lowercase();
    s.contains("gh auth login")
        || s.contains("not logged into")
        || s.contains("not logged in")
        || s.contains("authentication required")
        || s.contains("bad credentials")
        || s.contains("http 401")
}

pub(crate) fn gh_failure(what: &str, out: &Output) -> Error {
    let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
    if is_auth_error(&all) {
        return Error::op(
            ErrorReason::GhFailed,
            Some("auth"),
            "the GitHub CLI is not signed in; run `gh auth login`",
            Some(all),
        );
    }
    Error::op(
        ErrorReason::GhFailed,
        Some("failed"),
        format!("gh {what} failed: {}", summarize(&all)),
        Some(all),
    )
}

/// Parses an RFC 3339 UTC-or-offset timestamp (`2025-01-02T03:04:05Z`,
/// fractional seconds allowed) into ms since the epoch.
pub fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() < 19 || s.starts_with("0001-") {
        return None;
    }
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let mut rest = &s[19..];
    let mut ms = 0i64;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits: String = frac.chars().take_while(|c| c.is_ascii_digit()).collect();
        rest = &frac[digits.len()..];
        let padded = format!("{digits:0<3}");
        ms = padded[..3].parse().ok()?;
    }
    let offset_min = match rest {
        "" | "Z" | "z" => 0,
        o if o.len() == 6 => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            sign * (o[1..3].parse::<i64>().ok()? * 60 + o[4..6].parse::<i64>().ok()?)
        }
        _ => return None,
    };
    // Days from civil (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = mo;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + h * 3600 + mi * 60 + sec - offset_min * 60;
    Some(secs * 1000 + ms)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// One entry of `statusCheckRollup` (a CheckRun or a StatusContext).
pub fn parse_check(v: &Value) -> PrCheck {
    let is_status = str_of(v, "__typename") == "StatusContext" || v.get("context").is_some();
    if is_status {
        let state = match str_of(v, "state") {
            "SUCCESS" => CheckState::Success,
            "FAILURE" | "ERROR" => CheckState::Failure,
            _ => CheckState::Pending,
        };
        return PrCheck {
            name: str_of(v, "context").to_owned(),
            workflow: None,
            state,
            url: Some(str_of(v, "targetUrl").to_owned()).filter(|u| !u.is_empty()),
            started_at: parse_time(str_of(v, "startedAt")),
            completed_at: None,
            required: None,
            run_id: None,
            job_id: None,
            duration_ms: None,
        };
    }
    let state = if str_of(v, "status") != "COMPLETED" && !str_of(v, "status").is_empty() {
        CheckState::Pending
    } else {
        match str_of(v, "conclusion") {
            "SUCCESS" => CheckState::Success,
            "FAILURE" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE" => CheckState::Failure,
            "CANCELLED" => CheckState::Cancelled,
            "SKIPPED" => CheckState::Skipped,
            "NEUTRAL" | "STALE" => CheckState::Neutral,
            _ => CheckState::Pending,
        }
    };
    PrCheck {
        name: str_of(v, "name").to_owned(),
        workflow: Some(str_of(v, "workflowName").to_owned()).filter(|w| !w.is_empty()),
        state,
        url: Some(str_of(v, "detailsUrl").to_owned()).filter(|u| !u.is_empty()),
        started_at: parse_time(str_of(v, "startedAt")),
        completed_at: parse_time(str_of(v, "completedAt")),
        required: None,
        run_id: None,
        job_id: None,
        duration_ms: None,
    }
}

/// Rolls checks up: any failure or cancellation → failing; else any pending
/// → pending; else passing; none at all → none.
pub fn summarize_checks(checks: &[PrCheck]) -> ChecksSummary {
    if checks.is_empty() {
        ChecksSummary::None
    } else if checks
        .iter()
        .any(|c| matches!(c.state, CheckState::Failure | CheckState::Cancelled))
    {
        ChecksSummary::Failing
    } else if checks.iter().any(|c| c.state == CheckState::Pending) {
        ChecksSummary::Pending
    } else {
        ChecksSummary::Passing
    }
}

/// Builds a [`PrStatus`] from `gh pr view --json` output.
pub fn parse_pr_view(v: &Value, allowed: Vec<MergeMethod>) -> Result<PrStatus> {
    let number = v
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::Unexpected(format!("gh pr view printed no number: {v}")))?;
    let draft = v.get("isDraft").and_then(Value::as_bool).unwrap_or(false);
    let state = match str_of(v, "state") {
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        _ if draft => PrState::Draft,
        _ => PrState::Open,
    };
    let mergeable = match str_of(v, "mergeable") {
        "MERGEABLE" => Mergeable::Mergeable,
        "CONFLICTING" => Mergeable::Conflicting,
        _ => Mergeable::Unknown,
    };
    let review_decision = match str_of(v, "reviewDecision") {
        "APPROVED" => Some(ReviewDecision::Approved),
        "CHANGES_REQUESTED" => Some(ReviewDecision::ChangesRequested),
        "REVIEW_REQUIRED" => Some(ReviewDecision::ReviewRequired),
        _ => None,
    };
    let checks: Vec<PrCheck> = v
        .get("statusCheckRollup")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(parse_check).collect())
        .unwrap_or_default();
    Ok(PrStatus {
        number,
        url: str_of(v, "url").to_owned(),
        title: str_of(v, "title").to_owned(),
        state,
        base: str_of(v, "baseRefName").to_owned(),
        head: str_of(v, "headRefName").to_owned(),
        head_sha: str_of(v, "headRefOid").to_owned(),
        mergeable,
        merge_state: Some(str_of(v, "mergeStateStatus").to_owned()).filter(|s| !s.is_empty()),
        review_decision,
        checks_summary: summarize_checks(&checks),
        checks,
        allowed_merge_methods: allowed,
        additions: v.get("additions").and_then(Value::as_u64).unwrap_or(0),
        deletions: v.get("deletions").and_then(Value::as_u64).unwrap_or(0),
        updated_at: parse_time(str_of(v, "updatedAt")).unwrap_or(0),
        // M3 fields are filled by git's richer queries.
        auto_merge: None,
        merge_queue: None,
        reviewers: Vec::new(),
        deployments: Vec::new(),
        head_repository: None,
        viewer_did_author: None,
    })
}

/// `gh pr view <branch> --json …`: the branch's PR, or `None` when it has
/// none. `allowed` fills `allowedMergeMethods`.
pub fn pr_view(
    cwd: &Path,
    branch: &str,
    allowed: Vec<MergeMethod>,
    gh: &GhConfig,
) -> Result<Option<PrStatus>> {
    check_rev(branch)?;
    let out = run_gh(cwd, gh, &["pr", "view", branch, "--json", PR_VIEW_FIELDS])?;
    if !out.success() {
        let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
        if all.contains("no pull requests found")
            || all.contains("Could not resolve to a PullRequest")
        {
            return Ok(None);
        }
        return Err(gh_failure("pr view", &out));
    }
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Unexpected(format!("gh pr view JSON: {e}")))?;
    parse_pr_view(&v, allowed).map(Some)
}

/// The merge methods the repository allows, preferred first (squash >
/// rebase > merge): `gh repo view --json squashMergeAllowed,…`.
pub fn allowed_merge_methods(cwd: &Path, gh: &GhConfig) -> Result<Vec<MergeMethod>> {
    let out = run_gh(
        cwd,
        gh,
        &[
            "repo",
            "view",
            "--json",
            "squashMergeAllowed,rebaseMergeAllowed,mergeCommitAllowed",
        ],
    )?;
    if !out.success() {
        return Err(gh_failure("repo view", &out));
    }
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Unexpected(format!("gh repo view JSON: {e}")))?;
    let on = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    let mut m = Vec::new();
    if on("squashMergeAllowed") {
        m.push(MergeMethod::Squash);
    }
    if on("rebaseMergeAllowed") {
        m.push(MergeMethod::Rebase);
    }
    if on("mergeCommitAllowed") {
        m.push(MergeMethod::Merge);
    }
    Ok(m)
}

/// `gh pr merge <number> --<method> --match-head-commit <sha>`. With
/// `delete_remote_branch`, the PR's head branch is then deleted on GitHub
/// only (`gh api -X DELETE …/git/refs/heads/<branch>`), never the local
/// branch, which stays until the workspace is archived. Errors: `GH_FAILED`
/// with `kind` `headMismatch`, `notMergeable`, `auth` or `failed`.
pub fn pr_merge(
    cwd: &Path,
    number: u64,
    method: MergeMethod,
    head_sha: &str,
    delete_remote_branch: Option<&str>,
    gh: &GhConfig,
) -> Result<()> {
    check_rev(head_sha)?;
    let n = number.to_string();
    let m = format!("--{}", method.as_str());
    let out = run_gh(
        cwd,
        gh,
        &["pr", "merge", &n, &m, "--match-head-commit", head_sha],
    )?;
    if !out.success() {
        let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
        let lower = all.to_ascii_lowercase();
        if is_auth_error(&all) {
            return Err(gh_failure("pr merge", &out));
        }
        let kind = if lower.contains("head branch was modified")
            || lower.contains("head commit")
            || lower.contains("match-head-commit")
        {
            "headMismatch"
        } else if lower.contains("not mergeable")
            || lower.contains("merge conflict")
            || lower.contains("is not mergeable")
            || lower.contains("required status check")
            || lower.contains("base branch policy")
            || lower.contains("review required")
        {
            "notMergeable"
        } else {
            "failed"
        };
        return Err(Error::op(
            ErrorReason::GhFailed,
            Some(kind),
            format!("gh pr merge failed: {}", summarize(&all)),
            Some(all),
        ));
    }
    if let Some(branch) = delete_remote_branch {
        check_rev(branch)?;
        let path = format!("repos/{{owner}}/{{repo}}/git/refs/heads/{branch}");
        let out = run_gh(cwd, gh, &["api", "--method", "DELETE", &path])?;
        if !out.success() && !out.stderr.contains("Reference does not exist") {
            return Err(Error::op(
                ErrorReason::GhFailed,
                Some("failed"),
                format!(
                    "the PR was merged, but its branch could not be deleted: {}",
                    summarize(&out.stderr)
                ),
                Some(out.stderr.clone()),
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// M3 git: PR actions (protocols.md §5.4.4)

/// `gh pr view <number|url> --json …` for a PR given by number or URL
/// (`workspace.prLink`); `NOT_FOUND` when GitHub has no such PR.
pub fn pr_view_ref(
    cwd: &Path,
    pr: &str,
    allowed: Vec<MergeMethod>,
    gh: &GhConfig,
) -> Result<PrStatus> {
    let pr = pr.trim();
    let is_url = pr.starts_with("https://") || pr.starts_with("http://");
    if pr.is_empty() || (!is_url && !pr.chars().all(|c| c.is_ascii_digit())) {
        return Err(Error::InvalidName {
            kind: "pull request",
            name: pr.to_owned(),
        });
    }
    let out = run_gh(cwd, gh, &["pr", "view", pr, "--json", PR_VIEW_FIELDS])?;
    if !out.success() {
        let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
        if all.contains("Could not resolve to a PullRequest")
            || all.contains("no pull requests found")
        {
            return Err(Error::not_found(format!("pull request {pr}")));
        }
        return Err(gh_failure("pr view", &out));
    }
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Unexpected(format!("gh pr view JSON: {e}")))?;
    parse_pr_view(&v, allowed)
}

fn run_ok(cwd: &Path, gh: &GhConfig, what: &str, args: &[&str]) -> Result<Output> {
    let out = run_gh(cwd, gh, args)?;
    if !out.success() {
        return Err(gh_failure(what, &out));
    }
    Ok(out)
}

/// The body of PR `number` (`gh pr view <n> --json body`). M4 git: stacked
/// and multi-repo PRs keep a managed block in it.
pub fn pr_body(cwd: &Path, number: u64, gh: &GhConfig) -> Result<String> {
    let n = number.to_string();
    let out = run_ok(cwd, gh, "pr view", &["pr", "view", &n, "--json", "body"])?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Unexpected(format!("gh pr view JSON: {e}")))?;
    Ok(v.get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned())
}

/// `gh pr ready <n>` (or `--undo` to turn it back into a draft).
pub fn pr_ready(cwd: &Path, number: u64, ready: bool, gh: &GhConfig) -> Result<()> {
    let n = number.to_string();
    let mut args = vec!["pr", "ready", n.as_str()];
    if !ready {
        args.push("--undo");
    }
    run_ok(cwd, gh, "pr ready", &args).map(|_| ())
}

/// `gh pr edit <n> [--title] [--body-file -] [--base]`.
pub fn pr_edit(
    cwd: &Path,
    number: u64,
    title: Option<&str>,
    body: Option<&str>,
    base: Option<&str>,
    gh: &GhConfig,
) -> Result<()> {
    if let Some(b) = base {
        check_rev(b)?;
    }
    let program = gh.locate()?;
    let mut cmd = crate::cmd::Cmd::new(&program, cwd);
    cmd.args(["pr", "edit", &number.to_string()]);
    if let Some(t) = title {
        cmd.arg(format!("--title={t}"));
    }
    if let Some(b) = base {
        cmd.arg(format!("--base={b}"));
    }
    if let Some(body) = body {
        cmd.arg("--body-file=-").stdin(body.as_bytes().to_vec());
    }
    cmd.env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .timeout(gh.timeout);
    for (k, v) in &gh.env {
        cmd.env(k, v);
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::GhMissing);
        }
        Err(e) => {
            return Err(Error::GhFailed {
                message: e.to_string(),
            });
        }
    };
    if !out.success() {
        return Err(gh_failure("pr edit", &out));
    }
    Ok(())
}

/// Turns auto-merge on (`gh pr merge <n> --auto --<method>`) or off
/// (`--disable-auto`). A repository without auto-merge is `GH_FAILED`
/// `kind: "notAllowed"`.
pub fn pr_auto_merge(
    cwd: &Path,
    number: u64,
    enabled: bool,
    method: MergeMethod,
    gh: &GhConfig,
) -> Result<()> {
    let n = number.to_string();
    let m = format!("--{}", method.as_str());
    let args: Vec<&str> = if enabled {
        vec!["pr", "merge", &n, "--auto", &m]
    } else {
        vec!["pr", "merge", &n, "--disable-auto"]
    };
    let out = run_gh(cwd, gh, &args)?;
    if out.success() {
        return Ok(());
    }
    let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
    let lower = all.to_ascii_lowercase();
    if lower.contains("auto merge is not allowed")
        || lower.contains("auto-merge is not allowed")
        || lower.contains("enablepullrequestautomerge")
        || lower.contains("not allowed for this repository")
    {
        return Err(Error::op(
            ErrorReason::GhFailed,
            Some("notAllowed"),
            "auto-merge is not enabled for this repository; turn it on in the repository's settings on GitHub",
            Some(all),
        ));
    }
    Err(gh_failure("pr merge --auto", &out))
}

/// Approves the PR pinned to `head_sha` (REST review, `event: APPROVE`).
pub fn pr_approve(
    cwd: &Path,
    number: u64,
    head_sha: &str,
    body: Option<&str>,
    gh: &GhConfig,
) -> Result<()> {
    check_rev(head_sha)?;
    let path = format!("repos/{{owner}}/{{repo}}/pulls/{number}/reviews");
    let commit = format!("commit_id={head_sha}");
    let body = body.map(|b| format!("body={b}"));
    let mut args = vec![
        "api",
        "--method",
        "POST",
        path.as_str(),
        "-f",
        "event=APPROVE",
        "-f",
        commit.as_str(),
    ];
    if let Some(b) = &body {
        args.push("-f");
        args.push(b);
    }
    let out = run_gh(cwd, gh, &args)?;
    if !out.success() {
        let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
        if all.contains("Can not approve your own pull request") {
            return Err(Error::op(
                ErrorReason::GhFailed,
                Some("notAllowed"),
                "GitHub doesn't let you approve your own pull request",
                Some(all),
            ));
        }
        return Err(gh_failure("pr review", &out));
    }
    Ok(())
}

/// `gh pr edit <n> --add-reviewer a,b`.
pub fn pr_request_review(
    cwd: &Path,
    number: u64,
    reviewers: &[String],
    gh: &GhConfig,
) -> Result<()> {
    if reviewers.is_empty() {
        return Ok(());
    }
    for r in reviewers {
        if r.is_empty()
            || !r
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.'))
        {
            return Err(Error::InvalidName {
                kind: "reviewer",
                name: r.clone(),
            });
        }
    }
    let n = number.to_string();
    let list = reviewers.join(",");
    run_ok(
        cwd,
        gh,
        "pr edit --add-reviewer",
        &["pr", "edit", &n, "--add-reviewer", &list],
    )
    .map(|_| ())
}

/// People who can be asked to review: the repository's assignable users
/// whose login or name contains `query` (case-insensitive), at most 30.
pub fn reviewer_candidates(
    cwd: &Path,
    query: &str,
    gh: &GhConfig,
) -> Result<Vec<mx_proto::m3::git::GithubUser>> {
    let out = run_ok(
        cwd,
        gh,
        "api assignees",
        &[
            "api",
            "repos/{owner}/{repo}/assignees?per_page=100",
            "--paginate",
        ],
    )?;
    // --paginate concatenates JSON arrays: "[…][…]".
    let text = String::from_utf8_lossy(&out.stdout).replace("][", ",");
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| Error::Unexpected(format!("assignees JSON: {e}")))?;
    Ok(filter_candidates(&v, query))
}

/// Filters REST user objects by `query`.
pub fn filter_candidates(v: &Value, query: &str) -> Vec<mx_proto::m3::git::GithubUser> {
    let q = query.trim().to_lowercase();
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|u| {
                    let login = u.get("login").and_then(Value::as_str)?;
                    let name = u.get("name").and_then(Value::as_str).map(str::to_owned);
                    let hit = q.is_empty()
                        || login.to_lowercase().contains(&q)
                        || name
                            .as_deref()
                            .is_some_and(|n| n.to_lowercase().contains(&q));
                    hit.then(|| mx_proto::m3::git::GithubUser {
                        login: login.to_owned(),
                        name,
                        avatar_url: u
                            .get("avatar_url")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    })
                })
                .take(30)
                .collect()
        })
        .unwrap_or_default()
}

/// What `gh api user` / `gh auth status` say about the signed-in account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GhUser {
    pub login: String,
    pub scopes: Vec<String>,
}

/// `gh api user -i`: the login and the token's OAuth scopes. Fails with
/// `kind: "auth"` when gh (or the configured token) is not signed in.
pub fn gh_user(cwd: &Path, gh: &GhConfig) -> Result<GhUser> {
    let out = run_gh(cwd, gh, &["api", "user", "-i"])?;
    if !out.success() {
        return Err(gh_failure("api user", &out));
    }
    parse_user_response(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| Error::Unexpected("gh api user printed no login".into()))
}

/// Parses `gh api -i` output: HTTP headers, a blank line, then JSON.
pub fn parse_user_response(text: &str) -> Option<GhUser> {
    let text = text.replace("\r\n", "\n");
    let (head, body) = text.split_once("\n\n").unwrap_or(("", text.as_str()));
    let scopes = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("x-oauth-scopes")
                .then(|| v.to_owned())
        })
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let v: Value = serde_json::from_str(body.trim()).ok()?;
    let login = v.get("login").and_then(Value::as_str)?.to_owned();
    Some(GhUser { login, scopes })
}

/// Remaining GitHub API budget (`gh api rate_limit`): (remaining, reset
/// time in ms since the epoch) of the tighter of the REST (`core`) and
/// GraphQL budgets. `gh pr view` and the PR extras use GraphQL, so either
/// one running out stalls the poller.
pub fn rate_limit(cwd: &Path, gh: &GhConfig) -> Result<(u64, i64)> {
    let out = run_ok(cwd, gh, "api rate_limit", &["api", "rate_limit"])?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Unexpected(format!("rate_limit JSON: {e}")))?;
    parse_rate_limit(&v).ok_or_else(|| Error::Unexpected("rate_limit has no core".into()))
}

/// The tighter budget of `resources.core` and `resources.graphql`.
pub fn parse_rate_limit(v: &Value) -> Option<(u64, i64)> {
    let read = |b: &Value| {
        (
            b.get("remaining").and_then(Value::as_u64).unwrap_or(0),
            b.get("reset").and_then(Value::as_i64).unwrap_or(0) * 1000,
        )
    };
    let core = v
        .pointer("/resources/core")
        .or_else(|| v.get("rate"))
        .map(read);
    let graphql = v.pointer("/resources/graphql").map(read);
    match (core, graphql) {
        (Some(a), Some(b)) => Some(if b.0 < a.0 { b } else { a }),
        (a, b) => a.or(b),
    }
}

/// `owner/name` of the repository gh resolves for `cwd` (`gh repo view`).
pub fn repo_name_with_owner(cwd: &Path, gh: &GhConfig) -> Result<String> {
    let out = run_ok(
        cwd,
        gh,
        "repo view",
        &["repo", "view", "--json", "nameWithOwner"],
    )?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Unexpected(format!("gh repo view JSON: {e}")))?;
    v.get("nameWithOwner")
        .and_then(Value::as_str)
        .filter(|s| s.contains('/'))
        .map(str::to_owned)
        .ok_or_else(|| Error::Unexpected("gh repo view printed no nameWithOwner".into()))
}

/// `owner/name` of a pull request URL (`https://host/owner/name/pull/12`).
pub fn pr_url_repo(url: &str) -> Option<String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let mut parts = rest.split('/');
    let _host = parts.next()?;
    let (owner, name, pull) = (parts.next()?, parts.next()?, parts.next()?);
    (pull == "pull" && !owner.is_empty() && !name.is_empty()).then(|| format!("{owner}/{name}"))
}

/// How many open PRs target `base` (`gh pr list --base`), at most 10.
/// Archive-on-merge keeps a workspace whose branch other PRs build on.
pub fn open_prs_with_base(cwd: &Path, base: &str, gh: &GhConfig) -> Result<usize> {
    check_rev(base)?;
    let out = run_ok(
        cwd,
        gh,
        "pr list",
        &[
            "pr", "list", "--base", base, "--state", "open", "--json", "number", "--limit", "10",
        ],
    )?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Unexpected(format!("gh pr list JSON: {e}")))?;
    Ok(v.as_array().map(Vec::len).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rate_limit_takes_the_tighter_budget() {
        let v = json!({"resources": {
            "core": {"remaining": 4000, "reset": 10},
            "graphql": {"remaining": 20, "reset": 20}
        }});
        assert_eq!(parse_rate_limit(&v), Some((20, 20_000)));
        let v = json!({"resources": {"core": {"remaining": 5, "reset": 1}}});
        assert_eq!(parse_rate_limit(&v), Some((5, 1000)));
        assert_eq!(parse_rate_limit(&json!({})), None);
    }

    #[test]
    fn pr_url_repos() {
        assert_eq!(
            pr_url_repo("https://github.com/o/r/pull/12").as_deref(),
            Some("o/r")
        );
        assert_eq!(
            pr_url_repo("https://ghe.example.com/a/b/pull/1/files").as_deref(),
            Some("a/b")
        );
        assert_eq!(pr_url_repo("https://github.com/o/r/issues/12"), None);
        assert_eq!(pr_url_repo("12"), None);
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2025-01-02T03:04:05Z"), Some(1_735_787_045_000));
        assert_eq!(
            parse_time("2025-01-02T03:04:05.250Z"),
            Some(1_735_787_045_250)
        );
        assert_eq!(
            parse_time("2025-01-02T05:04:05+02:00"),
            Some(1_735_787_045_000)
        );
        assert_eq!(parse_time("2000-02-29T00:00:00Z"), Some(951_782_400_000));
        assert_eq!(parse_time("0001-01-01T00:00:00Z"), None);
        assert_eq!(parse_time(""), None);
        assert_eq!(parse_time("nope"), None);
    }

    #[test]
    fn pr_view_mapping() {
        let v = json!({
            "number": 12, "url": "https://github.com/o/r/pull/12", "title": "Fix",
            "state": "OPEN", "isDraft": false, "baseRefName": "main", "headRefName": "fix",
            "headRefOid": "abc", "mergeable": "MERGEABLE", "mergeStateStatus": "BLOCKED",
            "reviewDecision": "REVIEW_REQUIRED", "additions": 3, "deletions": 1,
            "updatedAt": "2025-01-02T03:04:05Z",
            "statusCheckRollup": [
                {"__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS",
                 "workflowName": "CI", "detailsUrl": "https://x/1", "startedAt": "2025-01-02T03:00:00Z",
                 "completedAt": "2025-01-02T03:01:00Z"},
                {"__typename": "CheckRun", "name": "lint", "status": "IN_PROGRESS", "conclusion": "",
                 "workflowName": "CI", "startedAt": "2025-01-02T03:00:00Z", "completedAt": "0001-01-01T00:00:00Z"},
                {"__typename": "StatusContext", "context": "ci/legacy", "state": "SUCCESS", "targetUrl": "https://x/2"}
            ]
        });
        let pr = parse_pr_view(&v, vec![MergeMethod::Squash]).unwrap();
        assert_eq!(pr.state, PrState::Open);
        assert_eq!(pr.mergeable, Mergeable::Mergeable);
        assert_eq!(pr.merge_state.as_deref(), Some("BLOCKED"));
        assert_eq!(pr.review_decision, Some(ReviewDecision::ReviewRequired));
        assert_eq!(pr.checks.len(), 3);
        assert_eq!(pr.checks[0].workflow.as_deref(), Some("CI"));
        assert_eq!(pr.checks[1].state, CheckState::Pending);
        assert_eq!(pr.checks[1].completed_at, None);
        assert_eq!(pr.checks[2].name, "ci/legacy");
        assert_eq!(pr.checks_summary, ChecksSummary::Pending);
        assert_eq!(pr.updated_at, 1_735_787_045_000);

        let draft = parse_pr_view(
            &json!({"number": 1, "state": "OPEN", "isDraft": true}),
            vec![],
        )
        .unwrap();
        assert_eq!(draft.state, PrState::Draft);
        assert_eq!(draft.checks_summary, ChecksSummary::None);
        assert_eq!(draft.mergeable, Mergeable::Unknown);
        let merged = parse_pr_view(&json!({"number": 1, "state": "MERGED"}), vec![]).unwrap();
        assert_eq!(merged.state, PrState::Merged);
        assert!(parse_pr_view(&json!({}), vec![]).is_err());
    }

    #[test]
    fn check_rollup() {
        let c = |state| PrCheck {
            name: "c".into(),
            workflow: None,
            state,
            url: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            job_id: None,
            required: None,
            run_id: None,
        };
        assert_eq!(summarize_checks(&[]), ChecksSummary::None);
        assert_eq!(
            summarize_checks(&[c(CheckState::Success), c(CheckState::Skipped)]),
            ChecksSummary::Passing
        );
        assert_eq!(
            summarize_checks(&[c(CheckState::Success), c(CheckState::Pending)]),
            ChecksSummary::Pending
        );
        assert_eq!(
            summarize_checks(&[c(CheckState::Pending), c(CheckState::Cancelled)]),
            ChecksSummary::Failing
        );
        let s = parse_check(&json!({"__typename":"StatusContext","context":"x","state":"ERROR"}));
        assert_eq!(s.state, CheckState::Failure);
        let r = parse_check(
            &json!({"__typename":"CheckRun","name":"x","status":"COMPLETED","conclusion":"TIMED_OUT"}),
        );
        assert_eq!(r.state, CheckState::Failure);
    }

    #[test]
    fn auth_detection() {
        assert!(is_auth_error(
            "To get started with GitHub CLI, please run:  gh auth login"
        ));
        assert!(is_auth_error("You are not logged into any GitHub hosts."));
        assert!(!is_auth_error("no pull requests found for branch \"x\""));
    }

    #[test]
    fn user_response_and_candidates() {
        let u = parse_user_response(
            "HTTP/2.0 200 OK\r\nX-Oauth-Scopes: repo, read:org\r\n\r\n{\"login\":\"ann\"}",
        )
        .unwrap();
        assert_eq!(u.login, "ann");
        assert_eq!(u.scopes, vec!["repo", "read:org"]);
        let u = parse_user_response("{\"login\":\"bob\"}").unwrap();
        assert_eq!(u.login, "bob");
        assert!(u.scopes.is_empty());
        assert!(parse_user_response("garbage").is_none());

        let v = json!([{"login": "ann", "avatar_url": "https://a"}, {"login": "bob", "name": "Robert"}]);
        assert_eq!(filter_candidates(&v, "").len(), 2);
        let r = filter_candidates(&v, "rob");
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].login, "bob");
        assert_eq!(
            filter_candidates(&v, "AN")[0].avatar_url.as_deref(),
            Some("https://a")
        );
    }
}
