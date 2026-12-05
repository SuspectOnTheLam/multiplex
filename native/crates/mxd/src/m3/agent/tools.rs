//! The built-in `multiplex` MCP server's tools (protocols.md §5.4.6): their
//! schemas for `session.start.multiplexTools`, and `tool.call`, which runs
//! them for the calling session.
//!
//! - In plan mode only `Get*` and `List*` run.
//! - The workspace tools need `Settings.allowAgentsEditWorkspaces`, read
//!   again on every call.
//! - A tool never acts on the calling session itself (or archives its own
//!   workspace).

use std::sync::Arc;

use mx_proto::local::{
    DiffScope, RepoUpdateParams, WorkspaceCreateParams, WorkspaceUpdateParams,
};
use mx_proto::m3::git::{NewReviewComment, PrProvenance, PrRef, ReviewCommentState, ReviewSide};
use mx_proto::m3::lifecycle::WorkspaceArchiveParams;
use mx_proto::m3::shared::WorkspaceStatusLabel;
use mx_proto::m3::shell::OrganizeParams;
use mx_proto::sidecar::{MultiplexToolDef, ToolCallParams, ToolCallResult};
use mx_proto::{Effort, NotifyReason, PermissionMode, RepoSettingsPatch, Session, Workspace};
use mx_store::Queries;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::m3::panel::TerminalSource;

pub const DEFAULT_DIFF_BYTES: usize = 200_000;
pub const MAX_DIFF_BYTES: usize = 2_000_000;
pub const DEFAULT_TERMINAL_LINES: usize = 200;
pub const MAX_TERMINAL_LINES: usize = 5_000;
pub const MAX_COMMENTS: usize = 50;

pub const PLAN_MODE_REFUSAL: &str = "Not allowed in plan mode.";
pub const GATE_REFUSAL: &str = "Multiplex doesn't let agents manage workspaces right now. The user can allow it in Settings › Agents (“Allow agents to manage workspaces”).";

/// Tools that need the user's OK every time (a normal permission card).
pub const ASK_TOOLS: &[&str] = &[
    "CreateWorkspace",
    "ArchiveWorkspaces",
    "UpdateRepositorySettings",
];

/// Tools behind `allowAgentsEditWorkspaces`.
pub const GATED_TOOLS: &[&str] = &[
    "ListRepositories",
    "ListWorkspaces",
    "CreateWorkspace",
    "ArchiveWorkspaces",
    "RenameWorkspace",
    "SetWorkspaceStatus",
    "MoveWorkspaceToSection",
    "ListSessions",
    "CreateSession",
    "GetRepositorySettings",
    "UpdateRepositorySettings",
];

/// Whether a tool only reads (allowed in plan mode).
pub fn is_read_only(tool: &str) -> bool {
    tool.starts_with("Get")
        || tool.starts_with("List")
        || crate::m4::agent::control::is_read_only(tool)
}

/// Whether a tool is behind `allowAgentsEditWorkspaces` (M3's workspace
/// tools and M4's local-control tools).
pub fn is_gated(tool: &str) -> bool {
    GATED_TOOLS.contains(&tool) || crate::m4::agent::control::is_control(tool)
}

