//! The local-control tools of the built-in `multiplex` MCP server
//! (protocols.md §6.4.5 "Local control"): what lets one agent run and
//! coordinate other chats and manage the app the way the user does. They
//! sit next to M3's workspace tools (`m3/agent/tools.rs`), behind the same
//! `allowAgentsEditWorkspaces` gate and plan-mode rule.
//!
//! - Chats: `WhoAmI`, `GetSessions`, `ListSessionMessages`,
//!   `SendSessionMessage`, `WaitForSessions`, `CancelSessions`,
//!   `RenameSessions`, `ArchiveSessions`, `ListModels`.
//! - Workspaces and sidebar: `GetWorkspaces`, `ListSections`,
//!   `CreateSection`, `RenameSections`, `DeleteSections`.
//! - Pull requests: `ListWorkspacePullRequests`, `UnlinkPullRequests`.
//! - Repositories: `AddRepository`, `CloneRepository`, `CreateProject`,
//!   `AddRepositoriesToProject`, `UpdateRepositorySetupScript`.
//! - Artifacts: `ListWorkspaceArtifacts`, `PublishArtifact`, and the org
//!   template library (`ListArtifactTemplates`, `GetArtifactTemplates`,
//!   `CreateArtifactTemplate`, `UpdateArtifactTemplates`,
//!   `DeleteArtifactTemplates`).
//!
//! Writes go through the daemon's own methods ([`local`]), so a tool
//! checks and does exactly what the same action in the app does. A tool
//! never sends to, stops, archives or waits for the calling chat itself.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mx_proto::chat::{ChatItem, InteractionStatus, NoticeLevel, TurnOutcome};
use mx_proto::local::{SendMode, SessionCreateParams};
use mx_proto::m4::AgentKind;
use mx_proto::rpc::Request;
use mx_proto::sidecar::{MultiplexToolDef, ToolCallResult};
use mx_proto::{Effort, PermissionMode, Session, SessionStatus, Workspace};
use mx_store::Queries;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// Every local-control tool, in definition order.
pub const TOOLS: &[&str] = &[
    "WhoAmI",
    "GetSessions",
    "ListSessionMessages",
    "SendSessionMessage",
    "WaitForSessions",
    "CancelSessions",
    "RenameSessions",
    "ArchiveSessions",
    "ListModels",
    "GetWorkspaces",
    "ListSections",
    "CreateSection",
    "RenameSections",
    "DeleteSections",
    "ListWorkspacePullRequests",
    "UnlinkPullRequests",
    "AddRepository",
    "CloneRepository",
    "CreateProject",
    "AddRepositoriesToProject",
    "UpdateRepositorySetupScript",
    "ListWorkspaceArtifacts",
    "PublishArtifact",
    "ListArtifactTemplates",
    "GetArtifactTemplates",
    "CreateArtifactTemplate",
    "UpdateArtifactTemplates",
    "DeleteArtifactTemplates",
];

/// Tools that need the user's OK on every call (a permission card).
pub const ASK: &[&str] = &[
    "ArchiveSessions",
    "DeleteSections",
    "UnlinkPullRequests",
    "AddRepository",
    "CloneRepository",
    "CreateProject",
    "AddRepositoriesToProject",
    "UpdateRepositorySetupScript",
    "PublishArtifact",
    "CreateArtifactTemplate",
    "UpdateArtifactTemplates",
    "DeleteArtifactTemplates",
];

/// Tools offered only when `artifactsEnabled` is on.
pub const ARTIFACT_TOOLS: &[&str] = &[
    "PublishArtifact",
    "ListArtifactTemplates",
    "GetArtifactTemplates",
    "CreateArtifactTemplate",
    "UpdateArtifactTemplates",
    "DeleteArtifactTemplates",
];

/// Read-only tools whose names don't start with `Get`/`List`.
pub const READ_ONLY_EXTRA: &[&str] = &["WhoAmI", "WaitForSessions"];

pub const MAX_IDS: usize = 100;
pub const MAX_WAIT_IDS: usize = 50;
pub const DEFAULT_WAIT_MS: u64 = 45_000;
pub const MAX_WAIT_MS: u64 = 50_000;
const WAIT_POLL: Duration = Duration::from_millis(400);
pub const DEFAULT_MESSAGES: usize = 40;
pub const MAX_MESSAGES: usize = 200;
/// Longest text of one message in `ListSessionMessages`.
pub const MAX_MESSAGE_CHARS: usize = 4_000;
/// Longest last reply in `GetSessions` / `WaitForSessions`.
const MAX_LAST_REPLY_CHARS: usize = 1_500;
/// A template's HTML (the cloud's limit).
const MAX_TEMPLATE_BYTES: u64 = 512 * 1024;
/// How long `CloneRepository` waits for its clone before answering.
const CLONE_WAIT: Duration = Duration::from_secs(120);

pub fn is_control(tool: &str) -> bool {
    TOOLS.contains(&tool)
}

pub fn is_read_only(tool: &str) -> bool {
    READ_ONLY_EXTRA.contains(&tool)
}

fn def(name: &str, description: &str, props: Value, required: &[&str]) -> MultiplexToolDef {
    MultiplexToolDef {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: json!({"type": "object", "properties": props, "required": required, "additionalProperties": false}),
    }
}

fn ids(max: usize, what: &str) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": max, "description": what})
}

