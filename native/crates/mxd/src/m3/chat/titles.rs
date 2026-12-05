//! Generated chat titles and "Retry in new chat" summaries, both through
//! the sidecar's `complete` (protocols §5.4.3 "Titles").

use std::sync::Arc;
use std::time::Duration;

use mx_proto::local::SendMode;
use mx_proto::m3::chat::{TitleSource, UserOrigin};
use mx_proto::m4::chat::{ForkFallback, ForkMode, ForkedItemData};
use mx_proto::sidecar::{CompleteParams, CompleteResult};
use mx_proto::{ChatItem, Session};
use mx_store::{Queries, SessionPatch};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::session::tabs;

/// The longest generated title.
pub const MAX_TITLE_CHARS: usize = 40;
/// The most transcript text a retry summary reads (the newest part).
pub const MAX_SUMMARY_INPUT_CHARS: usize = 100_000;
/// The model alias for titles.
pub const TITLE_MODEL: &str = "haiku";
const COMPLETE_TIMEOUT: Duration = Duration::from_secs(90);

/// The prompt asking for a chat title.
pub fn title_prompt(message: &str) -> String {
    let msg: String = message.chars().take(4000).collect();
    format!(
        "Write a short title (at most 6 words, under 40 characters) for a coding chat that starts \
         with the message below. Use sentence case, no quotes, no trailing punctuation. Reply with \
         the title only.\n\nMessage:\n{msg}"
    )
}

/// Cleans a model's title: one line, no quotes or trailing period, ≤ 40
/// characters (cut at a word when possible).
pub fn clean_generated_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line
        .trim_start_matches(|c: char| c == '#' || c.is_whitespace())
        .strip_prefix("Title:")
        .map(str::trim)
        .unwrap_or(line.trim_start_matches(|c: char| c == '#' || c.is_whitespace()));
    let t = line
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”' | '*'))
        .trim()
        .trim_end_matches(['.', '!', ':'])
        .trim();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        return None;
    }
    if t.chars().count() <= MAX_TITLE_CHARS {
        return Some(t);
    }
    let cut: String = t.chars().take(MAX_TITLE_CHARS).collect();
    let at_word = match cut.rfind(' ') {
        Some(i) if i >= MAX_TITLE_CHARS / 2 => cut[..i].to_owned(),
        _ => cut,
    };
    Some(at_word.trim_end_matches([',', ';', '-', ' ']).to_owned())
}

async fn complete(
    d: &Daemon,
    prompt: String,
    model: Option<&str>,
    max_tokens: u32,
) -> ApiResult<String> {
    let v = d
        .sidecar
        .request(
            "complete",
            &CompleteParams {
                prompt,
                model: model.map(str::to_owned),
                max_tokens: Some(max_tokens),
            },
            COMPLETE_TIMEOUT,
        )
        .await?;
    Ok(serde_json::from_value::<CompleteResult>(v)?.text)
}

/// After a session's first user message: generate its title in the
/// background, unless it has one (`generated` or `user`), it already tried
/// in this daemon run, or `enterprisePrivacy` is on.
pub fn maybe_generate(d: &Arc<Daemon>, session_id: &str, title_source: TitleSource, message: &str) {
    if title_source != TitleSource::Workspace || message.trim().is_empty() {
        return;
    }
    {
        let mut t = d.m3.chat.titled.lock().unwrap_or_else(|e| e.into_inner());
        if !t.insert(session_id.to_owned()) {
            return;
        }
    }
    let (d, sid, message) = (d.clone(), session_id.to_owned(), message.to_owned());
    tokio::spawn(async move {
        if d.settings()
            .await
            .map(|s| s.m3.enterprise_privacy)
            .unwrap_or(true)
        {
            return;
        }
        let title = match complete(&d, title_prompt(&message), Some(TITLE_MODEL), 30).await {
            Ok(raw) => clean_generated_title(&raw),
            Err(e) => {
                tracing::info!(session = %sid, "no generated title: {}", e.message());
                None
            }
        };
        let Some(title) = title else { return };
        let r = d
            .store
            .write_async(move |w| {
                let s = w.get_session(&sid)?;
                // A user rename (or another title) won the race.
                if s.title_source != TitleSource::Workspace {
                    return Ok(false);
                }
                w.update_session(
                    &sid,
                    SessionPatch {
                        title: Some(title),
                        title_source: Some(TitleSource::Generated),
                        ..Default::default()
                    },
                )?;
                Ok(true)
            })
            .await;
        match r {
            Ok(true) => d.state_changed(),
            Ok(false) => {}
            Err(e) => tracing::warn!("could not store a generated title: {e}"),
        }
    });
}