fn def(name: &str, description: &str, schema: Value) -> MultiplexToolDef {
    MultiplexToolDef {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: schema,
    }
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

/// Every tool, in a stable order (M4: the local-control tools last).
pub fn definitions() -> Vec<MultiplexToolDef> {
    let mut all = core_definitions();
    all.extend(crate::m4::agent::control::definitions());
    all
}

fn core_definitions() -> Vec<MultiplexToolDef> {
    let status_enum = json!(["backlog", "inProgress", "inReview", "done", "canceled"]);
    vec![
        def(
            "GetWorkspaceDiff",
            "Returns this workspace's changes as a unified diff: by default everything on the branch compared with its target branch, or only uncommitted changes. Use it to review your own work.",
            obj(
                json!({
                    "scope": {"type": "string", "enum": ["branch", "uncommitted"], "description": "branch (default): all changes vs the target branch. uncommitted: only changes not yet committed."},
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "Limit the diff to these worktree-relative paths."},
                    "maxBytes": {"type": "integer", "minimum": 1000, "description": "Cut the diff after this many bytes (default 200000)."}
                }),
                &[],
            ),
        ),
        def(
            "DiffComment",
            "Leaves review comments on lines of this workspace's diff. The user sees them in the Changes view and can send them back to you. Use it instead of listing findings in chat when you review code.",
            obj(
                json!({
                    "comments": {"type": "array", "minItems": 1, "maxItems": MAX_COMMENTS, "items": obj(json!({
                        "path": {"type": "string", "description": "Worktree-relative file path."},
                        "line": {"type": "integer", "minimum": 1, "description": "1-based line number."},
                        "side": {"type": "string", "enum": ["new", "old"], "description": "new (default): the line in the current file. old: a removed line."},
                        "body": {"type": "string", "description": "The comment, in Markdown."}
                    }), &["path", "line", "body"])}
                }),
                &["comments"],
            ),
        ),
        def(
            "GetDiffComments",
            "Lists the review comments on this workspace's diff, from the user and from agents, as JSON.",
            obj(
                json!({"state": {"type": "string", "enum": ["draft", "sent", "all"], "description": "Which comments (default all)."}}),
                &[],
            ),
        ),
        def(
            "GetTerminalOutput",
            "Reads the recent output of this workspace's run script, setup script or a terminal tab. Use it to check a dev server or a failing setup.",
            obj(
                json!({
                    "source": {"type": "string", "enum": ["run", "setup", "terminal"]},
                    "terminal": {"type": "integer", "minimum": 1, "description": "With source terminal: which one (Terminal 1 = 1). Default 1."},
                    "maxLines": {"type": "integer", "minimum": 1, "description": "At most this many lines from the end (default 200)."}
                }),
                &["source"],
            ),
        ),
        def(
            "NotifyUser",
            "Sends the user a notification. Use it when you finish a long task or need their attention while they may be away.",
            obj(
                json!({"title": {"type": "string", "description": "A short headline."}, "body": {"type": "string", "description": "One or two sentences."}}),
                &["title"],
            ),
        ),
        def(
            "SetTargetBranch",
            "Changes the branch this workspace's changes and pull request are compared against (for example when the work should merge into a release branch).",
            obj(json!({"branch": {"type": "string"}}), &["branch"]),
        ),
        def(
            "LinkPullRequest",
            "Links an existing pull request to this workspace, by number or URL, so Multiplex shows its status and checks.",
            obj(
                json!({"pr": {"type": ["integer", "string"], "description": "The PR number, or its URL."}}),
                &["pr"],
            ),
        ),
        def(
            "ListRepositories",
            "Lists the repositories added to Multiplex, as JSON.",
            obj(json!({}), &[]),
        ),
        def(
            "ListWorkspaces",
            "Lists Multiplex workspaces (one branch and worktree each), as JSON.",
            obj(
                json!({"repoId": {"type": "string"}, "includeArchived": {"type": "boolean"}}),
                &[],
            ),
        ),
        def(
            "CreateWorkspace",
            "Creates a new workspace in a repository and starts an agent on the task there. The user approves each call.",
            obj(
                json!({
                    "repoId": {"type": "string"},
                    "task": {"type": "string", "description": "The first message for the new workspace's agent."},
                    "model": {"type": "string"}
                }),
                &["repoId", "task"],
            ),
        ),
        def(
            "ArchiveWorkspaces",
            "Archives workspaces (their branches are kept and they can be restored). The user approves each call.",
            obj(
                json!({"ids": {"type": "array", "items": {"type": "string"}, "minItems": 1}}),
                &["ids"],
            ),
        ),
        def(
            "RenameWorkspace",
            "Renames a workspace in Multiplex's sidebar.",
            obj(
                json!({"id": {"type": "string"}, "title": {"type": "string"}}),
                &["id", "title"],
            ),
        ),
        def(
            "SetWorkspaceStatus",
            "Sets a workspace's status label (backlog, in progress, in review, done, canceled), or clears it with null.",
            obj(
                json!({"id": {"type": "string"}, "status": {"type": ["string", "null"], "enum": status_enum.as_array().unwrap().iter().cloned().chain([Value::Null]).collect::<Vec<_>>()}}),
                &["id", "status"],
            ),
        ),
        def(
            "MoveWorkspaceToSection",
            "Moves a workspace into a sidebar section, or out of any section with null.",
            obj(
                json!({"id": {"type": "string"}, "sectionId": {"type": ["string", "null"]}}),
                &["id", "sectionId"],
            ),
        ),
        def(
            "ListSessions",
            "Lists the chats of a workspace (default: this one), as JSON. Your own chat is marked current.",
            obj(json!({"workspaceId": {"type": "string"}}), &[]),
        ),
        def(
            "CreateSession",
            "Opens a new chat in a workspace (default: this one), a new agent with its own context, and sends it a prompt. Returns the new chat's id; follow it with WaitForSessions and ListSessionMessages. Use it when the user asks for another chat or for another agent (agent codex runs Codex when it's set up; see ListModels), not for ordinary subagent work.",
            obj(
                json!({
                    "workspaceId": {"type": "string"},
                    "prompt": {"type": "string"},
                    "agent": {"type": "string", "enum": ["claude", "codex"], "description": "Default claude."},
                    "model": {"type": "string", "description": "A model id from ListModels for that agent."},
                    "effort": {"type": "string", "enum": ["low", "medium", "high", "xhigh", "max"]},
                    "permissionMode": {"type": "string", "enum": ["default", "acceptEdits", "plan", "bypassPermissions"]}
                }),
                &["prompt"],
            ),
        ),
        def(
            "GetRepositorySettings",
            "Returns a repository's Multiplex settings (scripts, files to copy, branch prefix, actions…) as JSON. Default: this workspace's repository.",
            obj(json!({"repoId": {"type": "string"}}), &[]),
        ),
        def(
            "UpdateRepositorySettings",
            "Changes a repository's Multiplex settings; only the keys you pass change. The user approves each call.",
            obj(
                json!({"repoId": {"type": "string"}, "settings": {"type": "object", "description": "Keys as returned by GetRepositorySettings."}}),
                &["settings"],
            ),
        ),
    ]
}