/// The local-control tools' schemas, in [`TOOLS`] order.
pub fn definitions() -> Vec<MultiplexToolDef> {
    vec![
        def(
            "WhoAmI",
            "Returns your own chat: its id, workspace, repository, branch, folder, model, agent and permission mode. Other tools take these ids.",
            json!({}),
            &[],
        ),
        def(
            "GetSessions",
            "Returns chats by id (in any local workspace), in input order: title, workspace, agent, model, state (idle, running, waitingForUser or error), whether it is archived, and the end of its last reply. Ids it can't find are listed in missingIds.",
            json!({"ids": ids(MAX_IDS, "Chat ids from ListSessions or CreateSession.")}),
            &["ids"],
        ),
        def(
            "ListSessionMessages",
            "Reads another chat's transcript: user and assistant messages, tool calls (summarized, without their output), errors and pending questions, oldest first. By default the newest messages; page back with beforeIndex, or read only what's new with afterIndex (the lastIndex you saw). Long messages are cut.",
            json!({
                "sessionId": {"type": "string"},
                "beforeIndex": {"type": "integer", "minimum": 0, "description": "Only messages before this index (older history)."},
                "afterIndex": {"type": "integer", "minimum": 0, "description": "Only messages after this index (what's new)."},
                "limit": {"type": "integer", "minimum": 1, "maximum": MAX_MESSAGES, "description": "At most this many messages (default 40)."}
            }),
            &["sessionId"],
        ),
        def(
            "SendSessionMessage",
            "Sends a message to another chat as if the user typed it; its transcript shows it came from an agent. A working chat gets it during its current turn (steer) unless mode is queue, which waits for the turn to end. Then use WaitForSessions and ListSessionMessages to read the answer.",
            json!({
                "sessionId": {"type": "string"},
                "message": {"type": "string"},
                "mode": {"type": "string", "enum": ["steer", "queue"], "description": "steer (default): deliver during the current turn. queue: after it."}
            }),
            &["sessionId", "message"],
        ),
        def(
            "WaitForSessions",
            "Waits until chats settle (idle, waiting for the user, or failed), then returns them as GetSessions does. With until anySettled it returns as soon as one has settled. timedOut is true when they hadn't settled in time: call it again to keep waiting.",
            json!({
                "ids": ids(MAX_WAIT_IDS, "Chat ids to wait for."),
                "until": {"type": "string", "enum": ["allSettled", "anySettled"], "description": "Default allSettled."},
                "timeoutMs": {"type": "integer", "minimum": 1000, "maximum": MAX_WAIT_MS, "description": "Default 45000."}
            }),
            &["ids"],
        ),
        def(
            "CancelSessions",
            "Stops the current turn of other chats, as the user's Stop button does. Their queued messages stay queued.",
            json!({"ids": ids(MAX_IDS, "Chat ids.")}),
            &["ids"],
        ),
        def(
            "RenameSessions",
            "Renames chats (their tab titles).",
            json!({"sessions": {"type": "array", "minItems": 1, "maxItems": MAX_IDS, "items": {
                "type": "object", "additionalProperties": false, "required": ["id", "title"],
                "properties": {"id": {"type": "string"}, "title": {"type": "string"}}
            }}}),
            &["sessions"],
        ),
        def(
            "ArchiveSessions",
            "Closes chats (their transcripts are kept and they can be reopened from the workspace's chat history). A working chat is refused; stop it first. The user approves each call.",
            json!({"ids": ids(MAX_IDS, "Chat ids.")}),
            &["ids"],
        ),
        def(
            "ListModels",
            "Lists the agents and models new chats can use (the model ids CreateSession and CreateWorkspace take), with each model's effort levels.",
            json!({}),
            &[],
        ),
        def(
            "GetWorkspaces",
            "Returns workspaces by id, in input order: title, repository, branch and target branch, state, status, section, folder, diff stats, pull request, the repositories of a project workspace, and its open chats with their states. Ids it can't find are listed in missingIds.",
            json!({"ids": ids(MAX_IDS, "Workspace ids from ListWorkspaces.")}),
            &["ids"],
        ),
        def(
            "ListSections",
            "Lists the sidebar sections, in the sidebar's order. A workspace's sectionId names its section.",
            json!({}),
            &[],
        ),
        def(
            "CreateSection",
            "Creates a sidebar section at the end of the list, to move workspaces into with MoveWorkspaceToSection. Check ListSections for a fitting one first.",
            json!({"name": {"type": "string", "description": "1–60 characters."}}),
            &["name"],
        ),
        def(
            "RenameSections",
            "Renames sidebar sections.",
            json!({"sections": {"type": "array", "minItems": 1, "maxItems": MAX_IDS, "items": {
                "type": "object", "additionalProperties": false, "required": ["id", "name"],
                "properties": {"id": {"type": "string"}, "name": {"type": "string"}}
            }}}),
            &["sections"],
        ),
        def(
            "DeleteSections",
            "Deletes sidebar sections; their workspaces move out of any section. The user approves each call.",
            json!({"ids": ids(MAX_IDS, "Section ids from ListSections.")}),
            &["ids"],
        ),
        def(
            "ListWorkspacePullRequests",
            "Lists the pull requests linked to a workspace (default: this one), one per repository of a project workspace, with their state and checks when known.",
            json!({"workspaceId": {"type": "string"}}),
            &[],
        ),
        def(
            "UnlinkPullRequests",
            "Unlinks a workspace's pull request in Multiplex (the pull request itself is untouched). Default: this workspace; repositoryId picks one repository of a project workspace. The user approves each call.",
            json!({"workspaceId": {"type": "string"}, "repositoryId": {"type": "string"}}),
            &[],
        ),
        def(
            "AddRepository",
            "Adds a git repository folder on this Mac to Multiplex, as Open folder in the app does, and returns it. The folder must exist and be a git repository; nothing is initialized for you. The user approves each call.",
            json!({"path": {"type": "string", "description": "Absolute path (~ is expanded)."}}),
            &["path"],
        ),
        def(
            "CloneRepository",
            "Clones a git repository into a new folder and adds it to Multiplex, as Clone in the app does, waiting up to 2 minutes. A longer clone keeps going: its job id is returned and the repository appears in ListRepositories once done. The user approves each call.",
            json!({
                "url": {"type": "string"},
                "parentDirectory": {"type": "string", "description": "Absolute folder to clone into (default: Multiplex's repositories folder)."},
                "name": {"type": "string", "description": "Folder name (default: from the URL)."}
            }),
            &["url"],
        ),
        def(
            "CreateProject",
            "Creates a project: two or more repositories from ListRepositories that workspaces span together (one worktree each, on one branch name). The user approves each call.",
            json!({"name": {"type": "string"}, "repositoryIds": {"type": "array", "items": {"type": "string"}, "minItems": 2}}),
            &["name", "repositoryIds"],
        ),
        def(
            "AddRepositoriesToProject",
            "Adds repositories to a project (new workspaces get them; existing ones don't change). The user approves each call.",
            json!({"projectId": {"type": "string"}, "repositoryIds": {"type": "array", "items": {"type": "string"}, "minItems": 1}}),
            &["projectId", "repositoryIds"],
        ),
        def(
            "UpdateRepositorySetupScript",
            "Replaces a repository's setup script, the shell script Multiplex runs in every new workspace (default: this workspace's repository). An empty script removes it. The user approves each call.",
            json!({"repoId": {"type": "string"}, "script": {"type": "string"}}),
            &["script"],
        ),
        def(
            "ListWorkspaceArtifacts",
            "Lists a workspace's artifacts (default: this one): the files in its .multiplex/ folder that Multiplex shows, such as reports, plans, pages and screenshots, newest first. Paths are worktree-relative.",
            json!({"workspaceId": {"type": "string"}}),
            &[],
        ),
        def(
            "PublishArtifact",
            "Publishes an HTML or Markdown artifact from this workspace's .multiplex/ folder to Multiplex Cloud as its next version, and returns its link. Visibility: private (default), org (your organization) or public (anyone with the link). Needs the user signed in to Multiplex. The user approves each call.",
            json!({
                "path": {"type": "string", "description": "Worktree-relative, inside .multiplex/ (.html, .htm or .md)."},
                "title": {"type": "string"},
                "visibility": {"type": "string", "enum": ["private", "org", "public"]}
            }),
            &["path"],
        ),
        def(
            "ListArtifactTemplates",
            "Lists your organization's artifact templates (id, name, description). Read one with GetArtifactTemplates.",
            json!({}),
            &[],
        ),
        def(
            "GetArtifactTemplates",
            "Returns organization artifact templates by id with their HTML, in input order. Ids it can't find are listed in missingIds.",
            json!({"ids": ids(20, "Template ids from ListArtifactTemplates.")}),
            &["ids"],
        ),
        def(
            "CreateArtifactTemplate",
            "Saves a page in this workspace as a new artifact template of your organization, for everyone to start from. Use it when the user asks to keep a page design for reuse. Needs an organization admin. The user approves each call.",
            json!({
                "name": {"type": "string", "description": "1–100 characters."},
                "description": {"type": "string"},
                "htmlPath": {"type": "string", "description": "An HTML file in this workspace (worktree-relative or absolute), at most 512 KB."}
            }),
            &["name", "htmlPath"],
        ),
        def(
            "UpdateArtifactTemplates",
            "Changes organization artifact templates: only the fields you pass change (htmlPath replaces the HTML with a file from this workspace). Needs an organization admin. The user approves each call.",
            json!({"templates": {"type": "array", "minItems": 1, "maxItems": 20, "items": {
                "type": "object", "additionalProperties": false, "required": ["id"],
                "properties": {"id": {"type": "string"}, "name": {"type": "string"}, "description": {"type": "string"}, "htmlPath": {"type": "string"}}
            }}}),
            &["templates"],
        ),
        def(
            "DeleteArtifactTemplates",
            "Deletes organization artifact templates. Needs an organization admin. The user approves each call.",
            json!({"ids": ids(20, "Template ids from ListArtifactTemplates.")}),
            &["ids"],
        ),
    ]
}

