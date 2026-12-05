//! AI code review (`workspace.review`, feature `agentReview`) and
//! `workspace.suggestCommitMessage`.

use std::sync::Arc;
use std::time::Duration;

use mx_proto::local::{DiffScope, SendMode};
use mx_proto::m3::chat::UserOrigin;
use mx_proto::m3::git::{SuggestCommitMessageResult, WorkspaceReviewParams, WorkspaceReviewResult};
use mx_proto::sidecar::{CompleteParams, CompleteResult};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::session::api::{SessionCreateOpts, create_tab, send_text};

/// The most diff text a commit message is written from.
pub const COMMIT_DIFF_BYTES: usize = 50 * 1024;

/// User-level then repo-level text of one prompt kind, joined.
pub fn custom_text(user: Option<&str>, repo: Option<&str>) -> Option<String> {
    let parts: Vec<&str> = [user, repo]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The review prompt: read the diff with GetWorkspaceDiff, leave
/// DiffComments, summarize; then the user's and repo's instructions.
pub fn review_prompt(base_ref: &str, custom: Option<&str>) -> String {
    let mut s = format!(
        "Review the changes on this branch against `{base_ref}` as a careful senior reviewer.\n\n\
         1. Call the `GetWorkspaceDiff` tool to read the full diff (read files for context when needed).\n\
         2. For each real problem (bugs, missing error handling, security issues, broken edge cases, \
         unclear code worth changing), call `DiffComment` on the exact file and line with a short, \
         specific comment and a suggested fix.\n\
         3. Don't comment on style nits a formatter would fix, and don't change any files.\n\
         4. Finish with a brief summary: what the change does, the most important issues, and \
         whether it looks ready to merge."
    );
    if let Some(c) = custom {
        s.push_str("\n\nAdditional review instructions:\n");
        s.push_str(c);
    }
    s
}

/// `workspace.review`: a new chat tab running the review prompt with
/// `model` (default `Settings.reviewModel`).
pub async fn review(d: &Arc<Daemon>, p: WorkspaceReviewParams) -> ApiResult<WorkspaceReviewResult> {
    let (ws, _) = crate::m2::live_workspace(d, &p.id).await?;
    let rid = ws.repo_id.clone();
    let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
    let settings = d.settings().await?;
    let model = p
        .model
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .or(settings.m3.review_model.clone());
    let custom = custom_text(
        settings.m3.prompts.code_review.as_deref(),
        repo.settings.prompts.code_review.as_deref(),
    );
    let target = super::diff::diff_target(d, &ws);
    let base_ref = format!("origin/{target}");
    let session = create_tab(
        d,
        &ws.id,
        SessionCreateOpts {
            title: Some("Code review".into()),
            model,
            activate: true,
            ..Default::default()
        },
    )
    .await?;
    send_text(
        d,
        &session.id,
        review_prompt(&base_ref, custom.as_deref()),
        SendMode::Auto,
        UserOrigin::Review,
    )
    .await?;
    Ok(WorkspaceReviewResult {
        session_id: session.id,
    })
}

/// Turns a model's answer into a commit message: no code fences, no
/// surrounding quotes, a subject of at most 72 characters.
pub fn clean_commit_message(text: &str) -> String {
    let mut t = text.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let rest = rest.split_once('\n').map(|(_, r)| r).unwrap_or("");
        t = rest.trim_end().strip_suffix("```").unwrap_or(rest).trim();
    }
    let t = t.trim_matches('"').trim();
    let mut lines = t.lines();
    let subject = lines.next().unwrap_or("").trim();
    let subject: String = if subject.chars().count() > 72 {
        subject.chars().take(71).collect::<String>() + "…"
    } else {
        subject.to_owned()
    };
    let body: Vec<&str> = lines.collect();
    let body = body.join("\n").trim().to_owned();
    if body.is_empty() {
        subject
    } else {
        format!("{subject}\n\n{body}")
    }
}

/// `workspace.suggestCommitMessage`: a message for the uncommitted changes
/// (staged and unstaged, ≤ 50 KB of diff) from the sidecar's `complete`.
pub async fn suggest_commit_message(
    d: &Arc<Daemon>,
    id: &str,
    repo: Option<&str>,
) -> ApiResult<SuggestCommitMessageResult> {
    let t = crate::m4::git::member::live(d, id, repo).await?;
    let diff = super::diff::diff_text_member(
        d,
        &t.ws.id,
        repo,
        DiffScope::Uncommitted,
        &[],
        COMMIT_DIFF_BYTES,
    )
    .await?;
    if diff.trim().is_empty() {
        return Err(ApiError::invalid_state("there are no uncommitted changes"));
    }
    let prompt = format!(
        "Write a git commit message for this diff. Use the imperative mood. First line: a summary of \
         at most 72 characters. Then, only if the change needs it, a blank line and a few short \
         lines on why. Answer with the message only, no quotes or code fences.\n\n{diff}"
    );
    let v = d
        .sidecar
        .request(
            "complete",
            &CompleteParams {
                prompt,
                model: None,
                max_tokens: Some(300),
            },
            Duration::from_secs(60),
        )
        .await?;
    let r: CompleteResult = serde_json::from_value(v)?;
    let message = clean_commit_message(&r.text);
    if message.is_empty() {
        return Err(ApiError::internal("the agent suggested an empty message"));
    }
    Ok(SuggestCommitMessageResult { message })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts() {
        assert_eq!(custom_text(None, None), None);
        assert_eq!(custom_text(Some(" a "), Some("")), Some("a".into()));
        assert_eq!(custom_text(Some("a"), Some("b")), Some("a\n\nb".into()));
        let p = review_prompt("origin/main", Some("Check SQL"));
        assert!(p.contains("GetWorkspaceDiff") && p.contains("DiffComment"));
        assert!(p.contains("origin/main"));
        assert!(p.ends_with("Check SQL"));
    }

    #[test]
    fn commit_messages() {
        assert_eq!(clean_commit_message("\"Fix the thing\""), "Fix the thing");
        assert_eq!(
            clean_commit_message("```\nAdd login\n\nBecause.\n```"),
            "Add login\n\nBecause."
        );
        let long = "x".repeat(100);
        assert_eq!(clean_commit_message(&long).chars().count(), 72);
    }
}
