//! GitHub review threads of a PR (protocols.md §5.4.4
//! `workspace.reviewThreads`, `workspace.resolveThread`) over
//! `gh api graphql`.

use std::path::Path;

use mx_proto::m3::git::{ReviewSide, ReviewThread, ReviewThreadComment};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::gh::{gh_failure, parse_time, run_gh};
use crate::pr::GhConfig;

const THREAD_FIELDS: &str = "id path line originalLine diffSide isResolved isOutdated
  comments(first: 50) { nodes { id body createdAt url author { login avatarUrl } } }";

fn threads_query() -> String {
    format!(
        "query($owner: String!, $name: String!, $number: Int!) {{
  repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{
    reviewThreads(first: 100) {{ nodes {{ {THREAD_FIELDS} }} }}
  }} }}
}}"
    )
}

fn resolve_mutation(resolve: bool) -> String {
    let op = if resolve {
        "resolveReviewThread"
    } else {
        "unresolveReviewThread"
    };
    format!(
        "mutation($threadId: ID!) {{ {op}(input: {{threadId: $threadId}}) {{ thread {{ {THREAD_FIELDS} }} }} }}"
    )
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn line_of(v: &Value, k: &str) -> Option<u32> {
    v.get(k)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

/// One `PullRequestReviewThread` node.
pub fn parse_thread(v: &Value) -> Option<ReviewThread> {
    let id = str_of(v, "id");
    if id.is_empty() {
        return None;
    }
    let comments: Vec<ReviewThreadComment> = v
        .pointer("/comments/nodes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|c| ReviewThreadComment {
                    id: str_of(c, "id").to_owned(),
                    author: c
                        .pointer("/author/login")
                        .and_then(Value::as_str)
                        .unwrap_or("ghost")
                        .to_owned(),
                    avatar_url: c
                        .pointer("/author/avatarUrl")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    body: str_of(c, "body").to_owned(),
                    created_at: parse_time(str_of(c, "createdAt")).unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default();
    let url = v
        .pointer("/comments/nodes/0/url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    Some(ReviewThread {
        id: id.to_owned(),
        path: str_of(v, "path").to_owned(),
        line: line_of(v, "line"),
        original_line: line_of(v, "originalLine"),
        side: if str_of(v, "diffSide") == "LEFT" {
            ReviewSide::Old
        } else {
            ReviewSide::New
        },
        is_resolved: v
            .get("isResolved")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_outdated: v
            .get("isOutdated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        url,
        comments,
    })
}

/// The threads in a GraphQL answer of the threads query.
pub fn parse_threads(v: &Value) -> Vec<ReviewThread> {
    v.pointer("/data/repository/pullRequest/reviewThreads/nodes")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(parse_thread).collect())
        .unwrap_or_default()
}

fn graphql(cwd: &Path, gh: &GhConfig, fields: &[String], query: &str) -> Result<Value> {
    let q = format!("query={query}");
    let mut args: Vec<&str> = vec!["api", "graphql"];
    for f in fields {
        args.push("-F");
        args.push(f);
    }
    args.push("-f");
    args.push(&q);
    let out = run_gh(cwd, gh, &args)?;
    if !out.success() {
        return Err(gh_failure("api graphql", &out));
    }
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Unexpected(format!("gh api graphql JSON: {e}")))?;
    if let Some(errors) = v.get("errors").and_then(Value::as_array)
        && !errors.is_empty()
        && v.get("data").is_none_or(Value::is_null)
    {
        let msg = errors
            .iter()
            .filter_map(|e| e.get("message").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(Error::op(
            mx_proto::ErrorReason::GhFailed,
            Some("failed"),
            format!("GitHub said: {msg}"),
            None,
        ));
    }
    Ok(v)
}

/// The review threads of PR `number`, in GitHub's order.
pub fn review_threads(cwd: &Path, number: u64, gh: &GhConfig) -> Result<Vec<ReviewThread>> {
    let v = graphql(
        cwd,
        gh,
        &[
            "owner={owner}".into(),
            "name={repo}".into(),
            format!("number={number}"),
        ],
        &threads_query(),
    )?;
    Ok(parse_threads(&v))
}

/// Resolves (or reopens) a thread; returns it as GitHub now has it.
pub fn resolve_thread(
    cwd: &Path,
    thread_id: &str,
    resolved: bool,
    gh: &GhConfig,
) -> Result<ReviewThread> {
    if thread_id.is_empty() || thread_id.contains(char::is_whitespace) {
        return Err(Error::InvalidName {
            kind: "thread",
            name: thread_id.to_owned(),
        });
    }
    let v = graphql(
        cwd,
        gh,
        &[format!("threadId={thread_id}")],
        &resolve_mutation(resolved),
    )?;
    let op = if resolved {
        "resolveReviewThread"
    } else {
        "unresolveReviewThread"
    };
    v.pointer(&format!("/data/{op}/thread"))
        .and_then(parse_thread)
        .ok_or_else(|| Error::not_found(format!("review thread {thread_id}")))
}

/// The unresolved threads as one message for the agent ("Add all comments
/// to chat"); empty when there are none.
pub fn threads_message(threads: &[ReviewThread]) -> String {
    let open: Vec<&ReviewThread> = threads.iter().filter(|t| !t.is_resolved).collect();
    if open.is_empty() {
        return String::new();
    }
    let mut s = String::from("Address these review comments on the pull request:\n");
    for t in open {
        let line = t.line.or(t.original_line);
        s.push_str(&format!(
            "\n## `{}`{}\n",
            t.path,
            line.map(|l| format!(" line {l}")).unwrap_or_default()
        ));
        for c in &t.comments {
            s.push_str(&format!("- {}: {}\n", c.author, c.body.trim()));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn threads_mapping() {
        let v = json!({"data": {"repository": {"pullRequest": {"reviewThreads": {"nodes": [
            {"id": "T1", "path": "src/a.rs", "line": 4, "originalLine": 3, "diffSide": "RIGHT",
             "isResolved": false, "isOutdated": false,
             "comments": {"nodes": [{"id": "C1", "body": "Rename this", "createdAt": "2025-01-02T03:04:05Z",
                "url": "https://github.com/o/r/pull/1#discussion_r1", "author": {"login": "ann", "avatarUrl": "https://a"}}]}},
            {"id": "T2", "path": "b.rs", "line": null, "originalLine": 9, "diffSide": "LEFT",
             "isResolved": true, "isOutdated": true, "comments": {"nodes": [{"id": "C2", "body": "x", "author": null}]}},
            {"id": ""}
        ]}}}}});
        let t = parse_threads(&v);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].line, Some(4));
        assert_eq!(t[0].side, ReviewSide::New);
        assert_eq!(t[0].url, "https://github.com/o/r/pull/1#discussion_r1");
        assert_eq!(t[0].comments[0].author, "ann");
        assert_eq!(t[0].comments[0].created_at, 1_735_787_045_000);
        assert_eq!(t[1].line, None);
        assert_eq!(t[1].side, ReviewSide::Old);
        assert!(t[1].is_resolved && t[1].is_outdated);
        assert_eq!(t[1].comments[0].author, "ghost");

        let m = threads_message(&t);
        assert!(m.contains("`src/a.rs` line 4"), "{m}");
        assert!(m.contains("- ann: Rename this"));
        assert!(!m.contains("b.rs"));
        assert_eq!(threads_message(&t[1..]), "");
    }
}