// ---- plumbing ------------------------------------------------------------------------

type Out = Result<ToolCallResult, ToolCallResult>;

fn text(v: impl Into<String>) -> ToolCallResult {
    ToolCallResult::text(v)
}

fn json_text(v: &impl serde::Serialize) -> ToolCallResult {
    text(serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".to_owned()))
}

fn fail(v: impl Into<String>) -> ToolCallResult {
    ToolCallResult::error(v)
}

fn api(e: ApiError) -> ToolCallResult {
    fail(e.message().to_owned())
}

fn store_err(e: mx_store::StoreError) -> ToolCallResult {
    api(e.into())
}

fn input<T: for<'de> Deserialize<'de>>(v: &Value) -> Result<T, ToolCallResult> {
    let v = if v.is_null() {
        Value::Object(Default::default())
    } else {
        v.clone()
    };
    serde_json::from_value(v).map_err(|e| fail(format!("Invalid input: {e}")))
}

/// Non-empty, deduplicated ids (in input order), at most `max`.
fn id_list(ids: Vec<String>, max: usize) -> Result<Vec<String>, ToolCallResult> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        let id = id.trim().to_owned();
        if !id.is_empty() && !out.contains(&id) {
            out.push(id);
        }
    }
    if out.is_empty() {
        return Err(fail("Name at least one id."));
    }
    if out.len() > max {
        return Err(fail(format!("At most {max} ids per call.")));
    }
    Ok(out)
}

/// Runs a daemon method as a client would (`server::dispatch`), so a tool
/// gets the same checks and effects as the app's action. The internal
/// client subscribes to nothing and is gone when the call returns.
pub fn local<'a>(
    d: &'a Arc<Daemon>,
    method: &'a str,
    params: Value,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ApiResult<Value>> + Send + 'a>> {
    // Boxed and declared `Send`: `server::dispatch` can reach this function
    // again (through `agent.internalToolCall`), and a recursive future
    // needs a box with a known type.
    Box::pin(async move {
        let req = Request::new(0i64, method, params).map_err(ApiError::from)?;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = d.hub.register(tx);
        let r = crate::server::dispatch(d, &client, &req).await;
        d.hub.unregister(client.id);
        r
    })
}

/// A batch's answer: an error result when every item failed.
fn batch(results: Vec<Value>) -> Out {
    let any_ok = results.iter().any(|r| r["ok"] == true);
    let out = json_text(&results);
    if any_ok || results.is_empty() {
        Ok(out)
    } else {
        Err(ToolCallResult {
            is_error: Some(true),
            ..out
        })
    }
}

fn ok_item(id: &str) -> Value {
    json!({"id": id, "ok": true})
}

fn err_item(id: &str, e: impl std::fmt::Display) -> Value {
    json!({"id": id, "ok": false, "error": e.to_string()})
}

// ---- chat state ----------------------------------------------------------------------

/// A chat's state as the tools report it.
pub fn session_state(s: &Session) -> &'static str {
    match s.status {
        SessionStatus::Working | SessionStatus::Cancelling => "running",
        SessionStatus::NeedsPermission
        | SessionStatus::NeedsAnswer
        | SessionStatus::NeedsPlanReview => "waitingForUser",
        SessionStatus::Error => "error",
        SessionStatus::Idle if s.waiting_for.is_some() => "waitingForUser",
        SessionStatus::Idle if s.queued_count > 0 && !s.queue_paused => "running",
        SessionStatus::Idle => "idle",
    }
}

/// Whether [`session_state`] is settled (nothing to wait for).
pub fn is_settled(state: &str) -> bool {
    state != "running"
}

fn agent_name(a: &AgentKind) -> String {
    serde_json::to_value(a)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "claude".to_owned())
}

fn enum_name(v: impl serde::Serialize) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// The last assistant text of a transcript, cut to `max` characters.
fn last_reply(items: &[ChatItem], max: usize) -> Option<String> {
    items.iter().rev().find_map(|i| match i {
        ChatItem::Assistant {
            text,
            parent_tool_use_id: None,
            ..
        } if !text.trim().is_empty() => Some(tail_chars(text.trim(), max)),
        _ => None,
    })
}

/// The end of `s` (at most `max` characters), with `…` when cut.
fn tail_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_owned();
    }
    let rest: String = s.chars().skip(n - max + 1).collect();
    format!("…{rest}")
}

async fn session_json(d: &Arc<Daemon>, s: &Session, caller: &Session) -> Value {
    let (sid, wid) = (s.id.clone(), s.workspace_id.clone());
    let (items, ws) = d
        .store
        .read_async(move |r| Ok::<_, mx_store::StoreError>((r.session_items(&sid)?, r.get_workspace(&wid).ok())))
        .await
        .unwrap_or_default();
    let state = session_state(s);
    json!({
        "id": s.id,
        "title": s.title,
        "workspaceId": s.workspace_id,
        "workspaceTitle": ws.as_ref().map(|w| w.title.clone()),
        "agent": agent_name(&s.agent),
        "model": s.model,
        "permissionMode": enum_name(s.permission_mode),
        "state": state,
        "queued": s.queued_count,
        "archived": s.closed_at.is_some(),
        "unread": s.unread,
        "current": s.id == caller.id,
        "lastReply": last_reply(&items, MAX_LAST_REPLY_CHARS),
        "updatedAt": s.updated_at,
    })
}

