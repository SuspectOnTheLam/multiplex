//! Fork with the conversation (protocols §6.4.3, L2/L3): the SDK transcript
//! copy, the copied history of a chat, and the `forked` system row.
//!
//! - The Claude CLI keeps each conversation in
//!   `<config>/projects/<escaped cwd>/<sdkSessionId>.jsonl` (`<config>` is
//!   `$CLAUDE_CONFIG_DIR`, else `~/.claude`). A chat forked into another
//!   worktree resumes a copy of that file placed under the new worktree's
//!   folder with a new id; every line's `sessionId` and `cwd` follow.
//! - The new chat's log starts with the `forked` row, then copies of the
//!   source's events up to the end of the fork turn. Turn and message ids
//!   are rewritten (the SDK uuids stay: resuming and rolling back refer to
//!   them); checkpoint rows are copied so turn diffs and file rollback keep
//!   working (checkpoint refs are shared by every worktree of a repo).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use mx_proto::m3::transcript::SystemEvent;
use mx_proto::m4::chat::ForkedItemData;
use mx_proto::{SessionEvent, UserDelivery};
use mx_store::SessionEventRow;
use serde_json::Value;

/// The longest project folder name the CLI uses verbatim. Longer names get
/// a hash suffix whose scheme is the CLI's own, so a fork into such a path
/// falls back to the summary.
pub const MAX_PROJECT_DIR_CHARS: usize = 200;

/// `<config>/projects`: `$CLAUDE_CONFIG_DIR/projects`, else
/// `~/.claude/projects`.
pub fn claude_projects_dir() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("projects"),
        None => crate::paths::home_dir().join(".claude").join("projects"),
    }
}