/// The transcript as plain text for a summary (newest `max` characters).
pub fn transcript_text(items: &[ChatItem], max: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for i in items {
        match i {
            ChatItem::User { text, .. } => lines.push(format!("User: {text}")),
            ChatItem::Assistant { text, .. } => lines.push(format!("Assistant: {text}")),
            ChatItem::Tool { name, summary, .. } => lines.push(format!("(tool {name}: {summary})")),
            _ => {}
        }
    }
    let all = lines.join("\n\n");
    let n = all.chars().count();
    if n <= max {
        all
    } else {
        all.chars().skip(n - max).collect()
    }
}

/// The prompt asking for a hand-over summary.
pub fn summary_prompt(transcript: &str) -> String {
    format!(
        "Below is a conversation between a user and a coding agent working in a git worktree. \
         Write a concise hand-over for a new agent that continues the work: the goal, what was \
         done (files and decisions), what failed, and the next steps. Use short markdown \
         sections. Do not invent details.\n\n<conversation>\n{transcript}\n</conversation>"
    )
}

/// The first message of the new chat.
pub fn retry_message(summary: &str) -> String {
    format!(
        "This chat continues earlier work in this workspace. Here is a summary of the previous \
         chat:\n\n{}\n\nContinue from where it left off.",
        summary.trim()
    )
}

/// `session.retryInNewChat`: summarize, open a new tab, send the summary.
pub async fn retry_in_new_chat(d: &Arc<Daemon>, session_id: &str) -> ApiResult<Session> {
    let sid = session_id.to_owned();
    let (src, items) = d
        .store
        .read_async(move |r| Ok((r.get_session(&sid)?, r.session_items(&sid)?)))
        .await?;
    let text = transcript_text(&items, MAX_SUMMARY_INPUT_CHARS);
    if text.trim().is_empty() {
        return Err(ApiError::invalid_state(
            "this chat has no messages to carry over",
        ));
    }
    let summary = complete(d, summary_prompt(&text), None, 2000).await?;
    if summary.trim().is_empty() {
        return Err(ApiError::agent_unavailable(
            "the agent returned an empty summary",
        ));
    }
    let new = tabs::create_in(
        d,
        &src.workspace_id,
        tabs::NewTab {
            title: None,
            model: src.model.clone(),
            effort: src.effort,
            permission_mode: Some(src.permission_mode),
            fast_mode: src.fast_mode,
            activate: true,
            forked_from: None,
            inherit: false,
            agent: Some(src.agent.clone()),
            strict: false,
        },
    )
    .await?;
    crate::session::send_text(
        d,
        &new.id,
        retry_message(&summary),
        SendMode::Queue,
        UserOrigin::RetryInNewChat,
    )
    .await?;
    let id = new.id.clone();
    Ok(d.store.read_async(move |r| r.get_session(&id)).await?)
}

/// The items of a chat up to the end of `turn_id` (inclusive).
pub fn items_through_turn(items: &[ChatItem], turn_id: &str) -> Vec<ChatItem> {
    match items
        .iter()
        .position(|i| matches!(i, ChatItem::Turn { id, .. } if id == turn_id))
    {
        Some(end) => items[..=end].to_vec(),
        None => items.to_vec(),
    }
}

/// The first message of a chat forked into a new workspace.
pub fn fork_message(summary: Option<&str>) -> String {
    match summary.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => format!(
            "This workspace continues earlier work. Here is a summary of the chat it was forked \
             from, up to the fork point:\n\n{s}\n\nContinue from there."
        ),
        None => "This workspace continues earlier work from another workspace; its files are as \
                 they were at the fork point. Look at the recent changes and continue."
            .to_owned(),
    }
}

/// The conversation of a chat ready to be carried into a new worktree: the
/// source transcript file, the SDK id and the uuid to resume at.
struct Carry {
    file: std::path::PathBuf,
    resume_at: String,
}