/// One transcript item as a message of `ListSessionMessages`, or `None`
/// for rows that say nothing (thinking, turn markers without an error…).
fn message_of(index: usize, item: &ChatItem) -> Option<Value> {
    let cut = |s: &str| truncate(s.trim(), MAX_MESSAGE_CHARS);
    Some(match item {
        ChatItem::User {
            text,
            origin,
            attachments,
            ..
        } => {
            let mut m = json!({"index": index, "role": "user", "text": cut(text)});
            if let Some(o) = origin {
                m["origin"] = enum_name(o);
            }
            if let Some(a) = attachments.as_ref().filter(|a| !a.is_empty()) {
                m["attachments"] = json!(a);
            }
            m
        }
        ChatItem::Assistant {
            text,
            parent_tool_use_id,
            ..
        } => {
            if text.trim().is_empty() {
                return None;
            }
            let mut m = json!({"index": index, "role": "assistant", "text": cut(text)});
            if parent_tool_use_id.is_some() {
                m["subagent"] = json!(true);
            }
            m
        }
        ChatItem::Tool {
            name,
            summary,
            status,
            ..
        } => json!({"index": index, "role": "tool", "tool": name, "text": cut(summary), "status": enum_name(status)}),
        ChatItem::Interaction {
            interaction,
            status: InteractionStatus::Pending,
            ..
        } => {
            let what = match interaction {
                mx_proto::chat::Interaction::Permission { summary, .. } => {
                    format!("Waiting for the user to allow: {summary}")
                }
                mx_proto::chat::Interaction::Question { questions } => format!(
                    "Waiting for the user to answer: {}",
                    questions
                        .iter()
                        .map(|q| q.question.as_str())
                        .collect::<Vec<_>>()
                        .join(" / ")
                ),
                _ => "Waiting for the user to review a plan.".to_owned(),
            };
            json!({"index": index, "role": "waiting", "text": cut(&what)})
        }
        ChatItem::Turn {
            outcome: TurnOutcome::Error,
            error,
            ..
        } => json!({"index": index, "role": "error", "text": cut(error.as_deref().unwrap_or("The turn failed."))}),
        ChatItem::Turn {
            outcome: TurnOutcome::Interrupted,
            ..
        } => json!({"index": index, "role": "notice", "text": "The turn was stopped."}),
        ChatItem::Notice {
            level: NoticeLevel::Error | NoticeLevel::Warning,
            title,
            text,
            ..
        } => {
            let t = match text {
                Some(t) if !t.trim().is_empty() => format!("{title}: {t}"),
                _ => title.clone(),
            };
            json!({"index": index, "role": "error", "text": cut(&t)})
        }
        _ => return None,
    })
}

fn truncate(s: &str, max: usize) -> String {
    mx_proto::chat::truncate_chars(s, max)
}

/// A page of messages: `items[lo..hi]` mapped, newest `limit` of the range.
pub fn message_page(
    items: &[ChatItem],
    before: Option<usize>,
    after: Option<usize>,
    limit: usize,
) -> Value {
    let hi = before.unwrap_or(items.len()).min(items.len());
    let lo = after.map(|a| a + 1).unwrap_or(0).min(hi);
    let mapped: Vec<Value> = (lo..hi)
        .filter_map(|i| message_of(i, &items[i]))
        .collect();
    // With afterIndex, read forward from it; otherwise the newest first.
    let (page, more_before, more_after) = if after.is_some() {
        let page: Vec<Value> = mapped.iter().take(limit).cloned().collect();
        let more_after = mapped.len() > limit;
        (page, lo > 0, more_after)
    } else {
        let skip = mapped.len().saturating_sub(limit);
        let page: Vec<Value> = mapped.iter().skip(skip).cloned().collect();
        (page, skip > 0 || lo > 0, hi < items.len())
    };
    let first = page.first().and_then(|m| m["index"].as_u64());
    let last_shown = page.last().and_then(|m| m["index"].as_u64());
    json!({
        "messages": page,
        "lastIndex": items.len().checked_sub(1),
        "nextBeforeIndex": if more_before { first } else { None },
        "nextAfterIndex": if more_after { last_shown } else { None },
    })
}

// ---- calls ---------------------------------------------------------------------------