/// The CLI's project folder name for a working directory: every character
/// that is not an ASCII letter or digit becomes `-`.
pub fn project_dir_name(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The source transcript: under the cwd's folder, else the first project
/// folder holding `<sdk_id>.jsonl` (the CLI may have used another spelling
/// of the path, e.g. a resolved symlink).
pub fn find_transcript(projects: &Path, cwd: &str, sdk_id: &str) -> Option<PathBuf> {
    if !is_plain_id(sdk_id) {
        return None;
    }
    let file = format!("{sdk_id}.jsonl");
    let direct = projects.join(project_dir_name(cwd)).join(&file);
    if direct.is_file() {
        return Some(direct);
    }
    std::fs::read_dir(projects)
        .ok()?
        .flatten()
        .map(|e| e.path().join(&file))
        .find(|p| p.is_file())
}

/// An SDK session id safe to use as a file name.
fn is_plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// One transcript line with `sessionId` and `cwd` moved to the fork. Lines
/// that are not JSON objects are kept as they are.
pub fn rewrite_line(line: &str, new_id: &str, old_cwd: &str, new_cwd: &str) -> String {
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(line) else {
        return line.to_owned();
    };
    if obj.contains_key("sessionId") {
        obj.insert("sessionId".into(), Value::String(new_id.to_owned()));
    }
    if obj.get("cwd").and_then(Value::as_str) == Some(old_cwd) {
        obj.insert("cwd".into(), Value::String(new_cwd.to_owned()));
    }
    Value::Object(obj).to_string()
}

/// Copies the transcript to `<projects>/<escaped new cwd>/<new_id>.jsonl`.
pub fn copy_transcript(
    src: &Path,
    projects: &Path,
    new_id: &str,
    old_cwd: &str,
    new_cwd: &str,
) -> std::io::Result<PathBuf> {
    let name = project_dir_name(new_cwd);
    if name.chars().count() > MAX_PROJECT_DIR_CHARS {
        return Err(std::io::Error::other(
            "the new worktree path is too long for the agent's project folder",
        ));
    }
    let dir = projects.join(name);
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(format!("{new_id}.jsonl"));
    let tmp = dir.join(format!(".{new_id}.jsonl.tmp"));
    let r = (|| {
        let input = BufReader::new(std::fs::File::open(src)?);
        let mut out = BufWriter::new(std::fs::File::create(&tmp)?);
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            writeln!(out, "{}", rewrite_line(&line, new_id, old_cwd, new_cwd))?;
        }
        out.flush()?;
        std::fs::rename(&tmp, &dest)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r.map(|()| dest)
}

/// A copied event for the new chat's log.
#[derive(Debug, Clone, PartialEq)]
pub struct CopiedEvent {
    pub event_id: String,
    pub ts: i64,
    pub event: SessionEvent,
}

/// The source's history through the fork turn, with new turn and message
/// ids, plus the turn id map (source → copy) for the checkpoint rows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CopiedHistory {
    pub events: Vec<CopiedEvent>,
    pub turns: Vec<(String, String)>,
}

/// Copies the live (non-reverted) events up to and including the
/// `turn_ended` of `turn_id`. `new_id` makes fresh ids (UUIDv7 in the
/// daemon). Rollback markers are left out (their turns are gone), and so
/// are messages still waiting in the queue.
pub fn history_through_turn(
    rows: &[SessionEventRow],
    turn_id: &str,
    mut new_id: impl FnMut() -> String,
) -> CopiedHistory {
    let mut turns: HashMap<String, String> = HashMap::new();
    let mut turn_order: Vec<(String, String)> = Vec::new();
    let mut messages: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    let mut map_msg = |id: &str, new_id: &mut dyn FnMut() -> String| -> String {
        messages.entry(id.to_owned()).or_insert_with(new_id).clone()
    };
    for row in rows.iter().filter(|r| r.reverted_at.is_none()) {
        let (event_id, event, last) = match &row.event {
            // A message still waiting in the queue was never part of this
            // conversation (queued messages show from the queue, which the
            // fork does not copy).
            SessionEvent::UserMessage {
                delivery: UserDelivery::Queued,
                ..
            } => continue,
            SessionEvent::UserMessage {
                message_id,
                text,
                delivery,
                attachments,
                origin,
            } => {
                let m = map_msg(message_id, &mut new_id);
                (
                    crate::session::user_event_id(&m),
                    SessionEvent::UserMessage {
                        message_id: m,
                        text: text.clone(),
                        delivery: *delivery,
                        attachments: attachments.clone(),
                        origin: *origin,
                    },
                    false,
                )
            }
            SessionEvent::TurnStarted {
                turn_id: t,
                start_checkpoint,
                message_ids,
            } => {
                let nt = new_id();
                turns.insert(t.clone(), nt.clone());
                turn_order.push((t.clone(), nt.clone()));
                let ids = message_ids
                    .iter()
                    .map(|m| map_msg(m, &mut new_id))
                    .collect();
                (
                    new_id(),
                    SessionEvent::TurnStarted {
                        turn_id: nt,
                        start_checkpoint: start_checkpoint.clone(),
                        message_ids: ids,
                    },
                    false,
                )
            }
            SessionEvent::TurnEnded {
                turn_id: t,
                outcome,
                end_checkpoint,
                stats,
                duration_ms,
                cost_usd,
                error,
                files,
                files_truncated,
            } => {
                let nt = turns.get(t).cloned().unwrap_or_else(&mut new_id);
                (
                    new_id(),
                    SessionEvent::TurnEnded {
                        turn_id: nt,
                        outcome: *outcome,
                        end_checkpoint: end_checkpoint.clone(),
                        stats: *stats,
                        duration_ms: *duration_ms,
                        cost_usd: *cost_usd,
                        error: error.clone(),
                        files: files.clone(),
                        files_truncated: *files_truncated,
                    },
                    t == turn_id,
                )
            }
            SessionEvent::Rollback { .. } => continue,
            SessionEvent::Sdk { .. } => {
                let id = if row.event_id.starts_with("sdk:") {
                    row.event_id.clone()
                } else {
                    new_id()
                };
                (id, row.event.clone(), false)
            }
            other => (new_id(), other.clone(), false),
        };
        out.push(CopiedEvent {
            event_id,
            ts: row.ts,
            event,
        });
        if last {
            break;
        }
    }
    CopiedHistory {
        events: out,
        turns: turn_order,
    }
}

/// The id of a copied turn's checkpoint in the new chat:
/// `session-<sid>-fork-<tid>-<phase>`. It starts with `session-<sid>-` so
/// the chat's cleanup removes it with its own, and it is not `-turn-`: a
/// rollback tells a copied checkpoint (saved on the source worktree's
/// branch) from one of the chat's own turns.
pub fn copied_checkpoint_id(
    session_id: &str,
    turn_id: &str,
    phase: mx_store::CheckpointPhase,
) -> String {
    let p = match phase {
        mx_store::CheckpointPhase::Start => "start",
        mx_store::CheckpointPhase::End => "end",
    };
    format!("session-{session_id}-fork-{turn_id}-{p}")
}

/// Whether `checkpoint_id` is one of the chat's own turn checkpoints (not
/// one copied by a fork).
pub fn is_own_checkpoint(session_id: &str, checkpoint_id: &str) -> bool {
    checkpoint_id.starts_with(&format!("session-{session_id}-turn-"))
}

/// Points the copied turns' `turn_started`/`turn_ended` checkpoint names
/// at the new chat's copies (`renamed`: source checkpoint id → copy id).
pub fn rename_checkpoints(history: &mut CopiedHistory, renamed: &HashMap<String, String>) {
    for e in &mut history.events {
        let name = match &mut e.event {
            SessionEvent::TurnStarted {
                start_checkpoint, ..
            } => start_checkpoint,
            SessionEvent::TurnEnded { end_checkpoint, .. } => end_checkpoint,
            _ => continue,
        };
        if let Some(n) = renamed.get(name.as_str()) {
            *name = n.clone();
        }
    }
}

/// Copies checkpoint `from` to `to` (both ids) in the repository of `cwd`
/// (refs are shared by every worktree of a repository). Returns the
/// commit.
pub fn copy_checkpoint_ref(cwd: &Path, from: &str, to: &str) -> mx_git::Result<String> {
    use mx_git::cmd::Cmd;
    let commit = Cmd::git(cwd)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{}^{{commit}}", mx_git::checkpoint::ref_name(from)),
        ])
        .opt_text()?
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .ok_or_else(|| mx_git::Error::NotFound {
            what: format!("checkpoint {from}"),
        })?;
    Cmd::git(cwd)
        .args([
            "update-ref",
            "-m",
            "multiplex fork",
            &mx_git::checkpoint::ref_name(to),
            &commit,
        ])
        .run()?;
    Ok(commit)
}