// ---- calls --------------------------------------------------------------------------

/// What a call knows about its caller.
struct Caller {
    session: Session,
    workspace: Workspace,
}

fn text(v: impl Into<String>) -> ToolCallResult {
    ToolCallResult::text(v)
}

fn json_text(v: &impl serde::Serialize) -> ToolCallResult {
    text(serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".to_owned()))
}

fn input<T: for<'de> Deserialize<'de>>(v: &Value) -> Result<T, ToolCallResult> {
    let v = if v.is_null() {
        Value::Object(Default::default())
    } else {
        v.clone()
    };
    serde_json::from_value(v).map_err(|e| ToolCallResult::error(format!("Invalid input: {e}")))
}

/// Runs one tool call (`tool.call`). Failures are `isError` results the
/// agent reads; only a broken daemon is an `Err`.
pub async fn call(d: &Arc<Daemon>, p: ToolCallParams) -> ApiResult<ToolCallResult> {
    let tool = p.tool.strip_prefix("mcp__multiplex__").unwrap_or(&p.tool);
    // M4: `Browser*` tools go to panel's browser bridge (protocols §6.4.4)
    // after agent's gate (the setting, re-read on every call, and the
    // plan-mode subset).
    if let Some(action) = mx_proto::m4::panel::BrowserAction::from_tool_name(tool) {
        return Ok(browser_tool(d, &p, action).await);
    }
    // M4: org artifact templates (protocols §6.4.5).
    if tool == crate::m4::agent::tools::TEMPLATE_TOOL {
        return Ok(crate::m4::agent::tools::get_template(d, &p.input).await);
    }
    // M4: `/personality` in a Codex chat (the harness's own call).
    if tool == crate::m4::agent::tools::PERSONALITY_TOOL {
        return Ok(crate::m4::agent::tools::set_personality(d, &p.session_id, &p.input).await);
    }
    if !definitions().iter().any(|t| t.name == tool) {
        return Ok(ToolCallResult::error(format!("Unknown tool {tool}.")));
    }
    let sid = p.session_id.clone();
    let caller = d
        .store
        .read_async(move |r| {
            let session = r.get_session(&sid)?;
            let workspace = r.get_workspace(&session.workspace_id)?;
            Ok::<_, mx_store::StoreError>(Caller { session, workspace })
        })
        .await;
    let caller = match caller {
        Ok(c) => c,
        Err(e) => {
            return Ok(ToolCallResult::error(
                ApiError::from(e).message().to_owned(),
            ));
        }
    };
    if caller.session.permission_mode == PermissionMode::Plan && !is_read_only(tool) {
        return Ok(ToolCallResult::error(PLAN_MODE_REFUSAL));
    }
    if is_gated(tool) && !d.settings().await?.m3.allow_agents_edit_workspaces {
        return Ok(ToolCallResult::error(GATE_REFUSAL));
    }
    let r = run(d, tool, &p.input, &caller).await;
    Ok(match r {
        Ok(r) | Err(r) => r,
    })
}

// M4: a `Browser*` call, gated, then run by panel's bridge.
async fn browser_tool(
    d: &Arc<Daemon>,
    p: &ToolCallParams,
    action: mx_proto::m4::panel::BrowserAction,
) -> ToolCallResult {
    let sid = p.session_id.clone();
    let session = match d.store.read_async(move |r| r.get_session(&sid)).await {
        Ok(s) => s,
        Err(e) => return ToolCallResult::error(ApiError::from(e).message().to_owned()),
    };
    let settings = match d.settings().await {
        Ok(s) => s,
        Err(e) => return ToolCallResult::error(e.message().to_owned()),
    };
    if let Some(refusal) =
        crate::m4::agent::tools::browser_gate(d, &settings, &action, session.permission_mode)
    {
        return refusal;
    }
    let ctx = crate::m4::panel::browser::BrowserCtx {
        workspace_id: session.workspace_id,
        session_id: session.id,
    };
    match crate::m4::panel::browser::call(
        d,
        &ctx,
        action,
        p.input.clone(),
        crate::m4::panel::browser::DEFAULT_TIMEOUT,
    )
    .await
    {
        Ok(content) => ToolCallResult {
            content,
            is_error: None,
        },
        Err(e) => ToolCallResult::error(e.message().to_owned()),
    }
}

type Out = Result<ToolCallResult, ToolCallResult>;

fn api(e: ApiError) -> ToolCallResult {
    ToolCallResult::error(e.message().to_owned())
}

async fn run(d: &Arc<Daemon>, tool: &str, v: &Value, c: &Caller) -> Out {
    let ws = &c.workspace;
    match tool {
        "GetWorkspaceDiff" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                scope: Option<String>,
                #[serde(default)]
                paths: Vec<String>,
                max_bytes: Option<usize>,
            }
            let i: In = input(v)?;
            let scope = match i.scope.as_deref() {
                None | Some("branch") => DiffScope::Branch,
                Some("uncommitted") => DiffScope::Uncommitted,
                Some(o) => return Err(ToolCallResult::error(format!("Unknown scope {o}."))),
            };
            let max = i
                .max_bytes
                .unwrap_or(DEFAULT_DIFF_BYTES)
                .clamp(1_000, MAX_DIFF_BYTES);
            let diff = crate::m3::git::diff_text(d, &ws.id, scope, &i.paths, max)
                .await
                .map_err(api)?;
            Ok(text(if diff.trim().is_empty() {
                "No changes.".to_owned()
            } else {
                diff
            }))
        }
        "DiffComment" => {
            #[derive(Deserialize)]
            struct Comment {
                path: String,
                line: u32,
                side: Option<String>,
                body: String,
            }
            #[derive(Deserialize)]
            struct In {
                comments: Vec<Comment>,
            }
            let i: In = input(v)?;
            if i.comments.is_empty() {
                return Err(ToolCallResult::error("Add at least one comment."));
            }
            if i.comments.len() > MAX_COMMENTS {
                return Err(ToolCallResult::error(format!(
                    "At most {MAX_COMMENTS} comments per call."
                )));
            }
            let mut new = Vec::new();
            for cm in i.comments {
                let side = match cm.side.as_deref() {
                    None | Some("new") => ReviewSide::New,
                    Some("old") => ReviewSide::Old,
                    Some(o) => return Err(ToolCallResult::error(format!("Unknown side {o}."))),
                };
                let path = cm.path.trim_start_matches("./").to_owned();
                if path.is_empty() || path.starts_with('/') || path.split('/').any(|s| s == "..") {
                    return Err(ToolCallResult::error(format!(
                        "{} isn't a worktree-relative path.",
                        cm.path
                    )));
                }
                if cm.line == 0 {
                    return Err(ToolCallResult::error("Lines start at 1."));
                }
                let line_text = if side == ReviewSide::New {
                    {
                        let (root, rel, n) = (ws.path.clone(), path.clone(), cm.line);
                        tokio::task::spawn_blocking(move || {
                            line_of(std::path::Path::new(&root), &rel, n)
                        })
                        .await
                        .unwrap_or_default()
                    }
                } else {
                    String::new()
                };
                new.push(NewReviewComment {
                    path,
                    line: cm.line,
                    side,
                    line_text,
                    body: cm.body,
                    content_hash: None,
                });
            }
            let added = crate::m3::git::comments::add(
                d,
                &ws.id,
                new,
                mx_proto::m3::git::Author::Agent,
                Some(c.session.id.clone()),
            )
            .await
            .map_err(api)?;
            Ok(text(format!(
                "Added {} review comment{}. The user sees them in the Changes view.",
                added.len(),
                if added.len() == 1 { "" } else { "s" }
            )))
        }
        "GetDiffComments" => {
            #[derive(Deserialize)]
            struct In {
                state: Option<String>,
            }
            let i: In = input(v)?;
            let want = match i.state.as_deref() {
                None | Some("all") => None,
                Some("draft") => Some(ReviewCommentState::Draft),
                Some("sent") => Some(ReviewCommentState::Sent),
                Some(o) => return Err(ToolCallResult::error(format!("Unknown state {o}."))),
            };
            let all = crate::m3::git::comments::list(d, &ws.id)
                .await
                .map_err(api)?;
            let out: Vec<Value> = all
                .into_iter()
                .filter(|c| want.is_none_or(|w| c.state == w))
                .map(|c| {
                    json!({"id": c.id, "path": c.path, "line": c.line, "side": c.side,
                           "body": c.body, "author": c.author, "state": c.state})
                })
                .collect();
            Ok(json_text(&out))
        }
        "GetTerminalOutput" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                source: String,
                terminal: Option<u32>,
                max_lines: Option<usize>,
            }
            let i: In = input(v)?;
            let source = match i.source.as_str() {
                "run" => TerminalSource::Run,
                "setup" => TerminalSource::Setup,
                "terminal" => TerminalSource::Terminal(i.terminal.unwrap_or(1).max(1)),
                o => return Err(ToolCallResult::error(format!("Unknown source {o}."))),
            };
            let lines = i
                .max_lines
                .unwrap_or(DEFAULT_TERMINAL_LINES)
                .clamp(1, MAX_TERMINAL_LINES);
            let out = crate::m3::panel::terminal_output(d, &ws.id, source, lines)
                .await
                .map_err(api)?;
            Ok(text(if out.trim().is_empty() {
                "(no output)".to_owned()
            } else {
                out
            }))
        }
        "NotifyUser" => {
            #[derive(Deserialize)]
            struct In {
                title: String,
                body: Option<String>,
            }
            let i: In = input(v)?;
            let title: String = i.title.trim().chars().take(200).collect();
            if title.is_empty() {
                return Err(ToolCallResult::error("The title can't be empty."));
            }
            let body = i
                .body
                .map(|b| b.trim().chars().take(1000).collect::<String>())
                .filter(|b| !b.is_empty());
            crate::m3::toast::notify(
                d,
                &ws.id,
                Some(&c.session.id),
                NotifyReason::AgentMessage,
                title,
                body,
            );
            Ok(text("Notified the user."))
        }
        "SetTargetBranch" => {
            #[derive(Deserialize)]
            struct In {
                branch: String,
            }
            let i: In = input(v)?;
            let b = i.branch.trim().to_owned();
            if b.is_empty() {
                return Err(ToolCallResult::error("The branch can't be empty."));
            }
            let w = crate::workspace::set_target_branch(d, &ws.id, Some(b))
                .await
                .map_err(api)?;
            Ok(text(format!(
                "The target branch is now {}.",
                w.target_branch
            )))
        }
        "LinkPullRequest" => {
            #[derive(Deserialize)]
            struct In {
                pr: Value,
            }
            let i: In = input(v)?;
            let pr = match &i.pr {
                Value::Number(n) => n.as_u64().map(PrRef::Number),
                Value::String(s) => {
                    let s = s.trim().trim_start_matches('#');
                    Some(match s.parse::<u64>() {
                        Ok(n) => PrRef::Number(n),
                        Err(_) => PrRef::Url(s.to_owned()),
                    })
                }
                _ => None,
            }
            .ok_or_else(|| ToolCallResult::error("pr must be a number or a URL."))?;
            let w = crate::m3::git::link_pr(d, &ws.id, pr, PrProvenance::Agent)
                .await
                .map_err(api)?;
            Ok(text(match w.pr_url {
                Some(u) => format!("Linked {u} to this workspace."),
                None => "Linked the pull request to this workspace.".to_owned(),
            }))
        }
        "ListRepositories" => {
            let repos = d
                .store
                .read_async(|r| r.list_repos())
                .await
                .map_err(|e| api(e.into()))?;
            let out: Vec<Value> = repos
                .iter()
                .map(|r| {
                    json!({"id": r.id, "name": r.display_name.clone().unwrap_or_else(|| r.name.clone()),
                           "path": r.path, "defaultBranch": r.default_branch,
                           "current": r.id == ws.repo_id})
                })
                .collect();
            Ok(json_text(&out))
        }
        "ListWorkspaces" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                repo_id: Option<String>,
                #[serde(default)]
                include_archived: bool,
            }
            let i: In = input(v)?;
            let rid = i.repo_id.clone();
            let all = d
                .store
                .read_async(move |r| r.list_workspaces(rid.as_deref()))
                .await
                .map_err(|e| api(e.into()))?;
            let out: Vec<Value> = all
                .iter()
                .filter(|w| i.include_archived || w.archived_at.is_none())
                .map(|w| {
                    json!({"id": w.id, "shortId": w.short_label(), "title": w.title,
                           "repoId": w.repo_id, "branch": w.branch, "targetBranch": w.target_branch,
                           "state": w.state, "status": w.status, "sectionId": w.section_id,
                           "archived": w.archived_at.is_some(), "prUrl": w.pr_url,
                           "current": w.id == ws.id})
                })
                .collect();
            Ok(json_text(&out))
        }
        "CreateWorkspace" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                repo_id: String,
                task: String,
                model: Option<String>,
            }
            let i: In = input(v)?;
            if i.task.trim().is_empty() {
                return Err(ToolCallResult::error("The task can't be empty."));
            }
            let w = crate::workspace::create(
                d,
                WorkspaceCreateParams {
                    repo_id: i.repo_id,
                    task: Some(i.task),
                    title: None,
                    target_branch: None,
                    permission_mode: None,
                    model: i.model,
                    effort: None,
                    source: None,
                    attachments: None,
                    fetch: None,
                    section_id: None,
                    // M4 foundation
                    project_id: None,
                    agent: None,
                },
            )
            .await
            .map_err(api)?;
            Ok(json_text(&json!({"id": w.id, "shortId": w.short_label(),
                                  "title": w.title, "branch": w.branch, "state": w.state})))
        }
        "ArchiveWorkspaces" => {
            #[derive(Deserialize)]
            struct In {
                ids: Vec<String>,
            }
            let i: In = input(v)?;
            if i.ids.is_empty() {
                return Err(ToolCallResult::error("Name at least one workspace."));
            }
            let mut results = Vec::new();
            for id in i.ids {
                if id == ws.id {
                    results.push(json!({"id": id, "ok": false,
                        "error": "You can't archive the workspace you're running in."}));
                    continue;
                }
                match crate::m3::lifecycle::archive(
                    d,
                    WorkspaceArchiveParams {
                        id: id.clone(),
                        discard_operation: None,
                    },
                )
                .await
                {
                    Ok(_) => results.push(json!({"id": id, "ok": true})),
                    Err(e) => results.push(json!({"id": id, "ok": false, "error": e.message()})),
                }
            }
            let any_ok = results.iter().any(|r| r["ok"] == true);
            let out = json_text(&results);
            if any_ok {
                Ok(out)
            } else {
                Err(ToolCallResult {
                    is_error: Some(true),
                    ..out
                })
            }
        }
        "RenameWorkspace" => {
            #[derive(Deserialize)]
            struct In {
                id: String,
                title: String,
            }
            let i: In = input(v)?;
            let w = crate::m3::shell::update_workspace(
                d,
                WorkspaceUpdateParams {
                    id: i.id,
                    title: Some(i.title),
                    pinned: None,
                },
            )
            .await
            .map_err(api)?;
            Ok(text(format!("Renamed the workspace to “{}”.", w.title)))
        }
        "SetWorkspaceStatus" => {
            #[derive(Deserialize)]
            struct In {
                id: String,
                status: Option<WorkspaceStatusLabel>,
            }
            let i: In = input(v)?;
            crate::m3::shell::organize(
                d,
                &i.id,
                OrganizeParams {
                    status: Some(i.status),
                    ..Default::default()
                },
            )
            .await
            .map_err(api)?;
            Ok(text(match i.status {
                Some(s) => format!(
                    "Set the status to {}.",
                    serde_json::to_value(s)
                        .unwrap_or_default()
                        .as_str()
                        .unwrap_or("")
                ),
                None => "Cleared the status.".to_owned(),
            }))
        }
        "MoveWorkspaceToSection" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                id: String,
                section_id: Option<String>,
            }
            let i: In = input(v)?;
            crate::m3::shell::organize(
                d,
                &i.id,
                OrganizeParams {
                    section_id: Some(i.section_id.clone()),
                    ..Default::default()
                },
            )
            .await
            .map_err(api)?;
            Ok(text(if i.section_id.is_some() {
                "Moved the workspace.".to_owned()
            } else {
                "Moved the workspace out of its section.".to_owned()
            }))
        }
        "ListSessions" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                workspace_id: Option<String>,
            }
            let i: In = input(v)?;
            let wid = i.workspace_id.unwrap_or_else(|| ws.id.clone());
            let sessions = d
                .store
                .read_async(move |r| {
                    r.get_workspace(&wid)?;
                    r.list_sessions(Some(&wid))
                })
                .await
                .map_err(|e| api(e.into()))?;
            let out: Vec<Value> = sessions
                .iter()
                .map(|s| {
                    json!({"id": s.id, "title": s.title, "status": s.status,
                           "open": s.closed_at.is_none(), "unread": s.unread,
                           "current": s.id == c.session.id})
                })
                .collect();
            Ok(json_text(&out))
        }
        "CreateSession" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                workspace_id: Option<String>,
                prompt: String,
                agent: Option<mx_proto::m4::AgentKind>,
                model: Option<String>,
                effort: Option<Effort>,
                permission_mode: Option<PermissionMode>,
            }
            let i: In = input(v)?;
            if i.prompt.trim().is_empty() {
                return Err(ToolCallResult::error("The prompt can't be empty."));
            }
            if i.permission_mode == Some(PermissionMode::Auto) {
                return Err(ToolCallResult::error(
                    "permissionMode auto isn't available here.",
                ));
            }
            let wid = i.workspace_id.unwrap_or_else(|| ws.id.clone());
            // M4: through `session.create`, so `agent` picks the harness.
            crate::m4::agent::control::create_session(
                d,
                wid,
                i.prompt,
                i.model,
                i.effort,
                i.permission_mode,
                i.agent,
            )
            .await
        }
        "GetRepositorySettings" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                repo_id: Option<String>,
            }
            let i: In = input(v)?;
            let rid = i.repo_id.unwrap_or_else(|| ws.repo_id.clone());
            let repo = d
                .store
                .read_async(move |r| r.get_repo(&rid))
                .await
                .map_err(|e| api(e.into()))?;
            Ok(json_text(
                &json!({"repoId": repo.id, "settings": repo.settings}),
            ))
        }
        "UpdateRepositorySettings" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct In {
                repo_id: Option<String>,
                settings: RepoSettingsPatch,
            }
            let i: In = input(v)?;
            let id = i.repo_id.unwrap_or_else(|| ws.repo_id.clone());
            let repo = crate::m3::lifecycle::repo::update(
                d,
                RepoUpdateParams {
                    id,
                    settings: Some(i.settings),
                    default_branch: None,
                    display_name: None,
                    hidden: None,
                    remote: None,
                },
            )
            .await
            .map_err(api)?;
            Ok(json_text(
                &json!({"repoId": repo.id, "settings": repo.settings}),
            ))
        }
        // M4: the local-control tools.
        other => {
            crate::m4::agent::control::run(d, other, v, &c.session, &c.workspace).await
        }
    }
}