/// Runs one local-control tool for `caller` (in `workspace`). The gate and
/// the plan-mode rule were checked by the caller.
pub async fn run(
    d: &Arc<Daemon>,
    tool: &str,
    v: &Value,
    caller: &Session,
    workspace: &Workspace,
) -> Out {
    match tool {
        "WhoAmI" => {
            let rid = workspace.repo_id.clone();
            let repo = d.store.read_async(move |r| r.get_repo(&rid)).await.ok();
            Ok(json_text(&json!({
                "sessionId": caller.id,
                "title": caller.title,
                "agent": agent_name(&caller.agent),
                "model": caller.model,
                "permissionMode": enum_name(caller.permission_mode),
                "workspaceId": workspace.id,
                "workspaceShortId": workspace.short_label(),
                "workspaceTitle": workspace.title,
                "branch": workspace.branch,
                "targetBranch": workspace.target_branch,
                "path": workspace.path,
                "repoId": workspace.repo_id,
                "repoName": repo.map(|r| r.display_name.unwrap_or(r.name)),
                "projectId": workspace.project_id,
            })))
        }
        "GetSessions" => {
            #[derive(Deserialize)]
            struct In {
                ids: Vec<String>,
            }
            let i: In = input(v)?;
            let ids = id_list(i.ids, MAX_IDS)?;
            let (found, missing) = load_sessions(d, &ids).await?;
            let mut out = Vec::new();
            for s in &found {
                out.push(session_json(d, s, caller).await);
            }
            Ok(json_text(
                &json!({"sessions": out, "missingIds": missing}),
            ))
        }
        "ListSessionMessages" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                session_id: String,
                before_index: Option<usize>,
                after_index: Option<usize>,
                limit: Option<usize>,
            }
            let i: In = input(v)?;
            let sid = i.session_id.trim().to_owned();
            let items = d
                .store
                .read_async(move |r| {
                    r.get_session(&sid)?;
                    r.session_items(&sid)
                })
                .await
                .map_err(store_err)?;
            let limit = i.limit.unwrap_or(DEFAULT_MESSAGES).clamp(1, MAX_MESSAGES);
            Ok(json_text(&message_page(
                &items,
                i.before_index,
                i.after_index,
                limit,
            )))
        }
        "SendSessionMessage" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                session_id: String,
                message: String,
                mode: Option<String>,
            }
            let i: In = input(v)?;
            if i.session_id == caller.id {
                return Err(fail("You can't send a message to your own chat."));
            }
            if i.message.trim().is_empty() {
                return Err(fail("The message can't be empty."));
            }
            let mode = match i.mode.as_deref() {
                None | Some("steer") => SendMode::Steer,
                Some("queue") => SendMode::Queue,
                Some(o) => return Err(fail(format!("Unknown mode {o}."))),
            };
            let sid = i.session_id.clone();
            let target = d
                .store
                .read_async(move |r| r.get_session(&sid))
                .await
                .map_err(store_err)?;
            if target.closed_at.is_some() {
                return Err(fail(
                    "That chat is archived. Start a new one with CreateSession.",
                ));
            }
            let r = crate::session::send_text(
                d,
                &i.session_id,
                i.message,
                mode,
                crate::session::MessageOrigin::AgentTool,
            )
            .await
            .map_err(api)?;
            Ok(json_text(
                &json!({"sessionId": i.session_id, "sent": serde_json::to_value(r).unwrap_or(Value::Null)}),
            ))
        }
        "WaitForSessions" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                ids: Vec<String>,
                until: Option<String>,
                timeout_ms: Option<u64>,
            }
            let i: In = input(v)?;
            let ids = id_list(i.ids, MAX_WAIT_IDS)?;
            if ids.contains(&caller.id) {
                return Err(fail("You can't wait for your own chat."));
            }
            let any = match i.until.as_deref() {
                None | Some("allSettled") => false,
                Some("anySettled") => true,
                Some(o) => return Err(fail(format!("Unknown until {o}."))),
            };
            let timeout = Duration::from_millis(
                i.timeout_ms
                    .unwrap_or(DEFAULT_WAIT_MS)
                    .clamp(1_000, MAX_WAIT_MS),
            );
            let start = Instant::now();
            let (found, missing, timed_out) = loop {
                let (found, missing) = load_sessions(d, &ids).await?;
                let settled = found
                    .iter()
                    .filter(|s| is_settled(session_state(s)))
                    .count();
                let done = if any {
                    settled > 0 || !missing.is_empty()
                } else {
                    settled == found.len()
                };
                if done {
                    break (found, missing, false);
                }
                if start.elapsed() >= timeout {
                    break (found, missing, true);
                }
                let mut shutdown = d.shutdown_signal();
                tokio::select! {
                    _ = tokio::time::sleep(WAIT_POLL) => {}
                    _ = shutdown.changed() => return Err(fail("Multiplex is quitting.")),
                }
            };
            let mut out = Vec::new();
            for s in &found {
                out.push(session_json(d, s, caller).await);
            }
            Ok(json_text(
                &json!({"sessions": out, "missingIds": missing, "timedOut": timed_out}),
            ))
        }
        "CancelSessions" => {
            #[derive(Deserialize)]
            struct In {
                ids: Vec<String>,
            }
            let i: In = input(v)?;
            let mut results = Vec::new();
            for id in id_list(i.ids, MAX_IDS)? {
                if id == caller.id {
                    results.push(err_item(&id, "You can't stop your own chat."));
                    continue;
                }
                let r = async {
                    let h = d.session(&id).await?;
                    h.interrupt().await
                }
                .await;
                results.push(match r {
                    Ok(()) => ok_item(&id),
                    Err(e) => err_item(&id, e.message()),
                });
            }
            batch(results)
        }
        "RenameSessions" => {
            #[derive(Deserialize)]
            struct Item {
                id: String,
                title: String,
            }
            #[derive(Deserialize)]
            struct In {
                sessions: Vec<Item>,
            }
            let i: In = input(v)?;
            if i.sessions.is_empty() || i.sessions.len() > MAX_IDS {
                return Err(fail(format!("Rename 1 to {MAX_IDS} chats per call.")));
            }
            let mut results = Vec::new();
            for it in i.sessions {
                results.push(
                    match crate::session::tabs::rename(d, &it.id, &it.title).await {
                        Ok(s) => json!({"id": it.id, "ok": true, "title": s.title}),
                        Err(e) => err_item(&it.id, e.message()),
                    },
                );
            }
            batch(results)
        }
        "ArchiveSessions" => {
            #[derive(Deserialize)]
            struct In {
                ids: Vec<String>,
            }
            let i: In = input(v)?;
            let mut results = Vec::new();
            for id in id_list(i.ids, MAX_IDS)? {
                if id == caller.id {
                    results.push(err_item(&id, "You can't archive your own chat."));
                    continue;
                }
                results.push(match crate::session::tabs::close(d, &id, false).await {
                    Ok(()) => ok_item(&id),
                    Err(e) => err_item(&id, e.message()),
                });
            }
            batch(results)
        }
        "ListModels" => {
            let claude = crate::m2::models::list(d, false).await;
            let mut out: Vec<Value> = claude
                .models
                .iter()
                .map(|m| {
                    json!({"agent": "claude", "id": m.id, "label": m.label,
                           "efforts": m.efforts, "defaultEffort": m.default_effort,
                           "default": m.id == claude.default_model_id})
                })
                .collect();
            if let Ok(harnesses) = super::harness::list(d).await {
                for h in harnesses
                    .iter()
                    .filter(|h| !h.id.is_claude() && h.available)
                {
                    for m in &h.models {
                        out.push(json!({"agent": agent_name(&h.id), "id": m.id, "label": m.label,
                                        "efforts": Vec::<Effort>::new(), "default": m.id == "default"}));
                    }
                }
            }
            Ok(json_text(&out))
        }
        "GetWorkspaces" => {
            #[derive(Deserialize)]
            struct In {
                ids: Vec<String>,
            }
            let i: In = input(v)?;
            let ids = id_list(i.ids, MAX_IDS)?;
            let rows = d
                .store
                .read_async(move |r| {
                    let mut out = Vec::new();
                    for id in ids {
                        match r.get_workspace(&id) {
                            Ok(w) => {
                                let sessions = r.list_sessions(Some(&w.id))?;
                                out.push(Ok((w, sessions)));
                            }
                            Err(mx_store::StoreError::NotFound { .. }) => out.push(Err(id)),
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(out)
                })
                .await
                .map_err(store_err)?;
            let mut found = Vec::new();
            let mut missing = Vec::new();
            for row in rows {
                match row {
                    Ok((w, sessions)) => found.push(workspace_json(&w, &sessions, workspace)),
                    Err(id) => missing.push(id),
                }
            }
            Ok(json_text(
                &json!({"workspaces": found, "missingIds": missing}),
            ))
        }
        "ListSections" => {
            let sections = d
                .store
                .read_async(|r| mx_store::m3::sections::list(r))
                .await
                .map_err(store_err)?;
            let out: Vec<Value> = sections
                .iter()
                .map(|s| json!({"id": s.id, "name": s.name, "sortOrder": s.sort_order}))
                .collect();
            Ok(json_text(&out))
        }
        "CreateSection" => {
            #[derive(Deserialize)]
            struct In {
                name: String,
            }
            let i: In = input(v)?;
            let s = local(d, "section.create", json!({"name": i.name.trim()}))
                .await
                .map_err(api)?;
            Ok(json_text(&json!({"id": s["id"], "name": s["name"]})))
        }
        "RenameSections" => {
            #[derive(Deserialize)]
            struct Item {
                id: String,
                name: String,
            }
            #[derive(Deserialize)]
            struct In {
                sections: Vec<Item>,
            }
            let i: In = input(v)?;
            if i.sections.is_empty() || i.sections.len() > MAX_IDS {
                return Err(fail(format!("Rename 1 to {MAX_IDS} sections per call.")));
            }
            let mut results = Vec::new();
            for it in i.sections {
                results.push(
                    match local(
                        d,
                        "section.update",
                        json!({"id": it.id, "name": it.name.trim()}),
                    )
                    .await
                    {
                        Ok(s) => json!({"id": it.id, "ok": true, "name": s["name"]}),
                        Err(e) => err_item(&it.id, e.message()),
                    },
                );
            }
            batch(results)
        }
        "DeleteSections" => {
            #[derive(Deserialize)]
            struct In {
                ids: Vec<String>,
            }
            let i: In = input(v)?;
            let mut results = Vec::new();
            for id in id_list(i.ids, MAX_IDS)? {
                results.push(match local(d, "section.delete", json!({"id": id})).await {
                    Ok(_) => ok_item(&id),
                    Err(e) => err_item(&id, e.message()),
                });
            }
            batch(results)
        }
        "ListWorkspacePullRequests" => {
            let w = target_workspace(d, v, workspace).await?;
            Ok(json_text(&pull_requests(&w)))
        }
        "UnlinkPullRequests" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                workspace_id: Option<String>,
                repository_id: Option<String>,
            }
            let i: In = input(v)?;
            let wid = i.workspace_id.unwrap_or_else(|| workspace.id.clone());
            let mut p = json!({"id": wid});
            if let Some(r) = i.repository_id {
                p["repoId"] = json!(r);
            }
            local(d, "workspace.prUnlink", p).await.map_err(api)?;
            Ok(text(
                "Unlinked the pull request in Multiplex. The pull request itself is unchanged.",
            ))
        }
        "AddRepository" => {
            #[derive(Deserialize)]
            struct In {
                path: String,
            }
            let i: In = input(v)?;
            let p = crate::paths::expand_home(i.path.trim());
            if !p.is_absolute() {
                return Err(fail("path must be absolute."));
            }
            let repo = local(d, "repo.add", json!({"path": p.to_string_lossy()}))
                .await
                .map_err(api)?;
            Ok(json_text(&repo_json(&repo)))
        }
        "CloneRepository" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                url: String,
                parent_directory: Option<String>,
                name: Option<String>,
            }
            let i: In = input(v)?;
            let mut p = json!({"url": i.url.trim()});
            if let Some(dir) = i.parent_directory.filter(|s| !s.trim().is_empty()) {
                p["parentDir"] = json!(crate::paths::expand_home(dir.trim()).to_string_lossy());
            }
            if let Some(n) = i.name.filter(|s| !s.trim().is_empty()) {
                p["name"] = json!(n.trim());
            }
            let job = local(d, "repo.clone", p).await.map_err(api)?;
            let job_id = job["id"].as_str().unwrap_or_default().to_owned();
            clone_result(d, &job_id).await
        }
        "CreateProject" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                name: String,
                repository_ids: Vec<String>,
            }
            let i: In = input(v)?;
            let project = local(
                d,
                "project.create",
                json!({"name": i.name.trim(), "repoIds": i.repository_ids}),
            )
            .await
            .map_err(api)?;
            Ok(json_text(&project))
        }
        "AddRepositoriesToProject" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                project_id: String,
                repository_ids: Vec<String>,
            }
            let i: In = input(v)?;
            let list = local(d, "project.list", json!({})).await.map_err(api)?;
            let project = list["projects"]
                .as_array()
                .and_then(|ps| ps.iter().find(|p| p["id"] == json!(i.project_id)))
                .cloned()
                .ok_or_else(|| {
                    fail(format!(
                        "No project {}. Create one with CreateProject.",
                        i.project_id
                    ))
                })?;
            let mut repo_ids: Vec<String> = project["repoIds"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|r| r.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let before = repo_ids.len();
            for r in i.repository_ids {
                let r = r.trim().to_owned();
                if !r.is_empty() && !repo_ids.contains(&r) {
                    repo_ids.push(r);
                }
            }
            if repo_ids.len() == before {
                return Ok(text("The project already has those repositories."));
            }
            let project = local(
                d,
                "project.update",
                json!({"id": i.project_id, "repoIds": repo_ids}),
            )
            .await
            .map_err(api)?;
            Ok(json_text(&project))
        }
        "UpdateRepositorySetupScript" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                repo_id: Option<String>,
                script: String,
            }
            let i: In = input(v)?;
            let id = i.repo_id.unwrap_or_else(|| workspace.repo_id.clone());
            let repo = local(
                d,
                "repo.update",
                json!({"id": id, "settings": {"setupScript": i.script}}),
            )
            .await
            .map_err(api)?;
            let script = repo["settings"]["setupScript"].as_str().unwrap_or("");
            Ok(text(if script.trim().is_empty() {
                "Removed the setup script. New workspaces start without one.".to_owned()
            } else {
                "Saved the setup script. New workspaces run it; existing ones can run it again from the setup log.".to_owned()
            }))
        }
        "ListWorkspaceArtifacts" => {
            let w = target_workspace(d, v, workspace).await?;
            let r = local(d, "workspace.artifacts", json!({"id": w.id}))
                .await
                .map_err(api)?;
            let mut list: Vec<Value> = r["artifacts"].as_array().cloned().unwrap_or_default();
            list.sort_by_key(|a| std::cmp::Reverse(a["mtime"].as_i64().unwrap_or(0)));
            Ok(json_text(
                &json!({"workspaceId": w.id, "artifacts": list, "archived": r["archived"]}),
            ))
        }
        "PublishArtifact" => {
            #[derive(Deserialize)]
            struct In {
                path: String,
                title: Option<String>,
                visibility: Option<String>,
            }
            let i: In = input(v)?;
            artifacts_on(d).await?;
            let visibility = i.visibility.unwrap_or_else(|| "private".to_owned());
            if !["private", "org", "public"].contains(&visibility.as_str()) {
                return Err(fail(format!("Unknown visibility {visibility}.")));
            }
            let mut p = json!({"workspaceId": workspace.id, "path": i.path.trim().trim_start_matches("./"), "visibility": visibility});
            if let Some(t) = i.title.filter(|t| !t.trim().is_empty()) {
                p["title"] = json!(t.trim());
            }
            let r = local(d, "artifact.publish", p).await.map_err(api)?;
            Ok(json_text(&r))
        }
        "ListArtifactTemplates" => {
            artifacts_on(d).await?;
            team_org(d).await?;
            let out: Vec<Value> = crate::m4::cloud::org_templates(d)
                .iter()
                .map(|t| json!({"id": t.id, "name": t.name, "description": t.description, "updatedAt": t.updated_at}))
                .collect();
            Ok(json_text(&out))
        }
        "GetArtifactTemplates" => {
            #[derive(Deserialize)]
            struct In {
                ids: Vec<String>,
            }
            let i: In = input(v)?;
            artifacts_on(d).await?;
            team_org(d).await?;
            let templates = crate::m4::cloud::org_templates(d);
            let mut found = Vec::new();
            let mut missing = Vec::new();
            for id in id_list(i.ids, 20)? {
                let Some(t) = templates.iter().find(|t| t.id == id) else {
                    missing.push(id);
                    continue;
                };
                match crate::m4::cloud::org_template_html(d, &t.id).await {
                    Ok(html) => found.push(
                        json!({"id": t.id, "name": t.name, "description": t.description, "html": html}),
                    ),
                    Err(e) => found.push(json!({"id": t.id, "name": t.name, "error": e.message()})),
                }
            }
            Ok(json_text(
                &json!({"templates": found, "missingIds": missing}),
            ))
        }
        "CreateArtifactTemplate" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                name: String,
                description: Option<String>,
                html_path: String,
            }
            let i: In = input(v)?;
            artifacts_on(d).await?;
            let org = team_org(d).await?;
            let html = read_html(workspace, &i.html_path).await?;
            let mut p = json!({"orgId": org, "name": i.name.trim(), "html": html});
            if let Some(desc) = i.description.filter(|s| !s.trim().is_empty()) {
                p["description"] = json!(desc.trim());
            }
            let t = local(d, "org.saveTemplate", p).await.map_err(api)?;
            Ok(json_text(
                &json!({"id": t["id"], "name": t["name"], "description": t["description"]}),
            ))
        }
        "UpdateArtifactTemplates" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Item {
                id: String,
                name: Option<String>,
                description: Option<String>,
                html_path: Option<String>,
            }
            #[derive(Deserialize)]
            struct In {
                templates: Vec<Item>,
            }
            let i: In = input(v)?;
            artifacts_on(d).await?;
            let org = team_org(d).await?;
            if i.templates.is_empty() || i.templates.len() > 20 {
                return Err(fail("Update 1 to 20 templates per call."));
            }
            let known = crate::m4::cloud::org_templates(d);
            let mut results = Vec::new();
            for it in i.templates {
                let Some(cur) = known.iter().find(|t| t.id == it.id) else {
                    results.push(err_item(&it.id, "No such template."));
                    continue;
                };
                let html = match &it.html_path {
                    Some(p) => match read_html(workspace, p).await {
                        Ok(h) => h,
                        Err(e) => {
                            results.push(err_item(&it.id, first_text(&e)));
                            continue;
                        }
                    },
                    // Empty HTML keeps the template's own.
                    None => String::new(),
                };
                let mut p = json!({"orgId": org, "id": it.id,
                    "name": it.name.as_deref().map(str::trim).unwrap_or(&cur.name),
                    "html": html});
                match it.description.or_else(|| cur.description.clone()) {
                    Some(desc) => p["description"] = json!(desc),
                    None => {}
                }
                results.push(match local(d, "org.saveTemplate", p).await {
                    Ok(_) => ok_item(&it.id),
                    Err(e) => err_item(&it.id, e.message()),
                });
            }
            batch(results)
        }
        "DeleteArtifactTemplates" => {
            #[derive(Deserialize)]
            struct In {
                ids: Vec<String>,
            }
            let i: In = input(v)?;
            artifacts_on(d).await?;
            let org = team_org(d).await?;
            let mut results = Vec::new();
            for id in id_list(i.ids, 20)? {
                results.push(
                    match local(d, "org.deleteTemplate", json!({"orgId": org, "id": id})).await {
                        Ok(_) => ok_item(&id),
                        Err(e) => err_item(&id, e.message()),
                    },
                );
            }
            batch(results)
        }
        other => Err(fail(format!("Unknown tool {other}."))),
    }
}

