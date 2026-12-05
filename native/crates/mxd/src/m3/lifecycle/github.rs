//! GitHub through `gh` (feature `github`; §4.6, owner lifecycle): pull
//! requests and issues of a repo (`github.pullRequests`, `github.issues`,
//! `github.issue`; also used by git's PR page and chat's `#` mentions), the
//! user's repositories and owners for the clone dialog and quick start, and
//! the PR lookup behind `workspace.create {source: pr}`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mx_proto::m3::lifecycle::{
    GithubIssuesParams, GithubOwner, GithubOwnerKind, GithubPullRequestsParams, GithubRepo,
    GithubRepoAvailableResult, GithubReposParams, IssueComment, IssueDetail, IssueListItem,
    IssueListState, IssueState, PrItemState, PrListItem, PrListState,
};
use mx_proto::{ChecksSummary, ErrorReason};
use mx_store::Queries;
use serde_json::Value;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};

/// Default list size.
const DEFAULT_LIMIT: u32 = 30;
const MAX_LIMIT: u32 = 100;

const PR_FIELDS: &str = "number,title,author,headRefName,baseRefName,state,isDraft,isCrossRepository,url,updatedAt,statusCheckRollup";
const ISSUE_FIELDS: &str = "number,title,author,labels,state,url,updatedAt";

/// Runs gh in `cwd` and parses its JSON output.
pub fn gh_json(cwd: &Path, gh: &mx_git::GhConfig, args: &[&str]) -> ApiResult<Value> {
    let out = mx_git::gh::run_gh(cwd, gh, args)?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.success() {
        let text = format!("{}\n{}", out.stderr, stdout);
        if mx_git::gh::is_auth_error(&text) {
            return Err(ApiError::kinded(
                ErrorReason::GhFailed,
                "auth",
                "gh is not signed in to GitHub. Run gh auth login, then try again.",
            ));
        }
        let msg = out.stderr.trim();
        let msg = if msg.is_empty() { stdout.trim() } else { msg };
        let kind = if msg.contains("Could not resolve")
            || msg.contains("HTTP 404")
            || msg.contains("not found")
        {
            "notFound"
        } else {
            "failed"
        };
        return Err(ApiError::kinded(
            ErrorReason::GhFailed,
            kind,
            format!("gh {}: {}", args.first().unwrap_or(&""), first_line(msg)),
        ));
    }
    serde_json::from_str(stdout.trim()).map_err(|e| {
        ApiError::new(
            ErrorReason::GhFailed,
            format!("gh printed invalid JSON: {e}"),
        )
    })
}

fn first_line(s: &str) -> &str {
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or(s).trim()
}