/// Why a conversation cannot be carried over (logged; the fork falls back
/// to the summary).
fn carry(
    src: &Session,
    src_ws: &mx_proto::Workspace,
    events: &[mx_store::SessionEventRow],
    turn_id: &str,
) -> Result<Carry, &'static str> {
    let sdk = src
        .sdk_session_id
        .as_deref()
        .ok_or("the chat has no agent conversation yet")?;
    let resume_at = tabs::turn_last_assistant_uuid(events, turn_id)
        .ok_or("the agent did not answer in that turn")?;
    let projects = crate::m4::chat::fork::claude_projects_dir();
    let file = crate::m4::chat::fork::find_transcript(&projects, &src_ws.path, sdk)
        .ok_or("the agent's transcript file is missing")?;
    Ok(Carry { file, resume_at })
}

/// `session.fork {target: "workspace"}`: a new workspace from the turn's
/// end checkpoint (lifecycle's `checkpoint` source).
///
/// M4 (protocols §6.4.3): with `mode: conversation` (the default) the new
/// workspace's first chat resumes a copy of the SDK conversation and shows
/// the source's items through the fork turn. When that is not possible (no
/// conversation, no transcript file, a failed copy) or with `mode: summary`,
/// its first message carries a summary of the chat up to that turn (none
/// under `enterprisePrivacy` or when the summary fails) and the result says
/// `fallback: summary`. Either way the first chat records `forkedFrom` and
/// starts with the `forked` row.
pub async fn fork_to_workspace(
    d: &Arc<Daemon>,
    src: &Session,
    turn_id: &str,
    mode: ForkMode,
) -> ApiResult<(mx_proto::Workspace, Option<ForkFallback>)> {
    let (sid, wid) = (src.id.clone(), src.workspace_id.clone());
    let (items, ws, events) = d
        .store
        .read_async(move |r| {
            Ok((
                r.session_items(&sid)?,
                r.get_workspace(&wid)?,
                r.list_events(&sid, false)?,
            ))
        })
        .await?;
    let carried = match mode {
        ForkMode::Summary => None,
        ForkMode::Conversation => match carry(src, &ws, &events, turn_id) {
            Ok(c) => Some(c),
            Err(why) => {
                tracing::info!(session = %src.id, "fork falls back to a summary: {why}");
                None
            }
        },
    };
    let summary = if carried.is_some() {
        None
    } else {
        let private = d
            .settings()
            .await
            .map(|s| s.m3.enterprise_privacy)
            .unwrap_or(true);
        let text = transcript_text(
            &items_through_turn(&items, turn_id),
            MAX_SUMMARY_INPUT_CHARS,
        );
        if private || text.trim().is_empty() {
            None
        } else {
            match complete(d, summary_prompt(&text), None, 2000).await {
                Ok(s) => Some(s),
                Err(e) => {
                    tracing::warn!(session = %src.id, "fork summary failed: {}", e.message());
                    None
                }
            }
        }
    };
    let title = if src.title_source != TitleSource::Workspace && !src.title.trim().is_empty() {
        src.title.clone()
    } else {
        ws.title.clone()
    };
    let conversation = carried.is_some();
    // No task, mode or model for lifecycle: its first-chat step would race
    // the chat created below (it can finish before that chat exists and
    // open a second one). The chat carries the mode and model; a summary
    // goes into it once the worktree is ready (`send_when_ready`).
    let created = crate::workspace::create(
        d,
        mx_proto::local::WorkspaceCreateParams {
            repo_id: ws.repo_id.clone(),
            title: Some(format!("{} (fork)", title.trim())),
            source: Some(mx_proto::m3::lifecycle::WorkspaceSourceInput::Checkpoint {
                workspace_id: src.workspace_id.clone(),
                session_id: src.id.clone(),
                turn_id: turn_id.to_owned(),
            }),
            ..Default::default()
        },
    )
    .await?;
    // The first chat exists right away and records where it came from;
    // lifecycle sends the task into it once the worktree is ready.
    let first = tabs::create_in(
        d,
        &created.id,
        tabs::NewTab {
            title: (conversation && src.title_source != TitleSource::Workspace)
                .then(|| src.title.clone()),
            model: src.model.clone(),
            effort: src.effort,
            permission_mode: Some(src.permission_mode),
            fast_mode: src.fast_mode,
            activate: true,
            forked_from: Some(mx_proto::m3::chat::ForkedFrom {
                session_id: src.id.clone(),
                turn_id: turn_id.to_owned(),
            }),
            inherit: false,
            agent: Some(src.agent.clone()),
            strict: false,
        },
    )
    .await?;
    // The conversation file under the new worktree's project folder.
    let new_sdk = crate::new_id();
    let copied = match &carried {
        Some(c) => {
            let (file, old, new, id) = (
                c.file.clone(),
                ws.path.clone(),
                created.path.clone(),
                new_sdk.clone(),
            );
            let projects = crate::m4::chat::fork::claude_projects_dir();
            match blocking(move || {
                crate::m4::chat::fork::copy_transcript(&file, &projects, &id, &old, &new)
            })
            .await
            {
                Ok(_) => true,
                Err(e) => {
                    tracing::warn!(session = %src.id, "could not copy the conversation: {}", e.message());
                    false
                }
            }
        }
        None => false,
    };
    let mut history = copied
        .then(|| crate::m4::chat::fork::history_through_turn(&events, turn_id, crate::new_id));
    // The copied turns' checkpoints, copied under the new chat's names so
    // they outlive the source (deleting it removes `session-<src>-*`).
    let mut copied_cps: Vec<(String, mx_store::CheckpointPhase, String, String)> = Vec::new();
    if let Some(h) = history.as_mut() {
        let (src_id, pairs, nid) = (src.id.clone(), h.turns.clone(), first.id.clone());
        let recorded = d
            .store
            .read_async(move |r| {
                let mut out = Vec::new();
                for (old, new) in &pairs {
                    for phase in [
                        mx_store::CheckpointPhase::Start,
                        mx_store::CheckpointPhase::End,
                    ] {
                        if let Some(cp) = r.get_checkpoint(&src_id, old, phase)? {
                            out.push((new.clone(), phase, cp));
                        }
                    }
                }
                Ok(out)
            })
            .await
            .unwrap_or_default();
        let roots = crate::session::m4::roots(d, &ws);
        let jobs: Vec<_> = recorded
            .into_iter()
            .filter_map(|(new_turn, phase, cp)| {
                let from = crate::m4::chat::fork::checkpoint_id_from_ref(&cp.ref_name)?.to_owned();
                let to = crate::m4::chat::fork::copied_checkpoint_id(&nid, &new_turn, phase);
                Some((new_turn, phase, from, to, cp))
            })
            .collect();
        let done = blocking(move || {
            let mut out = Vec::new();
            for (new_turn, phase, from, to, cp) in jobs {
                let mut first_ok = None;
                for (i, root) in roots.iter().enumerate() {
                    match crate::m4::chat::fork::copy_checkpoint_ref(&root.path, &from, &to) {
                        Ok(commit) if i == 0 => first_ok = Some(commit),
                        Ok(_) => {}
                        Err(e) => tracing::debug!("checkpoint copy {from} → {to}: {e}"),
                    }
                }
                // A copy that failed keeps pointing at the source's ref.
                match first_ok {
                    Some(commit) => out.push((new_turn, phase, from, to, commit)),
                    None => out.push((new_turn, phase, from.clone(), from, cp.commit)),
                }
            }
            Ok::<_, mx_git::Error>(out)
        })
        .await
        .unwrap_or_default();
        let renamed = done
            .iter()
            .map(|(_, _, from, to, _)| (from.clone(), to.clone()))
            .collect();
        crate::m4::chat::fork::rename_checkpoints(h, &renamed);
        copied_cps = done
            .into_iter()
            .map(|(turn, phase, _, to, commit)| (turn, phase, to, commit))
            .collect();
    }
    let data = ForkedItemData {
        from_session_id: src.id.clone(),
        from_workspace_id: src.workspace_id.clone(),
        turn_id: turn_id.to_owned(),
        title: src.title.clone(),
    };
    let uuid = crate::new_id();
    let forked = crate::m4::chat::fork::forked_event(&uuid, &data);
    let nid = first.id.clone();
    let resume_at = carried.map(|c| c.resume_at);
    let lost = carried_lost(conversation, copied);
    d.store
        .write_async(move |w| {
            let ts = w.now();
            w.append_event(&nid, &format!("sdk:{uuid}"), &forked, ts)?;
            if let (Some(h), Some(at)) = (history, resume_at) {
                for e in &h.events {
                    w.append_event(&nid, &e.event_id, &e.event, e.ts)?;
                }
                // Turn diffs and file rollback of the copied turns read
                // the copies of the source's checkpoints.
                for (turn, phase, id, commit) in &copied_cps {
                    w.record_checkpoint(mx_store::NewCheckpoint {
                        id: None,
                        session_id: nid.clone(),
                        turn_id: turn.clone(),
                        phase: *phase,
                        ref_name: mx_git::checkpoint::ref_name(id),
                        commit: commit.clone(),
                    })?;
                }
                w.update_session(
                    &nid,
                    SessionPatch {
                        sdk_session_id: Some(Some(new_sdk)),
                        resume_at: Some(Some(at)),
                        ..Default::default()
                    },
                )?;
            } else if lost {
                w.append_new_event(
                    &nid,
                    &mx_proto::SessionEvent::Notice {
                        level: mx_proto::NoticeLevel::Warning,
                        title: "The conversation could not be copied".to_owned(),
                        text: Some(
                            "The files are as they were at the fork point; the agent starts \
                             without the earlier messages."
                                .to_owned(),
                        ),
                    },
                )?;
            }
            Ok(())
        })
        .await?;
    d.state_changed();
    let id = created.id.clone();
    let created = d
        .store
        .read_async(move |r| r.get_workspace(&id))
        .await
        .unwrap_or(created);
    tracing::debug!(session = %first.id, conversation = copied, "forked chat created");
    if !copied {
        // The summary (or the plain "continue" note) is the first message.
        send_when_ready(
            d.clone(),
            created.id.clone(),
            first.id.clone(),
            fork_message(summary.as_deref()),
        );
    }
    Ok((created, (!copied).then_some(ForkFallback::Summary)))
}