/// `CreateSession` with an optional harness: a new chat in `workspace_id`
/// (default: the caller's) that gets `prompt`.
#[allow(clippy::too_many_arguments)]
pub async fn create_session(
    d: &Arc<Daemon>,
    workspace_id: String,
    prompt: String,
    model: Option<String>,
    effort: Option<Effort>,
    permission_mode: Option<PermissionMode>,
    agent: Option<AgentKind>,
) -> Out {
    let s = crate::session::api::create(
        d,
        SessionCreateParams {
            workspace_id: workspace_id.clone(),
            title: None,
            model,
            effort,
            permission_mode,
            activate: Some(false),
            fork: None,
            agent,
            strict: None,
        },
    )
    .await
    .map_err(api)?;
    let sent = crate::session::send_text(
        d,
        &s.id,
        prompt,
        SendMode::Auto,
        crate::session::MessageOrigin::AgentTool,
    )
    .await;
    let mut out = json!({"sessionId": s.id, "workspaceId": workspace_id, "agent": agent_name(&s.agent)});
    if let Err(e) = sent {
        out["messageError"] = json!(format!(
            "The chat was created but the message wasn't sent: {}. Retry with SendSessionMessage.",
            e.message()
        ));
    }
    Ok(json_text(&out))
}

fn first_text(r: &ToolCallResult) -> String {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| v["content"][0]["text"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "failed".to_owned())
}