fn s(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn login(v: &Value) -> String {
    v.get("author")
        .and_then(|a| a.get("login"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn time(v: &Value, k: &str) -> i64 {
    v.get(k)
        .and_then(Value::as_str)
        .and_then(mx_git::gh::parse_time)
        .unwrap_or(0)
}

/// One `gh pr list/view` JSON object.
pub fn parse_pr(v: &Value) -> PrListItem {
    let state = match s(v, "state").as_str() {
        "MERGED" => PrItemState::Merged,
        "CLOSED" => PrItemState::Closed,
        _ if v.get("isDraft").and_then(Value::as_bool) == Some(true) => PrItemState::Draft,
        _ => PrItemState::Open,
    };
    let checks = v
        .get("statusCheckRollup")
        .and_then(Value::as_array)
        .map(|a| {
            let checks: Vec<_> = a.iter().map(mx_git::gh::parse_check).collect();
            mx_git::gh::summarize_checks(&checks)
        })
        .or(Some(ChecksSummary::None));
    PrListItem {
        number: v.get("number").and_then(Value::as_u64).unwrap_or(0),
        title: s(v, "title"),
        author: login(v),
        head_ref_name: s(v, "headRefName"),
        base_ref_name: s(v, "baseRefName"),
        state,
        is_cross_repository: v
            .get("isCrossRepository")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        url: s(v, "url"),
        updated_at: time(v, "updatedAt"),
        checks,
    }
}

/// One `gh issue list/view` JSON object.
pub fn parse_issue(v: &Value) -> IssueListItem {
    IssueListItem {
        number: v.get("number").and_then(Value::as_u64).unwrap_or(0),
        title: s(v, "title"),
        author: login(v),
        labels: v
            .get("labels")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.get("name").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        state: if s(v, "state") == "CLOSED" {
            IssueState::Closed
        } else {
            IssueState::Open
        },
        url: s(v, "url"),
        updated_at: time(v, "updatedAt"),
    }
}

/// A PR number from `123`, `#123` or a PR URL.
pub fn pr_number_in(query: &str) -> Option<u64> {
    let q = query.trim();
    let q = q.strip_prefix('#').unwrap_or(q);
    if let Ok(n) = q.parse::<u64>() {
        return Some(n);
    }
    let i = q.find("/pull/")?;
    q[i + 6..]
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|n| n.parse().ok())
}

async fn repo_path(d: &Daemon, repo_id: &str) -> ApiResult<PathBuf> {
    let rid = repo_id.to_owned();
    let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
    Ok(PathBuf::from(repo.path))
}

fn clamp(limit: Option<u32>) -> String {
    limit
        .unwrap_or(DEFAULT_LIMIT)
        .clamp(1, MAX_LIMIT)
        .to_string()
}

/// `github.pullRequests`. A query that is a number or PR URL looks that PR
/// up directly (any state).
pub async fn list_prs(d: &Arc<Daemon>, p: GithubPullRequestsParams) -> ApiResult<Vec<PrListItem>> {
    let path = repo_path(d, &p.repo_id).await?;
    let gh = crate::m2::gh_config(d).await;
    let query = p.query.clone().unwrap_or_default();
    if let Some(n) = pr_number_in(&query) {
        let n = n.to_string();
        let v =
            blocking(move || gh_json(&path, &gh, &["pr", "view", &n, "--json", PR_FIELDS])).await;
        return match v {
            Ok(v) => Ok(vec![parse_pr(&v)]),
            Err(e) if e.kind() == Some("notFound") || e.kind() == Some("failed") => Ok(vec![]),
            Err(e) => Err(e),
        };
    }
    let state = match p.state.unwrap_or(PrListState::Open) {
        PrListState::Open => "open",
        PrListState::Closed => "closed",
        PrListState::Merged => "merged",
        PrListState::All => "all",
    };
    let limit = clamp(p.limit);
    let v = blocking(move || {
        let mut args = vec![
            "pr", "list", "--state", state, "--limit", &limit, "--json", PR_FIELDS,
        ];
        let q = query.trim().to_owned();
        if !q.is_empty() {
            args.push("--search");
            args.push(&q);
            gh_json(&path, &gh, &args)
        } else {
            gh_json(&path, &gh, &args)
        }
    })
    .await?;
    Ok(v.as_array()
        .map(|a| a.iter().map(parse_pr).collect())
        .unwrap_or_default())
}

/// `github.issues`.
pub async fn list_issues(d: &Arc<Daemon>, p: GithubIssuesParams) -> ApiResult<Vec<IssueListItem>> {
    let path = repo_path(d, &p.repo_id).await?;
    let gh = crate::m2::gh_config(d).await;
    let state = match p.state.unwrap_or(IssueListState::Open) {
        IssueListState::Open => "open",
        IssueListState::All => "all",
    };
    let limit = clamp(p.limit);
    let query = p.query.unwrap_or_default();
    let v = blocking(move || {
        let mut args = vec![
            "issue",
            "list",
            "--state",
            state,
            "--limit",
            &limit,
            "--json",
            ISSUE_FIELDS,
        ];
        let q = query.trim().trim_start_matches('#').to_owned();
        if !q.is_empty() {
            args.push("--search");
            args.push(&q);
            gh_json(&path, &gh, &args)
        } else {
            gh_json(&path, &gh, &args)
        }
    })
    .await?;
    Ok(v.as_array()
        .map(|a| a.iter().map(parse_issue).collect())
        .unwrap_or_default())
}

/// `github.issue`: one issue with its body and comments.
pub async fn issue_detail(d: &Arc<Daemon>, repo_id: &str, number: u64) -> ApiResult<IssueDetail> {
    let path = repo_path(d, repo_id).await?;
    let gh = crate::m2::gh_config(d).await;
    let n = number.to_string();
    let fields = format!("{ISSUE_FIELDS},body,comments");
    let v =
        blocking(move || gh_json(&path, &gh, &["issue", "view", &n, "--json", &fields])).await?;
    Ok(IssueDetail {
        item: parse_issue(&v),
        body: s(&v, "body"),
        comments: v
            .get("comments")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|c| IssueComment {
                        author: login(c),
                        body: s(c, "body"),
                        created_at: time(c, "createdAt"),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// What `workspace.create {source: pr}` needs about a PR.
#[derive(Debug, Clone)]
pub struct PrForCreate {
    pub number: u64,
    pub url: String,
    pub title: String,
    pub head_ref: String,
    pub base_ref: String,
    pub fork: bool,
}

/// `gh pr view <n>` for a create.
pub fn pr_for_create(cwd: &Path, gh: &mx_git::GhConfig, number: u64) -> ApiResult<PrForCreate> {
    let n = number.to_string();
    let v = gh_json(
        cwd,
        gh,
        &[
            "pr",
            "view",
            &n,
            "--json",
            "number,url,title,headRefName,baseRefName,isCrossRepository,headRepositoryOwner,state",
        ],
    )
    .map_err(|e| {
        if e.kind() == Some("notFound") {
            ApiError::not_found(format!("pull request #{number} was not found"))
        } else {
            e
        }
    })?;
    Ok(PrForCreate {
        number,
        url: s(&v, "url"),
        title: s(&v, "title"),
        head_ref: s(&v, "headRefName"),
        base_ref: s(&v, "baseRefName"),
        fork: v
            .get("isCrossRepository")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// The signed-in GitHub login (`gh api user`), cached for the daemon's life.
pub async fn viewer_login(d: &Arc<Daemon>) -> ApiResult<String> {
    if let Some(l) =
        d.m3.lifecycle
            .gh_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    {
        return Ok(l);
    }
    let gh = crate::m2::gh_config(d).await;
    let home = crate::paths::home_dir();
    let v = blocking(move || gh_json(&home, &gh, &["api", "user"])).await?;
    let login = s(&v, "login");
    if login.is_empty() {
        return Err(ApiError::new(
            ErrorReason::GhFailed,
            "gh api user returned no login",
        ));
    }
    *d.m3
        .lifecycle
        .gh_login
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(login.clone());
    Ok(login)
}

fn parse_repo(v: &Value) -> GithubRepo {
    let full = {
        let f = s(v, "nameWithOwner");
        if f.is_empty() { s(v, "fullName") } else { f }
    };
    let ssh = {
        let u = s(v, "sshUrl");
        if u.is_empty() {
            format!("git@github.com:{full}.git")
        } else {
            u
        }
    };
    let pushed = {
        let t = time(v, "pushedAt");
        if t == 0 { time(v, "updatedAt") } else { t }
    };
    GithubRepo {
        url: {
            let u = s(v, "url");
            if u.is_empty() {
                format!("https://github.com/{full}")
            } else {
                u
            }
        },
        ssh_url: ssh,
        private: v.get("isPrivate").and_then(Value::as_bool).unwrap_or(false),
        description: v
            .get("description")
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())
            .map(str::to_owned),
        pushed_at: (pushed > 0).then_some(pushed),
        owner_avatar_url: v
            .get("owner")
            .and_then(|o| o.get("avatarUrl").or_else(|| o.get("avatar_url")))
            .and_then(Value::as_str)
            .map(str::to_owned),
        full_name: full,
    }
}

/// `github.repos`: the user's repositories (most recently pushed first),
/// filtered by `query`; a query with a `/` or several words also searches
/// GitHub.
pub async fn repos(d: &Arc<Daemon>, p: GithubReposParams) -> ApiResult<Vec<GithubRepo>> {
    let gh = crate::m2::gh_config(d).await;
    let home = crate::paths::home_dir();
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let query = p.query.unwrap_or_default().trim().to_lowercase();
    let v = blocking(move || {
        let mine = gh_json(
            &home,
            &gh,
            &[
                "repo",
                "list",
                "--limit",
                "200",
                "--json",
                "nameWithOwner,url,sshUrl,isPrivate,description,pushedAt,owner",
            ],
        )?;
        let mut repos: Vec<GithubRepo> = mine
            .as_array()
            .map(|a| a.iter().map(parse_repo).collect())
            .unwrap_or_default();
        if !query.is_empty() {
            repos.retain(|r| r.full_name.to_lowercase().contains(&query));
            if repos.len() < limit && query.len() >= 2 {
                let lim = limit.to_string();
                if let Ok(found) = gh_json(
                    &home,
                    &gh,
                    &[
                        "search",
                        "repos",
                        &query,
                        "--limit",
                        &lim,
                        "--json",
                        "fullName,url,isPrivate,description,updatedAt,owner",
                    ],
                ) {
                    for r in found.as_array().into_iter().flatten().map(parse_repo) {
                        if !repos.iter().any(|x| x.full_name == r.full_name) {
                            repos.push(r);
                        }
                    }
                }
            }
        }
        repos.sort_by_key(|r| std::cmp::Reverse(r.pushed_at));
        repos.truncate(limit);
        Ok::<_, ApiError>(repos)
    })
    .await?;
    Ok(v)
}

/// `github.owners`: the signed-in user, then their organizations.
pub async fn owners(d: &Arc<Daemon>) -> ApiResult<Vec<GithubOwner>> {
    let gh = crate::m2::gh_config(d).await;
    let home = crate::paths::home_dir();
    blocking(move || {
        let me = gh_json(&home, &gh, &["api", "user"])?;
        let mut owners = vec![GithubOwner {
            login: s(&me, "login"),
            kind: GithubOwnerKind::User,
            avatar_url: me
                .get("avatar_url")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }];
        if let Ok(orgs) = gh_json(&home, &gh, &["api", "user/orgs"]) {
            for o in orgs.as_array().into_iter().flatten() {
                owners.push(GithubOwner {
                    login: s(o, "login"),
                    kind: GithubOwnerKind::Org,
                    avatar_url: o
                        .get("avatar_url")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                });
            }
        }
        owners.retain(|o| !o.login.is_empty());
        Ok::<_, ApiError>(owners)
    })
    .await
}

/// Whether `name` is a valid GitHub repository name.
pub fn valid_repo_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// `github.repoAvailable`.
pub async fn repo_available(
    d: &Arc<Daemon>,
    owner: &str,
    name: &str,
) -> ApiResult<GithubRepoAvailableResult> {
    if !valid_repo_name(name) {
        return Ok(GithubRepoAvailableResult {
            available: false,
            reason: Some("Use letters, digits, '-', '_' or '.'".to_owned()),
        });
    }
    let gh = crate::m2::gh_config(d).await;
    let home = crate::paths::home_dir();
    let path = format!("repos/{owner}/{name}");
    let r = blocking(move || gh_json(&home, &gh, &["api", &path])).await;
    Ok(match r {
        Ok(_) => GithubRepoAvailableResult {
            available: false,
            reason: Some(format!("{owner}/{name} already exists")),
        },
        Err(e) if e.kind() == Some("notFound") => GithubRepoAvailableResult {
            available: true,
            reason: None,
        },
        Err(e) => return Err(e),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pr_numbers() {
        assert_eq!(pr_number_in("12"), Some(12));
        assert_eq!(pr_number_in(" #7 "), Some(7));
        assert_eq!(
            pr_number_in("https://github.com/o/r/pull/345/files"),
            Some(345)
        );
        assert_eq!(pr_number_in("fix login"), None);
    }

    #[test]
    fn parses_prs_and_issues() {
        let pr = parse_pr(&json!({
            "number": 4, "title": "Add x", "author": {"login": "ann"},
            "headRefName": "x", "baseRefName": "main", "state": "OPEN", "isDraft": true,
            "isCrossRepository": true, "url": "u", "updatedAt": "2026-01-02T03:04:05Z",
            "statusCheckRollup": []
        }));
        assert_eq!(pr.state, PrItemState::Draft);
        assert!(pr.is_cross_repository);
        assert_eq!(pr.author, "ann");
        assert!(pr.updated_at > 0);
        let merged = parse_pr(&json!({"number": 1, "state": "MERGED", "isDraft": true}));
        assert_eq!(merged.state, PrItemState::Merged);
        let issue = parse_issue(&json!({
            "number": 9, "title": "Bug", "author": {"login": "bo"},
            "labels": [{"name": "bug"}], "state": "OPEN", "url": "u", "updatedAt": "2026-01-02T03:04:05Z"
        }));
        assert_eq!(issue.labels, vec!["bug"]);
        assert_eq!(issue.state, IssueState::Open);
    }

    #[test]
    fn repo_names() {
        assert!(valid_repo_name("my-app.v2"));
        assert!(!valid_repo_name("my app"));
        assert!(!valid_repo_name(".."));
    }
}
