//! Linear with a personal API key (protocols §5.4.7, §5.9): status,
//! connect, disconnect, issue search and issue markdown.
//!
//! GraphQL `POST https://api.linear.app/graphql` with `Authorization:
//! <apiKey>`; `MULTIPLEX_LINEAR_API_URL` overrides the endpoint (tests). The
//! key lives in the Keychain (`build.multiplex.linear`).

use std::sync::Mutex;
use std::time::Duration;

use mx_proto::ErrorReason;
use mx_proto::m3::cloud::{
    LinearIssue, LinearIssueResult, LinearIssuesParams, LinearIssuesResult, LinearStatus,
    LinearViewer,
};
use serde_json::{Value, json};

use crate::cloud::secrets::{self, SecretStore};
use crate::error::{ApiError, ApiResult};

pub const DEFAULT_API_URL: &str = "https://api.linear.app/graphql";
pub const API_URL_ENV: &str = "MULTIPLEX_LINEAR_API_URL";
const KEY: &str = "api-key";
const DEFAULT_LIMIT: u32 = 30;
const MAX_LIMIT: u32 = 100;
/// Comments included in an issue's markdown.
const MAX_COMMENTS: u32 = 50;

const ISSUE_FIELDS: &str = "id identifier title url priority updatedAt \
    state { name } team { key name } assignee { name displayName }";

pub struct Linear {
    secrets: Box<dyn SecretStore>,
    http: reqwest::Client,
    url: String,
    /// The last good status (shown while Linear is unreachable).
    last: Mutex<Option<LinearStatus>>,
}

impl Default for Linear {
    fn default() -> Self {
        Linear::new(
            secrets::store_for(secrets::LINEAR_SERVICE),
            std::env::var(API_URL_ENV)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_API_URL.to_owned()),
        )
    }
}

fn offline(e: impl std::fmt::Display) -> ApiError {
    ApiError::kinded(
        ErrorReason::Internal,
        "offline",
        format!("Linear is unreachable: {e}"),
    )
}

/// Linear said the key itself is bad (`AUTHENTICATION_ERROR`).
fn rejected() -> ApiError {
    ApiError::kinded(
        ErrorReason::Unauthenticated,
        "keyRejected",
        "Linear rejected the API key",
    )
}

/// HTTP 401/403 without an authentication error: refused this time, which
/// may pass (a proxy, a permission, an outage).
fn refused(status: u16) -> ApiError {
    ApiError::kinded(
        ErrorReason::Unauthenticated,
        "refused",
        format!("Linear refused the request (HTTP {status})"),
    )
}

impl Linear {
    pub fn new(secrets: Box<dyn SecretStore>, url: String) -> Self {
        Linear {
            secrets,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .user_agent(format!("multiplexd/{}", crate::VERSION))
                .build()
                .unwrap_or_default(),
            url,
            last: Mutex::new(None),
        }
    }

    fn key(&self) -> ApiResult<String> {
        self.secrets.get(KEY).ok_or_else(|| {
            ApiError::kinded(
                ErrorReason::Unauthenticated,
                "notConnected",
                "Linear is not connected",
            )
        })
    }

    /// One GraphQL request. A refused key is `UNAUTHENTICATED`.
    async fn graphql(&self, key: &str, query: &str, variables: Value) -> ApiResult<Value> {
        let resp = self
            .http
            .post(&self.url)
            .header("Authorization", key)
            .json(&json!({"query": query, "variables": variables}))
            .send()
            .await
            .map_err(offline)?;
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        let errors = body.get("errors").and_then(Value::as_array);
        let auth_error = errors.is_some_and(|errs| {
            errs.iter().any(|e| {
                let code = e
                    .pointer("/extensions/code")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                code.eq_ignore_ascii_case("AUTHENTICATION_ERROR")
                    || e.pointer("/extensions/type").and_then(Value::as_str)
                        == Some("authentication error")
            })
        });
        if auth_error {
            return Err(rejected());
        }
        if status == 401 || status == 403 {
            return Err(refused(status));
        }
        if let Some(errs) = errors.filter(|e| !e.is_empty()) {
            let msg = errs[0]
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("query failed");
            let not_found = errs.iter().any(|e| {
                e.pointer("/extensions/code").and_then(Value::as_str) == Some("ENTITY_NOT_FOUND")
                    || e.get("message")
                        .and_then(Value::as_str)
                        .is_some_and(|m| m.to_ascii_lowercase().contains("not found"))
            });
            return Err(if not_found {
                ApiError::not_found(format!("Linear: {msg}"))
            } else {
                ApiError::internal(format!("Linear: {msg}"))
            });
        }
        if !(200..300).contains(&status) {
            return Err(ApiError::internal(format!("Linear answered HTTP {status}")));
        }
        body.get("data")
            .cloned()
            .ok_or_else(|| ApiError::internal("Linear sent no data"))
    }