/// Sessions by id, in input order, and the ids not found.
async fn load_sessions(
    d: &Arc<Daemon>,
    ids: &[String],
) -> Result<(Vec<Session>, Vec<String>), ToolCallResult> {
    let ids = ids.to_vec();
    d.store
        .read_async(move |r| {
            let mut found = Vec::new();
            let mut missing = Vec::new();
            for id in ids {
                match r.get_session(&id) {
                    Ok(s) => found.push(s),
                    Err(mx_store::StoreError::NotFound { .. }) => missing.push(id),
                    Err(e) => return Err(e),
                }
            }
            Ok((found, missing))
        })
        .await
        .map_err(store_err)
}

/// `workspaceId` of the input, else the caller's workspace.
async fn target_workspace(
    d: &Arc<Daemon>,
    v: &Value,
    own: &Workspace,
) -> Result<Workspace, ToolCallResult> {
    match v
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != own.id)
    {
        None => Ok(own.clone()),
        Some(id) => {
            let id = id.to_owned();
            d.store
                .read_async(move |r| r.get_workspace(&id))
                .await
                .map_err(store_err)
        }
    }
}

fn workspace_json(w: &Workspace, sessions: &[Session], own: &Workspace) -> Value {
    let chats: Vec<Value> = sessions
        .iter()
        .filter(|s| s.closed_at.is_none())
        .map(|s| json!({"id": s.id, "title": s.title, "agent": agent_name(&s.agent), "state": session_state(s)}))
        .collect();
    let members: Option<Vec<Value>> = w.members.as_ref().map(|ms| {
        ms.iter()
            .map(|m| json!({"repoId": m.repo_id, "dir": m.dir, "path": m.path, "branch": m.branch, "state": m.state, "prUrl": m.pr_url}))
            .collect()
    });
    json!({
        "id": w.id,
        "shortId": w.short_label(),
        "title": w.title,
        "repoId": w.repo_id,
        "projectId": w.project_id,
        "branch": w.branch,
        "targetBranch": w.target_branch,
        "state": w.state,
        "failure": w.failure,
        "status": w.status,
        "sectionId": w.section_id,
        "path": w.path,
        "stats": w.stats,
        "archived": w.archived_at.is_some(),
        "pullRequest": w.pr.as_ref().map(|p| json!({"number": p.number, "url": p.url, "title": p.title, "state": p.state}))
            .or_else(|| w.pr_url.as_ref().map(|u| json!({"url": u}))),
        "members": members,
        "sessions": chats,
        "current": w.id == own.id,
    })
}

/// The pull requests linked to a workspace (one per project member).
pub fn pull_requests(w: &Workspace) -> Value {
    let mut out = Vec::new();
    if let Some(p) = &w.pr {
        out.push(json!({"repoId": w.repo_id, "number": p.number, "url": p.url, "title": p.title,
                        "state": p.state, "checks": p.checks, "reviewDecision": p.review_decision,
                        "provenance": w.linked_pr.as_ref().map(|l| l.provenance)}));
    } else if let Some(l) = &w.linked_pr {
        out.push(json!({"repoId": w.repo_id, "number": l.number, "url": l.url, "provenance": l.provenance}));
    } else if let Some(u) = &w.pr_url {
        out.push(json!({"repoId": w.repo_id, "url": u}));
    }
    for m in w.members.iter().flatten() {
        if m.repo_id == w.repo_id {
            continue;
        }
        if let Some(u) = &m.pr_url {
            out.push(json!({"repoId": m.repo_id, "url": u, "dir": m.dir}));
        }
    }
    json!({"workspaceId": w.id, "pullRequests": out})
}

fn repo_json(r: &Value) -> Value {
    json!({"id": r["id"], "name": r["displayName"].as_str().or(r["name"].as_str()), "path": r["path"], "defaultBranch": r["defaultBranch"]})
}