/// How long a forked workspace may take to become ready (worktree, files,
/// setup script) before its first message is dropped.
const READY_WAIT: Duration = Duration::from_secs(6 * 60 * 60);

/// Sends `text` into `session_id` once workspace `ws_id` is ready; gives
/// up when it fails, is archived or deleted, or the chat closed.
fn send_when_ready(d: Arc<Daemon>, ws_id: String, session_id: String, text: String) {
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + READY_WAIT;
        let mut shutdown = d.shutdown_signal();
        loop {
            let (w, s) = (ws_id.clone(), session_id.clone());
            let r = d
                .store
                .read_async(move |r| Ok((r.get_workspace(&w)?, r.get_session(&s)?)))
                .await;
            let (ws, session) = match r {
                Ok(v) => v,
                Err(_) => return,
            };
            if session.closed_at.is_some() {
                return;
            }
            match ws.state {
                mx_proto::WorkspaceState::Ready => break,
                // Still being made (a failed setup may be retried).
                mx_proto::WorkspaceState::Initializing
                | mx_proto::WorkspaceState::SettingUp
                | mx_proto::WorkspaceState::Failed => {}
                _ => return,
            }
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!(workspace = %ws_id, "forked workspace never became ready");
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                _ = shutdown.changed() => return,
            }
        }
        let r = async {
            let h = d.session(&session_id).await?;
            h.send(mx_proto::local::SessionSendParams {
                session_id: session_id.clone(),
                text,
                client_message_id: format!("fork-{ws_id}"),
                mode: None,
                attachments: None,
                origin: None,
            })
            .await
        }
        .await;
        if let Err(e) = r {
            tracing::warn!(session = %session_id, "could not send the fork summary: {}", e.message());
        }
    });
}

/// A conversation that was going to be carried over but whose copy failed
/// after the workspace was created (no summary was prepared for it).
fn carried_lost(conversation: bool, copied: bool) -> bool {
    conversation && !copied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_cleaned() {
        assert_eq!(
            clean_generated_title("\"Fix the login redirect.\"\n").as_deref(),
            Some("Fix the login redirect")
        );
        assert_eq!(
            clean_generated_title("Title: Add dark mode").as_deref(),
            Some("Add dark mode")
        );
        let long = clean_generated_title(
            "Investigate the flaky integration tests in the payments service today",
        )
        .unwrap();
        assert!(long.chars().count() <= MAX_TITLE_CHARS, "{long}");
        assert!(!long.ends_with(' '));
        assert_eq!(clean_generated_title("  \n  "), None);
    }

    #[test]
    fn transcript_keeps_the_newest_text() {
        let t = "a".repeat(10) + "b";
        assert_eq!(
            transcript_text(
                &[ChatItem::User {
                    id: "u".into(),
                    ts: 0,
                    text: t,
                    delivery: mx_proto::UserDelivery::Sent,
                    attachments: None,
                    origin: None,
                }],
                3
            ),
            "aab"
        );
    }
}