/// Line `n` (1-based) of `rel` in the worktree `root`, or "" (for the
/// comment's anchor text). A path that resolves outside the worktree (a
/// symlink out of it) reads nothing.
fn line_of(root: &std::path::Path, rel: &str, n: u32) -> String {
    use std::io::BufRead;
    let (Ok(root), Ok(path)) = (root.canonicalize(), root.join(rel).canonicalize()) else {
        return String::new();
    };
    if !path.starts_with(&root) {
        return String::new();
    }
    let Ok(f) = std::fs::File::open(path) else {
        return String::new();
    };
    std::io::BufReader::new(f)
        .lines()
        .nth(n.saturating_sub(1) as usize)
        .and_then(Result::ok)
        .map(|l| l.chars().take(500).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_are_well_formed() {
        let defs = definitions();
        let mut names: Vec<_> = defs.iter().map(|d| d.name.clone()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), defs.len());
        for d in &defs {
            assert_eq!(d.input_schema["type"], "object", "{}", d.name);
            assert!(!d.description.is_empty());
        }
        for t in GATED_TOOLS.iter().chain(ASK_TOOLS) {
            assert!(defs.iter().any(|d| &d.name == t), "{t}");
        }
        assert!(is_read_only("GetWorkspaceDiff"));
        assert!(is_read_only("ListWorkspaces"));
        assert!(!is_read_only("DiffComment"));
    }

    #[test]
    fn comment_anchor_stays_in_the_worktree() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "top secret\n").unwrap();
        let ws = tempfile::tempdir().unwrap();
        std::fs::write(ws.path().join("a.txt"), "one\ntwo\n").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            ws.path().join("link.txt"),
        )
        .unwrap();
        assert_eq!(line_of(ws.path(), "a.txt", 2), "two");
        assert_eq!(line_of(ws.path(), "link.txt", 1), "");
        assert_eq!(line_of(ws.path(), "missing.txt", 1), "");
    }
}