    async fn viewer(&self, key: &str) -> ApiResult<LinearStatus> {
        let data = self
            .graphql(
                key,
                "query { viewer { name displayName email } organization { name } }",
                json!({}),
            )
            .await?;
        let v = data.get("viewer").cloned().unwrap_or(Value::Null);
        let name = v
            .get("name")
            .or_else(|| v.get("displayName"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        Ok(LinearStatus {
            connected: true,
            viewer: Some(LinearViewer {
                name,
                email: v.get("email").and_then(Value::as_str).map(str::to_owned),
            }),
            organization: data
                .pointer("/organization/name")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    /// `linear.status`. A key Linear calls invalid (`AUTHENTICATION_ERROR`)
    /// is forgotten; any other failure (offline, a 401/403 that may pass)
    /// keeps the key and shows the last good status.
    pub async fn status(&self) -> ApiResult<LinearStatus> {
        let Ok(key) = self.key() else {
            return Ok(LinearStatus::default());
        };
        match self.viewer(&key).await {
            Ok(s) => {
                *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
                Ok(s)
            }
            Err(e) if e.kind() == Some("keyRejected") => {
                self.disconnect();
                Ok(LinearStatus::default())
            }
            Err(e) => match self.last.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                Some(s) => Ok(s),
                None if e.kind() == Some("offline") => Ok(LinearStatus {
                    connected: true,
                    viewer: None,
                    organization: None,
                }),
                None => Err(e),
            },
        }
    }

    /// `linear.connect`: checks the key with a `viewer` query, then keeps it.
    pub async fn connect(&self, api_key: &str) -> ApiResult<LinearStatus> {
        let key = api_key.trim();
        if key.is_empty() || key.len() > 512 || key.chars().any(char::is_whitespace) {
            return Err(ApiError::invalid_params(
                "that doesn't look like a Linear API key",
            ));
        }
        let status = self.viewer(key).await?;
        self.secrets.set(KEY, key).map_err(ApiError::internal)?;
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(status.clone());
        Ok(status)
    }

    pub fn disconnect(&self) {
        self.secrets.delete(KEY);
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// `linear.issues`: an identifier (`ENG-12`) finds that issue; other
    /// text searches; `assignedToMe` lists open issues assigned to the
    /// viewer; neither lists recently updated issues.
    pub async fn issues(&self, p: &LinearIssuesParams) -> ApiResult<LinearIssuesResult> {
        let key = self.key()?;
        let limit = p.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let query = p.query.as_deref().map(str::trim).filter(|q| !q.is_empty());
        let nodes: Vec<Value> = if let Some(q) = query.filter(|q| is_identifier(q)) {
            let data = self
                .graphql(
                    &key,
                    &format!("query($id: String!) {{ issue(id: $id) {{ {ISSUE_FIELDS} }} }}"),
                    json!({"id": q.to_ascii_uppercase()}),
                )
                .await;
            match data {
                Ok(d) => d
                    .get("issue")
                    .cloned()
                    .into_iter()
                    .filter(|v| !v.is_null())
                    .collect(),
                Err(e) if e.is(ErrorReason::NotFound) => Vec::new(),
                Err(e) => return Err(e),
            }
        } else if let Some(q) = query {
            let data = self
                .graphql(
                    &key,
                    &format!(
                        "query($q: String!, $n: Int!) {{ searchIssues(term: $q, first: $n) {{ nodes {{ {ISSUE_FIELDS} }} }} }}"
                    ),
                    json!({"q": q, "n": limit}),
                )
                .await?;
            nodes_at(&data, "/searchIssues/nodes")
        } else if p.assigned_to_me.unwrap_or(false) {
            let data = self
                .graphql(
                    &key,
                    &format!(
                        "query($n: Int!) {{ viewer {{ assignedIssues(first: $n, orderBy: updatedAt, \
                         filter: {{ state: {{ type: {{ nin: [\"completed\", \"canceled\"] }} }} }}) \
                         {{ nodes {{ {ISSUE_FIELDS} }} }} }} }}"
                    ),
                    json!({"n": limit}),
                )
                .await?;
            nodes_at(&data, "/viewer/assignedIssues/nodes")
        } else {
            let data = self
                .graphql(
                    &key,
                    &format!(
                        "query($n: Int!) {{ issues(first: $n, orderBy: updatedAt) {{ nodes {{ {ISSUE_FIELDS} }} }} }}"
                    ),
                    json!({"n": limit}),
                )
                .await?;
            nodes_at(&data, "/issues/nodes")
        };
        let mut issues: Vec<LinearIssue> = nodes.iter().filter_map(parse_issue).collect();
        issues.truncate(limit as usize);
        Ok(LinearIssuesResult { issues })
    }

    /// `linear.issue`: the issue and its markdown (title, identifier, state,
    /// description, comments).
    pub async fn issue(&self, id: &str) -> ApiResult<LinearIssueResult> {
        let key = self.key()?;
        let id = id.trim();
        if id.is_empty() || id.len() > 128 {
            return Err(ApiError::invalid_params("bad Linear issue id"));
        }
        let data = self
            .graphql(
                &key,
                &format!(
                    "query($id: String!) {{ issue(id: $id) {{ {ISSUE_FIELDS} description \
                     comments(first: {MAX_COMMENTS}) {{ nodes {{ body createdAt user {{ name displayName }} }} }} }} }}"
                ),
                json!({"id": if is_identifier(id) { id.to_ascii_uppercase() } else { id.to_owned() }}),
            )
            .await?;
        let node = data
            .get("issue")
            .filter(|v| !v.is_null())
            .ok_or_else(|| ApiError::not_found(format!("no Linear issue {id}")))?;
        let issue = parse_issue(node)
            .ok_or_else(|| ApiError::internal("Linear sent an unexpected issue"))?;
        Ok(LinearIssueResult {
            markdown: issue_markdown(&issue, node),
            issue,
        })
    }
}

fn nodes_at(data: &Value, pointer: &str) -> Vec<Value> {
    data.pointer(pointer)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// `ENG-123`-style identifiers.
pub fn is_identifier(s: &str) -> bool {
    let Some((team, num)) = s.split_once('-') else {
        return false;
    };
    !team.is_empty()
        && team.len() <= 10
        && team.chars().all(|c| c.is_ascii_alphanumeric())
        && team.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && !num.is_empty()
        && num.len() <= 9
        && num.chars().all(|c| c.is_ascii_digit())
}

fn str_at<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer).and_then(Value::as_str)
}

pub fn parse_issue(v: &Value) -> Option<LinearIssue> {
    Some(LinearIssue {
        id: str_at(v, "/id")?.to_owned(),
        identifier: str_at(v, "/identifier")?.to_owned(),
        title: str_at(v, "/title").unwrap_or_default().to_owned(),
        url: str_at(v, "/url").unwrap_or_default().to_owned(),
        state: str_at(v, "/state/name").unwrap_or_default().to_owned(),
        team: str_at(v, "/team/key")
            .or_else(|| str_at(v, "/team/name"))
            .unwrap_or_default()
            .to_owned(),
        assignee: str_at(v, "/assignee/displayName")
            .or_else(|| str_at(v, "/assignee/name"))
            .map(str::to_owned),
        priority: v
            .get("priority")
            .and_then(Value::as_f64)
            .map(|p| p as u32)
            .filter(|p| *p > 0),
        updated_at: str_at(v, "/updatedAt").and_then(parse_rfc3339).unwrap_or(0),
    })
}

/// Linear's priority names (0 = none).
fn priority_name(p: u32) -> &'static str {
    match p {
        1 => "Urgent",
        2 => "High",
        3 => "Medium",
        4 => "Low",
        _ => "No priority",
    }
}

/// The markdown an agent gets for an issue.
pub fn issue_markdown(issue: &LinearIssue, node: &Value) -> String {
    let mut md = format!("# {}: {}\n\n", issue.identifier, issue.title.trim());
    let mut facts = Vec::new();
    if !issue.state.is_empty() {
        facts.push(format!("- State: {}", issue.state));
    }
    if let Some(team) = str_at(node, "/team/name")
        .or(Some(issue.team.as_str()))
        .filter(|t| !t.is_empty())
    {
        facts.push(format!("- Team: {team}"));
    }
    if let Some(p) = issue.priority {
        facts.push(format!("- Priority: {}", priority_name(p)));
    }
    if let Some(a) = &issue.assignee {
        facts.push(format!("- Assignee: {a}"));
    }
    if !issue.url.is_empty() {
        facts.push(format!("- Link: {}", issue.url));
    }
    if !facts.is_empty() {
        md.push_str(&facts.join("\n"));
        md.push_str("\n\n");
    }
    md.push_str("## Description\n\n");
    match str_at(node, "/description")
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        Some(d) => md.push_str(d),
        None => md.push_str("_No description._"),
    }
    md.push('\n');
    let comments = nodes_at(node, "/comments/nodes");
    let mut comments: Vec<&Value> = comments
        .iter()
        .filter(|c| str_at(c, "/body").is_some_and(|b| !b.trim().is_empty()))
        .collect();
    comments.sort_by_key(|c| str_at(c, "/createdAt").and_then(parse_rfc3339).unwrap_or(0));
    if !comments.is_empty() {
        md.push_str("\n## Comments\n");
        for c in comments {
            let who = str_at(c, "/user/displayName")
                .or_else(|| str_at(c, "/user/name"))
                .unwrap_or("Someone");
            let when = str_at(c, "/createdAt")
                .map(|t| t.get(..10).unwrap_or(t).to_owned())
                .unwrap_or_default();
            md.push_str(&format!(
                "\n**{who}** ({when}):\n\n{}\n",
                str_at(c, "/body").unwrap_or_default().trim()
            ));
        }
    }
    md
}

/// `2026-01-02T03:04:05.678Z` (or with an offset) → Unix milliseconds.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, rest) = s.split_once(['T', 't', ' '])?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let mo: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    // Split the time from its zone.
    let (time, offset_secs) = if let Some(t) = rest.strip_suffix(['Z', 'z']) {
        (t, 0)
    } else {
        let i = rest.rfind(['+', '-'])?;
        let (t, z) = rest.split_at(i);
        let sign = if z.starts_with('-') { -1 } else { 1 };
        let (zh, zm) = z[1..].split_once(':').unwrap_or((&z[1..], "0"));
        (
            t,
            sign * (zh.parse::<i64>().ok()? * 3600 + zm.parse::<i64>().ok()? * 60),
        )
    };
    let mut t = time.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let sec = t.next().unwrap_or("0");
    let (whole, frac) = sec.split_once('.').unwrap_or((sec, ""));
    let secs: i64 = whole.parse().ok()?;
    let ms: i64 = format!("{frac:0<3}").get(..3)?.parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&day) {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400 + h * 3600 + mi * 60 + secs) - offset_secs) * 1000 + ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339("2026-12-03T10:20:30.5Z"),
            Some(1_796_293_230_500)
        );
        assert_eq!(
            parse_rfc3339("2026-12-03T12:20:30+02:00"),
            parse_rfc3339("2026-12-03T10:20:30Z")
        );
        assert_eq!(parse_rfc3339("nope"), None);
    }

    #[test]
    fn identifiers() {
        assert!(is_identifier("ENG-123"));
        assert!(is_identifier("eng-1"));
        assert!(!is_identifier("login bug"));
        assert!(!is_identifier("-12"));
        assert!(!is_identifier("ENG-"));
        assert!(!is_identifier("1A-2"));
    }

    #[test]
    fn markdown() {
        let node = serde_json::json!({
            "id": "abc", "identifier": "ENG-7", "title": "Login fails", "url": "https://linear.app/x/issue/ENG-7",
            "priority": 2, "updatedAt": "2026-01-02T00:00:00.000Z",
            "state": {"name": "In Progress"}, "team": {"key": "ENG", "name": "Engineering"},
            "assignee": {"name": "Ada", "displayName": "ada"},
            "description": "Steps:\n1. open\n2. fail",
            "comments": {"nodes": [
                {"body": "Second", "createdAt": "2026-01-03T00:00:00Z", "user": {"name": "Bo"}},
                {"body": "First", "createdAt": "2026-01-02T00:00:00Z", "user": {"name": "Ada", "displayName": "ada"}},
                {"body": " ", "createdAt": "2026-01-04T00:00:00Z", "user": null}
            ]}
        });
        let issue = parse_issue(&node).unwrap();
        assert_eq!(issue.team, "ENG");
        assert_eq!(issue.assignee.as_deref(), Some("ada"));
        assert_eq!(issue.priority, Some(2));
        let md = issue_markdown(&issue, &node);
        assert!(md.starts_with(
            "# ENG-7: Login fails\n\n- State: In Progress\n- Team: Engineering\n- Priority: High"
        ));
        assert!(md.contains("## Description\n\nSteps:\n1. open\n2. fail\n"));
        let first = md.find("First").unwrap();
        let second = md.find("Second").unwrap();
        assert!(first < second, "comments oldest first");
        assert!(md.contains("**ada** (2026-01-02):"));
        let bare =
            serde_json::json!({"id": "x", "identifier": "A-1", "title": "T", "description": null});
        let md = issue_markdown(&parse_issue(&bare).unwrap(), &bare);
        assert!(md.contains("_No description._"));
        assert!(!md.contains("## Comments"));
    }
}