/// Waits for a clone job (up to [`CLONE_WAIT`]) and reports its repository.
async fn clone_result(d: &Arc<Daemon>, job_id: &str) -> Out {
    let start = Instant::now();
    loop {
        let Some(job) = d.m3.jobs.get(job_id) else {
            return Err(fail("The clone job disappeared; check ListRepositories."));
        };
        match job.state {
            mx_proto::m3::shared::JobState::Running => {}
            mx_proto::m3::shared::JobState::Succeeded => {
                let rid = job
                    .result
                    .as_ref()
                    .and_then(|r| r["repoId"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                let repo = d
                    .store
                    .read_async(move |r| r.get_repo(&rid))
                    .await
                    .map_err(store_err)?;
                return Ok(json_text(&repo_json(
                    &serde_json::to_value(repo).unwrap_or_default(),
                )));
            }
            mx_proto::m3::shared::JobState::Failed => {
                return Err(fail(format!(
                    "The clone failed: {}",
                    job.error
                        .as_ref()
                        .map(|e| e.message.clone())
                        .unwrap_or_else(|| "unknown error".to_owned())
                )));
            }
            mx_proto::m3::shared::JobState::Cancelled => {
                return Err(fail("The clone was cancelled."));
            }
        }
        if start.elapsed() >= CLONE_WAIT {
            return Ok(json_text(&json!({"jobId": job_id, "state": "running",
                "note": "The clone is still running. It appears in ListRepositories when done."})));
        }
        let mut shutdown = d.shutdown_signal();
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            _ = shutdown.changed() => return Err(fail("Multiplex is quitting.")),
        }
    }
}

async fn artifacts_on(d: &Arc<Daemon>) -> Result<(), ToolCallResult> {
    let s = d.settings().await.map_err(api)?;
    if s.m3.artifacts_enabled {
        Ok(())
    } else {
        Err(fail("Artifacts are turned off in Settings › Artifacts."))
    }
}

/// The active team organization (templates live there).
async fn team_org(d: &Arc<Daemon>) -> Result<String, ToolCallResult> {
    if !d.cloud.is_signed_in() {
        return Err(fail(
            "Artifact templates belong to a Multiplex organization. The user isn't signed in to Multiplex (Settings › Account).",
        ));
    }
    let s = d.settings().await.map_err(api)?;
    crate::m4::cloud::active_team_org(&s).ok_or_else(|| {
        fail("Artifact templates belong to an organization, and the user's active organization is their personal one. They can switch in Settings › Account.")
    })
}

/// An HTML file of the workspace (worktree-relative or absolute, inside
/// the worktree, at most 512 KB).
async fn read_html(w: &Workspace, path: &str) -> Result<String, ToolCallResult> {
    let root = std::path::PathBuf::from(&w.path);
    let p = path.trim();
    let candidate = if std::path::Path::new(p).is_absolute() {
        std::path::PathBuf::from(p)
    } else {
        root.join(p.trim_start_matches("./"))
    };
    let label = p.to_owned();
    tokio::task::spawn_blocking(move || {
        let (Ok(root), Ok(file)) = (root.canonicalize(), candidate.canonicalize()) else {
            return Err(fail(format!("{label} doesn't exist in this workspace.")));
        };
        if !file.starts_with(&root) {
            return Err(fail(format!("{label} isn't inside this workspace.")));
        }
        let meta = std::fs::metadata(&file).map_err(|e| fail(e.to_string()))?;
        if !meta.is_file() {
            return Err(fail(format!("{label} isn't a file.")));
        }
        if meta.len() > MAX_TEMPLATE_BYTES {
            return Err(fail("A template's HTML can be at most 512 KB."));
        }
        std::fs::read_to_string(&file).map_err(|_| fail(format!("{label} isn't a UTF-8 text file.")))
    })
    .await
    .map_err(|e| fail(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_match_the_lists() {
        let defs = definitions();
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, TOOLS);
        for t in ASK.iter().chain(ARTIFACT_TOOLS).chain(READ_ONLY_EXTRA) {
            assert!(TOOLS.contains(t), "{t}");
        }
        for d in &defs {
            assert_eq!(d.input_schema["type"], "object", "{}", d.name);
            assert!(d.description.len() > 20, "{}", d.name);
        }
        // Every tool that changes something either asks or is a chat or
        // sidebar action the user sees right away.
        for t in TOOLS {
            let reads = t.starts_with("Get") || t.starts_with("List") || is_read_only(t);
            let quiet = [
                "SendSessionMessage",
                "CancelSessions",
                "RenameSessions",
                "CreateSection",
                "RenameSections",
            ];
            assert!(reads || ASK.contains(t) || quiet.contains(t), "{t}");
        }
    }

    fn session(status: SessionStatus) -> Session {
        serde_json::from_value(json!({
            "id": "s", "workspaceId": "w", "title": "t", "status": status,
            "permissionMode": "default", "createdAt": 0, "updatedAt": 0
        }))
        .unwrap()
    }

    #[test]
    fn states_and_settling() {
        assert_eq!(session_state(&session(SessionStatus::Idle)), "idle");
        assert_eq!(session_state(&session(SessionStatus::Working)), "running");
        assert_eq!(
            session_state(&session(SessionStatus::NeedsAnswer)),
            "waitingForUser"
        );
        assert_eq!(session_state(&session(SessionStatus::Error)), "error");
        let mut queued = session(SessionStatus::Idle);
        queued.queued_count = 2;
        assert_eq!(session_state(&queued), "running");
        queued.queue_paused = true;
        assert_eq!(session_state(&queued), "idle");
        assert!(is_settled("idle") && is_settled("waitingForUser") && is_settled("error"));
        assert!(!is_settled("running"));
    }

    fn user(text: &str) -> ChatItem {
        ChatItem::User {
            id: "u".into(),
            ts: 0,
            text: text.into(),
            delivery: mx_proto::chat::UserDelivery::Sent,
            attachments: None,
            origin: None,
        }
    }

    fn assistant(text: &str) -> ChatItem {
        ChatItem::Assistant {
            id: "a".into(),
            ts: 0,
            text: text.into(),
            parent_tool_use_id: None,
        }
    }

    fn thinking() -> ChatItem {
        ChatItem::Thinking {
            id: "t".into(),
            ts: 0,
            text: "hmm".into(),
            duration_ms: None,
        }
    }

    #[test]
    fn message_pages() {
        let items = vec![
            user("one"),
            thinking(),
            assistant("two"),
            user("three"),
            assistant("four"),
        ];
        let p = message_page(&items, None, None, 2);
        let idx: Vec<u64> = p["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["index"].as_u64().unwrap())
            .collect();
        assert_eq!(idx, vec![3, 4]);
        assert_eq!(p["lastIndex"], 4);
        assert_eq!(p["nextBeforeIndex"], 3);
        let older = message_page(&items, Some(3), None, 10);
        let texts: Vec<&str> = older["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, vec!["one", "two"]);
        assert!(older["nextBeforeIndex"].is_null());
        let newer = message_page(&items, None, Some(2), 10);
        assert_eq!(newer["messages"].as_array().unwrap().len(), 2);
        assert_eq!(newer["messages"][0]["role"], "user");
        assert!(newer["nextAfterIndex"].is_null());
        let none = message_page(&items, None, Some(4), 10);
        assert!(none["messages"].as_array().unwrap().is_empty());
        assert_eq!(last_reply(&items, 100).as_deref(), Some("four"));
        assert_eq!(tail_chars("abcdef", 4), "…def");
    }
}