/// The `forked` row's text.
pub fn forked_text(title: &str) -> String {
    format!("Forked from “{}”", title.trim())
}

/// The `forked` system row (stored as a daemon-authored SDK message; the
/// event id is `sdk:<uuid>`).
pub fn forked_event(uuid: &str, data: &ForkedItemData) -> SessionEvent {
    SessionEvent::Sdk {
        message: mx_store::items::multiplex_system_message(
            uuid,
            SystemEvent::Forked,
            &forked_text(&data.title),
            serde_json::to_value(data).ok(),
        ),
    }
}

/// A checkpoint id from its ref name (`refs/multiplex/checkpoints/<id>`).
pub fn checkpoint_id_from_ref(ref_name: &str) -> Option<&str> {
    ref_name
        .strip_prefix(mx_git::checkpoint::REF_PREFIX)
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mx_proto::{DiffStats, NoticeLevel, TurnOutcome};
    use serde_json::json;

    fn row(idx: u64, id: &str, ev: SessionEvent) -> SessionEventRow {
        SessionEventRow::new("s", idx, id, 1000 + idx as i64, ev)
    }

    fn ended(t: &str) -> SessionEvent {
        SessionEvent::TurnEnded {
            turn_id: t.into(),
            outcome: TurnOutcome::Success,
            end_checkpoint: format!("session-s-turn-{t}-end"),
            stats: DiffStats::default(),
            duration_ms: 5,
            cost_usd: None,
            error: None,
            files: None,
            files_truncated: false,
        }
    }

    #[test]
    fn project_folder_names() {
        assert_eq!(
            project_dir_name("/Users/me/My Mac (Air.local)/x_y"),
            "-Users-me-My-Mac--Air-local--x-y"
        );
    }

    #[test]
    fn lines_follow_the_fork() {
        let l = r#"{"type":"user","sessionId":"old","cwd":"/a","uuid":"u1"}"#;
        let v: Value = serde_json::from_str(&rewrite_line(l, "new", "/a", "/b")).unwrap();
        assert_eq!(v["sessionId"], "new");
        assert_eq!(v["cwd"], "/b");
        assert_eq!(v["uuid"], "u1");
        // Other cwds (a subfolder) and non-JSON lines are untouched.
        let l = r#"{"cwd":"/a/sub"}"#;
        let v: Value = serde_json::from_str(&rewrite_line(l, "n", "/a", "/b")).unwrap();
        assert_eq!(v["cwd"], "/a/sub");
        assert_eq!(rewrite_line("not json", "n", "/a", "/b"), "not json");
    }

    #[test]
    fn copies_and_finds_the_transcript() {
        let tmp = tempfile::tempdir().unwrap();
        let projects = tmp.path().join("projects");
        let src_dir = projects.join(project_dir_name("/w/a"));
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            src_dir.join("abc.jsonl"),
            "{\"sessionId\":\"abc\",\"cwd\":\"/w/a\"}\n\n{\"x\":1}\n",
        )
        .unwrap();
        let found = find_transcript(&projects, "/w/a", "abc").unwrap();
        // A different spelling of the cwd still finds it.
        assert_eq!(
            find_transcript(&projects, "/other", "abc"),
            Some(found.clone())
        );
        assert_eq!(find_transcript(&projects, "/w/a", "missing"), None);
        assert_eq!(find_transcript(&projects, "/w/a", "../x"), None);
        let dest = copy_transcript(&found, &projects, "def", "/w/a", "/w/b").unwrap();
        assert_eq!(
            dest,
            projects.join(project_dir_name("/w/b")).join("def.jsonl")
        );
        let text = std::fs::read_to_string(dest).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], json!({"sessionId": "def", "cwd": "/w/b"}));
        let long = format!("/{}", "x".repeat(MAX_PROJECT_DIR_CHARS + 1));
        assert!(copy_transcript(&found, &projects, "g", "/w/a", &long).is_err());
    }

    #[test]
    fn history_stops_after_the_fork_turn_with_new_ids() {
        let rows = vec![
            row(
                0,
                "user:m1",
                SessionEvent::UserMessage {
                    message_id: "m1".into(),
                    text: "one".into(),
                    delivery: UserDelivery::Sent,
                    attachments: vec![],
                    origin: None,
                },
            ),
            row(
                1,
                "e1",
                SessionEvent::TurnStarted {
                    turn_id: "t1".into(),
                    start_checkpoint: "session-s-turn-t1-start".into(),
                    message_ids: vec![],
                },
            ),
            row(
                2,
                "sdk:a1",
                SessionEvent::Sdk {
                    message: json!({"type": "assistant", "uuid": "a1"}),
                },
            ),
            row(3, "e2", ended("t1")),
            row(
                4,
                "e3",
                SessionEvent::Notice {
                    level: NoticeLevel::Info,
                    title: "n".into(),
                    text: None,
                },
            ),
            row(
                5,
                "e4",
                SessionEvent::TurnStarted {
                    turn_id: "t2".into(),
                    start_checkpoint: String::new(),
                    message_ids: vec!["m9".into()],
                },
            ),
            row(6, "e5", ended("t2")),
            row(
                7,
                "e6",
                SessionEvent::TurnStarted {
                    turn_id: "t3".into(),
                    start_checkpoint: String::new(),
                    message_ids: vec![],
                },
            ),
        ];
        let mut n = 0;
        let h = history_through_turn(&rows, "t2", || {
            n += 1;
            format!("n{n}")
        });
        assert_eq!(h.events.len(), 7, "{h:#?}");
        assert_eq!(h.turns.len(), 2);
        assert_eq!(h.turns[0].0, "t1");
        assert_ne!(h.turns[0].1, "t1");
        // The user message keeps its event id form with the new message id.
        match &h.events[0].event {
            SessionEvent::UserMessage { message_id, .. } => {
                assert_ne!(message_id, "m1");
                assert_eq!(h.events[0].event_id, format!("user:{message_id}"));
            }
            e => panic!("{e:?}"),
        }
        // SDK events keep their ids (resume refers to the uuids).
        assert_eq!(h.events[2].event_id, "sdk:a1");
        // Turn ids are rewritten consistently; checkpoints point at the source.
        match (&h.events[1].event, &h.events[3].event) {
            (
                SessionEvent::TurnStarted {
                    turn_id: a,
                    start_checkpoint,
                    ..
                },
                SessionEvent::TurnEnded { turn_id: b, .. },
            ) => {
                assert_eq!(a, b);
                assert_eq!(a, &h.turns[0].1);
                assert_eq!(start_checkpoint, "session-s-turn-t1-start");
            }
            e => panic!("{e:?}"),
        }
        match &h.events[5].event {
            SessionEvent::TurnStarted { message_ids, .. } => {
                assert_eq!(message_ids.len(), 1);
                assert_ne!(message_ids[0], "m9");
            }
            e => panic!("{e:?}"),
        }
        assert!(matches!(h.events[6].event, SessionEvent::TurnEnded { .. }));
    }

    #[test]
    fn queued_messages_are_not_copied() {
        let user = |id: &str, delivery| SessionEvent::UserMessage {
            message_id: id.into(),
            text: id.into(),
            delivery,
            attachments: vec![],
            origin: None,
        };
        let rows = vec![
            row(0, "user:m1", user("m1", UserDelivery::Sent)),
            row(
                1,
                "e1",
                SessionEvent::TurnStarted {
                    turn_id: "t1".into(),
                    start_checkpoint: "session-s-turn-t1-start".into(),
                    message_ids: vec![],
                },
            ),
            // Queued during the fork turn: the agent never saw it there.
            row(2, "user:q1", user("q1", UserDelivery::Queued)),
            row(3, "e2", ended("t1")),
        ];
        let mut n = 0;
        let mut h = history_through_turn(&rows, "t1", || {
            n += 1;
            format!("n{n}")
        });
        assert_eq!(h.events.len(), 3, "{h:#?}");
        assert!(!h.events.iter().any(|e| matches!(
            &e.event,
            SessionEvent::UserMessage { text, .. } if text == "q1"
        )));
        // Copied checkpoints get the new chat's names.
        let renamed = HashMap::from([(
            "session-s-turn-t1-start".to_owned(),
            copied_checkpoint_id("new", &h.turns[0].1, mx_store::CheckpointPhase::Start),
        )]);
        rename_checkpoints(&mut h, &renamed);
        match &h.events[1].event {
            SessionEvent::TurnStarted {
                start_checkpoint, ..
            } => {
                assert!(start_checkpoint.starts_with("session-new-fork-"));
                assert!(!is_own_checkpoint("new", start_checkpoint));
            }
            e => panic!("{e:?}"),
        }
        assert!(is_own_checkpoint("new", "session-new-turn-t-start"));
        assert!(!is_own_checkpoint("new", "session-old-turn-t-start"));
    }

    #[test]
    fn forked_row_and_checkpoint_refs() {
        let ev = forked_event(
            "u",
            &ForkedItemData {
                from_session_id: "s".into(),
                from_workspace_id: "w".into(),
                turn_id: "t".into(),
                title: " Fix login ".into(),
            },
        );
        match ev {
            SessionEvent::Sdk { message } => {
                assert_eq!(message["event"], "forked");
                assert_eq!(message["text"], "Forked from “Fix login”");
                assert_eq!(message["data"]["fromWorkspaceId"], "w");
            }
            e => panic!("{e:?}"),
        }
        assert_eq!(
            checkpoint_id_from_ref("refs/multiplex/checkpoints/session-a-turn-b-start"),
            Some("session-a-turn-b-start")
        );
        assert_eq!(checkpoint_id_from_ref("refs/heads/main"), None);
    }
}
