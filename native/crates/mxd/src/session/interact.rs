//! Pure rules of §2.8: interactions from permission requests, the one extra
//! option, decision → SDK permission result, the system instruction, and
//! reading cost/usage from SDK messages.

use std::path::Path;

use mx_proto::chat::{ExtraDecision, ExtraOption, Question};
use mx_proto::sidecar::{DEFAULT_DENY_MESSAGE, PermissionParams, PermissionResult, destination};
use mx_proto::tools::{EDIT_TOOLS, is_edit_tool, is_mcp_tool, is_web_tool};
use mx_proto::{
    Decision, Interaction, InteractionResolution, PermissionMode, TurnOutcome, summarize_tool,
};
use serde_json::{Value, json};

/// Message of a plan rejected because the user queued a message (§2.8).
pub const PLAN_SUPERSEDED_MESSAGE: &str = "The user sent a new message instead.";
/// M3: message of a plan raised while a message waits in the queue.
pub const PLAN_QUEUED_MESSAGE: &str = "A queued message is waiting; revise the plan after it.";
/// Default feedback of a rejected plan.
pub const PLAN_REJECTED_MESSAGE: &str = "The user rejected the plan.";
/// Message of interactions still pending when their turn ended.
pub const TURN_ENDED_MESSAGE: &str = "The turn ended.";
/// Message of interactions the sidecar cancelled.
pub const CANCELLED_MESSAGE: &str = "Cancelled.";

/// The kind of a pending interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Permission,
    Question,
    Plan,
}

impl Kind {
    pub fn of(i: &Interaction) -> Kind {
        match i {
            Interaction::Permission { .. } => Kind::Permission,
            Interaction::Question { .. } => Kind::Question,
            Interaction::Plan { .. } => Kind::Plan,
        }
    }
}

/// The one extra option (§2.8) for a permission prompt.
pub fn extra_option(tool_name: &str, suggestions: &[Value]) -> Option<ExtraOption> {
    if is_edit_tool(tool_name) {
        return Some(ExtraOption {
            label: "Allow all edits this session".to_owned(),
            decision: ExtraDecision::AllowSession,
        });
    }
    if tool_name == "Bash" {
        let rule = suggestions.iter().find_map(rule_of)?;
        return Some(ExtraOption {
            label: format!("Yes, and don't ask again for `{rule}`"),
            decision: ExtraDecision::AllowAlways,
        });
    }
    if is_mcp_tool(tool_name) || is_web_tool(tool_name) {
        return Some(ExtraOption {
            label: format!("Always allow `{tool_name}`"),
            decision: ExtraDecision::AllowAlways,
        });
    }
    None
}

/// The rule text of an `addRules` suggestion (`ruleContent`, or the tool name).
fn rule_of(s: &Value) -> Option<String> {
    let rule = s.get("rules")?.as_array()?.first()?;
    match rule.get("ruleContent").and_then(Value::as_str) {
        Some(c) if !c.is_empty() => Some(c.to_owned()),
        _ => rule
            .get("toolName")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

/// What a permission request becomes. Plans carry their markdown; the caller
/// writes the plan file and fills in `planPath`.
pub fn build_interaction(p: &PermissionParams, root: &str) -> Interaction {
    match p.tool_name.as_str() {
        "AskUserQuestion" => {
            let questions: Vec<Question> = p
                .input
                .get("questions")
                .and_then(|q| serde_json::from_value(q.clone()).ok())
                .unwrap_or_else(|| lenient_questions(&p.input));
            Interaction::Question { questions }
        }
        "ExitPlanMode" => Interaction::Plan {
            plan: p
                .input
                .get("plan")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            plan_path: String::new(),
        },
        _ => {
            let suggestions = p.suggestions.clone().unwrap_or_default();
            Interaction::Permission {
                tool_name: p.tool_name.clone(),
                summary: summarize_tool(&p.tool_name, &p.input, root),
                input: p.input.clone(),
                tool_use_id: p.tool_use_id.clone(),
                blocked_path: p.blocked_path.clone(),
                extra_option: extra_option(&p.tool_name, &suggestions),
                // M3: chat fills it for subagent requests.
                subagent: None,
            }
        }
    }
}

/// Reads questions whose fields are partly missing (the SDK schema is
/// strict, but a malformed input must still reach the user).
fn lenient_questions(input: &Value) -> Vec<Question> {
    let Some(arr) = input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .map(|q| Question {
            question: q
                .get("question")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            header: q
                .get("header")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            multi_select: q
                .get("multiSelect")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            options: q
                .get("options")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .map(|o| mx_proto::QuestionOption {
                            label: o
                                .get("label")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            description: o
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect()
}

/// Whether `decision` can resolve an interaction of `kind`.
pub fn decision_allowed(kind: Kind, decision: Decision) -> bool {
    match kind {
        Kind::Permission => matches!(
            decision,
            Decision::Allow | Decision::AllowSession | Decision::AllowAlways | Decision::Deny
        ),
        Kind::Question => matches!(decision, Decision::Answer | Decision::Deny),
        Kind::Plan => matches!(
            decision,
            Decision::ApprovePlan | Decision::RejectPlan | Decision::HandOffPlan | Decision::Deny
        ),
    }
}

fn add_rules(tools: &[&str], destination: &str) -> Value {
    json!({
        "type": "addRules",
        "rules": tools.iter().map(|t| json!({"toolName": t})).collect::<Vec<_>>(),
        "behavior": "allow",
        "destination": destination,
    })
}

/// The SDK permission result for a resolution (§2.8 table).
///
/// - `allowSession` on an edit tool allows every edit tool for the session
///   (rules, not a mode change, so the session's mode stays what Multiplex
///   shows); otherwise the SDK suggestions retargeted to the session.
/// - `allowAlways` saves the suggestions to local settings, or a rule for the
///   tool when the SDK suggested none.
/// - `approvePlan` with `switch_to_accept_edits` also switches the CLI to
///   `acceptEdits` for the session.
pub fn permission_result(
    interaction: &Interaction,
    resolution: &InteractionResolution,
    suggestions: &[Value],
    plan_mode_after: Option<PermissionMode>,
) -> PermissionResult {
    let tool_name = match interaction {
        Interaction::Permission { tool_name, .. } => tool_name.as_str(),
        Interaction::Question { .. } => "AskUserQuestion",
        Interaction::Plan { .. } => "ExitPlanMode",
    };
    let message = resolution.message.clone().filter(|m| !m.trim().is_empty());
    match resolution.decision {
        Decision::Allow => PermissionResult::allow(),
        Decision::AllowSession => {
            let updates = if is_edit_tool(tool_name) {
                vec![add_rules(EDIT_TOOLS, destination::SESSION)]
            } else {
                let s = mx_proto::sidecar::retarget_suggestions(suggestions, destination::SESSION);
                if s.is_empty() {
                    vec![add_rules(&[tool_name], destination::SESSION)]
                } else {
                    s
                }
            };
            PermissionResult::allow_with_permissions(updates)
        }
        Decision::AllowAlways => {
            let s =
                mx_proto::sidecar::retarget_suggestions(suggestions, destination::LOCAL_SETTINGS);
            let updates = if s.is_empty() {
                vec![add_rules(&[tool_name], destination::LOCAL_SETTINGS)]
            } else {
                s
            };
            PermissionResult::allow_with_permissions(updates)
        }
        Decision::Deny => {
            PermissionResult::deny(message.unwrap_or_else(|| DEFAULT_DENY_MESSAGE.to_owned()))
        }
        Decision::Answer => {
            let input = match interaction {
                Interaction::Permission { input, .. } => input.clone(),
                _ => Value::Null,
            };
            let mut obj = match input {
                Value::Object(m) => m,
                _ => serde_json::Map::new(),
            };
            obj.insert(
                "answers".to_owned(),
                serde_json::to_value(resolution.answers.clone().unwrap_or_default())
                    .unwrap_or(Value::Null),
            );
            PermissionResult::allow_with_input(Value::Object(obj))
        }
        // `plan_mode_after`: the mode the chat leaves plan mode for
        // (`acceptEdits`, or lower under the org's `maxPermissionMode`;
        // `plan` itself keeps the agent planning).
        Decision::ApprovePlan => {
            if let Some(mode) = plan_mode_after {
                PermissionResult::allow_with_permissions(vec![json!({
                    "type": "setMode",
                    "mode": mode,
                    "destination": "session",
                })])
            } else {
                PermissionResult::allow()
            }
        }
        Decision::RejectPlan => PermissionResult::deny_and_interrupt(
            message.unwrap_or_else(|| PLAN_REJECTED_MESSAGE.to_owned()),
        ),
        // M3 `planHandOff` (protocols §5.4.3): the plan moves to a new chat.
        Decision::HandOffPlan => {
            PermissionResult::deny_and_interrupt("Plan handed off to a new chat.")
        }
    }
}

/// `answer` needs the question's original input (stored in the pending
/// record, since the Question interaction keeps only the parsed questions).
pub fn answer_result(input: &Value, resolution: &InteractionResolution) -> PermissionResult {
    let mut obj = match input {
        Value::Object(m) => m.clone(),
        _ => serde_json::Map::new(),
    };
    obj.insert(
        "answers".to_owned(),
        serde_json::to_value(resolution.answers.clone().unwrap_or_default()).unwrap_or(Value::Null),
    );
    PermissionResult::allow_with_input(Value::Object(obj))
}

/// The `<system_instruction>` block prefixed to the first message of a new
/// session (§3).
pub fn system_instruction(worktree: &str, branch: &str, target_branch: &str) -> String {
    format!(
        "<system_instruction>\n\
         You are working in a git worktree managed by Multiplex: {worktree}\n\
         You are on branch \"{branch}\", which will be merged into \"{target_branch}\".\n\
         Use the .multiplex/ folder in this worktree for scratch files (plans/, attachments/, tmp/ and todos.md); it is never committed.\n\
         Other agents work on other branches in other folders at the same time. Do not switch branches or edit outside this folder.\n\
         </system_instruction>"
    )
}

/// The text the agent receives for a user message: attachments listed, and
/// the system instruction first when `instruction` is given.
pub fn agent_text(text: &str, attachments: &[String], instruction: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(i) = instruction {
        out.push_str(i);
        out.push_str("\n\n");
    }
    out.push_str(text);
    if !attachments.is_empty() {
        out.push_str("\n\nAttached files:\n");
        for a in attachments {
            out.push_str("- ");
            out.push_str(a);
            out.push('\n');
        }
    }
    out
}

/// Context tokens of a top-level assistant message (`message.usage`).
pub fn context_tokens(msg: &Value) -> Option<u64> {
    let u = msg.get("message")?.get("usage")?;
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    let total = n("input_tokens")
        + n("cache_creation_input_tokens")
        + n("cache_read_input_tokens")
        + n("output_tokens");
    (total > 0).then_some(total)
}

/// Sum of `outputTokens` over a result's `modelUsage` (cumulative for the
/// CLI process, including restored usage).
fn cumulative_output_tokens(result: &Value) -> Option<u64> {
    let models = result.get("modelUsage")?.as_object()?;
    Some(
        models
            .values()
            .filter_map(|m| m.get("outputTokens").and_then(Value::as_u64))
            .sum(),
    )
}

/// The cumulative cost a resumed run started from.
///
/// `total_cost_usd` is cumulative per CLI process, and when the CLI resumes
/// a session whose previous process saved its costs on exit, it restores
/// them: the resumed run's first `total_cost_usd` then includes everything
/// the earlier runs cost. `prev` is the last `result` of the earlier run,
/// `first` the resumed run's first `result`. The restore is recognized by
/// the cumulative `modelUsage` output tokens, which then exceed the earlier
/// run's total plus this turn's own `usage.output_tokens`; otherwise the run
/// started from zero.
pub fn resumed_cost_baseline(prev: &Value, first: &Value) -> f64 {
    let total = |v: &Value| v.get("total_cost_usd").and_then(Value::as_f64);
    let (Some(prev_total), Some(first_total)) = (total(prev), total(first)) else {
        return 0.0;
    };
    let (Some(prev_out), Some(first_out)) = (
        cumulative_output_tokens(prev),
        cumulative_output_tokens(first),
    ) else {
        return 0.0;
    };
    let turn_out = first
        .get("usage")
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let restored = prev_total > 0.0
        && prev_out > 0
        && first_total >= prev_total
        && first_out >= prev_out + turn_out;
    if restored { prev_total } else { 0.0 }
}

/// The largest `contextWindow` in a result's `modelUsage`.
pub fn context_window(result: &Value) -> Option<u64> {
    result
        .get("modelUsage")?
        .as_object()?
        .values()
        .filter_map(|m| m.get("contextWindow").and_then(Value::as_u64))
        .max()
}

/// How a turn ended, from its SDK `result` message.
pub fn result_outcome(result: &Value, interrupt_requested: bool) -> (TurnOutcome, Option<String>) {
    let subtype = result.get("subtype").and_then(Value::as_str).unwrap_or("");
    let is_error = result
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let terminal = result
        .get("terminal_reason")
        .and_then(Value::as_str)
        .unwrap_or("");
    if interrupt_requested || terminal.starts_with("aborted") {
        return (TurnOutcome::Interrupted, None);
    }
    if subtype == "success" && !is_error {
        return (TurnOutcome::Success, None);
    }
    let errors: Vec<String> = result
        .get("errors")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let error = if !errors.is_empty() {
        errors.join("; ")
    } else if let Some(r) = result
        .get("result")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        r.to_owned()
    } else if subtype.is_empty() {
        "The turn failed.".to_owned()
    } else {
        subtype.replace('_', " ")
    };
    (TurnOutcome::Error, Some(error))
}

/// Writes a plan to `<worktree>/.multiplex/plans/<slug>.md` (never through a
/// symlink, never overwriting another plan) and returns its absolute path.
pub fn write_plan_file(worktree: &Path, plan: &str) -> std::io::Result<String> {
    use std::io::Write;
    let dir = worktree.join(".multiplex").join("plans");
    std::fs::create_dir_all(&dir)?;
    for d in [worktree.join(".multiplex"), dir.clone()] {
        if std::fs::symlink_metadata(&d)?.file_type().is_symlink() {
            return Err(std::io::Error::other(format!(
                "{} is a symlink",
                d.display()
            )));
        }
    }
    let slug = crate::naming::plan_slug(plan);
    for n in 1..1000 {
        let name = if n == 1 {
            format!("{slug}.md")
        } else {
            format!("{slug}-{n}.md")
        };
        let path = dir.join(name);
        // An identical plan (the agent re-proposed it) reuses its file.
        if let Ok(existing) = std::fs::read_to_string(&path)
            && existing == plan
            && !std::fs::symlink_metadata(&path)?.file_type().is_symlink()
        {
            return Ok(path.to_string_lossy().into_owned());
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                f.write_all(plan.as_bytes())?;
                return Ok(path.to_string_lossy().into_owned());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("too many plans with the same name"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mx_proto::ResolvedBy;

    fn res(decision: Decision, message: Option<&str>) -> InteractionResolution {
        InteractionResolution {
            decision,
            message: message.map(str::to_owned),
            answers: None,
            by: ResolvedBy {
                client_kind: "test".into(),
                name: "t".into(),
            },
            at: 1,
        }
    }

    fn perm(tool: &str) -> Interaction {
        Interaction::Permission {
            tool_name: tool.into(),
            summary: String::new(),
            input: json!({"command": "npm test"}),
            tool_use_id: "t1".into(),
            blocked_path: None,
            extra_option: None,
            subagent: None,
        }
    }

    #[test]
    fn extra_options() {
        let e = extra_option("Edit", &[]).unwrap();
        assert_eq!(e.decision, ExtraDecision::AllowSession);
        assert_eq!(e.label, "Allow all edits this session");
        assert!(extra_option("Bash", &[]).is_none());
        let s = vec![
            json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"behavior":"allow","destination":"localSettings"}),
        ];
        let b = extra_option("Bash", &s).unwrap();
        assert_eq!(b.decision, ExtraDecision::AllowAlways);
        assert_eq!(b.label, "Yes, and don't ask again for `npm test:*`");
        assert_eq!(
            extra_option("mcp__github__list", &[]).unwrap().label,
            "Always allow `mcp__github__list`"
        );
        assert_eq!(
            extra_option("WebFetch", &[]).unwrap().decision,
            ExtraDecision::AllowAlways
        );
        assert!(extra_option("Read", &[]).is_none());
    }

    #[test]
    fn decision_table() {
        let s = vec![
            json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"behavior":"allow","destination":"session"}),
        ];
        let i = perm("Bash");
        assert_eq!(
            serde_json::to_value(permission_result(&i, &res(Decision::Allow, None), &s, None))
                .unwrap(),
            json!({"behavior":"allow"})
        );
        let r = serde_json::to_value(permission_result(
            &i,
            &res(Decision::AllowAlways, None),
            &s,
            None,
        ))
        .unwrap();
        assert_eq!(r["updatedPermissions"][0]["destination"], "localSettings");
        let r = serde_json::to_value(permission_result(
            &i,
            &res(Decision::AllowSession, None),
            &s,
            None,
        ))
        .unwrap();
        assert_eq!(r["updatedPermissions"][0]["destination"], "session");
        let r = serde_json::to_value(permission_result(
            &perm("Write"),
            &res(Decision::AllowSession, None),
            &[],
            None,
        ))
        .unwrap();
        assert_eq!(
            r["updatedPermissions"][0]["rules"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        let r = serde_json::to_value(permission_result(
            &perm("WebFetch"),
            &res(Decision::AllowAlways, None),
            &[],
            None,
        ))
        .unwrap();
        assert_eq!(
            r["updatedPermissions"][0]["rules"][0]["toolName"],
            "WebFetch"
        );
        assert_eq!(
            serde_json::to_value(permission_result(&i, &res(Decision::Deny, None), &s, None))
                .unwrap(),
            json!({"behavior":"deny","message":"The user declined."})
        );
        assert_eq!(
            serde_json::to_value(permission_result(
                &i,
                &res(Decision::Deny, Some("no")),
                &s,
                None
            ))
            .unwrap(),
            json!({"behavior":"deny","message":"no"})
        );
        let plan = Interaction::Plan {
            plan: "# P".into(),
            plan_path: "x".into(),
        };
        assert_eq!(
            serde_json::to_value(permission_result(
                &plan,
                &res(Decision::RejectPlan, Some("redo")),
                &[],
                None
            ))
            .unwrap(),
            json!({"behavior":"deny","message":"redo","interrupt":true})
        );
        let r = serde_json::to_value(permission_result(
            &plan,
            &res(Decision::ApprovePlan, None),
            &[],
            Some(PermissionMode::AcceptEdits),
        ))
        .unwrap();
        assert_eq!(r["updatedPermissions"][0]["mode"], "acceptEdits");
        // Under an org limit the plan leaves for a lower mode, or stays.
        for (mode, wire) in [
            (PermissionMode::Default, "default"),
            (PermissionMode::Plan, "plan"),
        ] {
            let r = serde_json::to_value(permission_result(
                &plan,
                &res(Decision::ApprovePlan, None),
                &[],
                Some(mode),
            ))
            .unwrap();
            assert_eq!(r["updatedPermissions"][0]["mode"], wire);
        }
        assert_eq!(
            serde_json::to_value(permission_result(
                &plan,
                &res(Decision::ApprovePlan, None),
                &[],
                None
            ))
            .unwrap(),
            json!({"behavior":"allow"})
        );
        let mut a = res(Decision::Answer, None);
        a.answers = Some([("Q?".to_owned(), "Yes".to_owned())].into());
        let r = serde_json::to_value(answer_result(&json!({"questions": []}), &a)).unwrap();
        assert_eq!(r["updatedInput"]["answers"]["Q?"], "Yes");
        assert!(r["updatedInput"]["questions"].is_array());
    }

    #[test]
    fn decisions_per_kind() {
        assert!(decision_allowed(Kind::Permission, Decision::AllowSession));
        assert!(!decision_allowed(Kind::Permission, Decision::Answer));
        assert!(decision_allowed(Kind::Question, Decision::Answer));
        assert!(!decision_allowed(Kind::Question, Decision::Allow));
        assert!(decision_allowed(Kind::Plan, Decision::RejectPlan));
        assert!(!decision_allowed(Kind::Plan, Decision::AllowAlways));
    }

    #[test]
    fn interactions_from_requests() {
        let p = PermissionParams {
            session_id: "s".into(),
            tool_name: "AskUserQuestion".into(),
            input: json!({"questions":[{"question":"Color?","header":"C","multiSelect":false,"options":[{"label":"Red","description":"r"}]}]}),
            tool_use_id: "t".into(),
            suggestions: None,
            blocked_path: None,
        };
        match build_interaction(&p, "/w") {
            Interaction::Question { questions } => assert_eq!(questions[0].options[0].label, "Red"),
            other => panic!("{other:?}"),
        }
        let p = PermissionParams {
            tool_name: "Bash".into(),
            input: json!({"command": "ls /w/src"}),
            ..p
        };
        match build_interaction(&p, "/w") {
            Interaction::Permission {
                summary,
                extra_option,
                ..
            } => {
                assert_eq!(summary, "ls /w/src");
                assert!(extra_option.is_none());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn outcomes_and_usage() {
        let ok = json!({"type":"result","subtype":"success","is_error":false,"terminal_reason":"completed"});
        assert_eq!(result_outcome(&ok, false).0, TurnOutcome::Success);
        assert_eq!(result_outcome(&ok, true).0, TurnOutcome::Interrupted);
        let aborted = json!({"subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_tools"});
        assert_eq!(result_outcome(&aborted, false).0, TurnOutcome::Interrupted);
        let err = json!({"subtype":"error_max_turns","is_error":true,"errors":["too many turns"]});
        assert_eq!(
            result_outcome(&err, false),
            (TurnOutcome::Error, Some("too many turns".to_owned()))
        );
        let a = json!({"message":{"usage":{"input_tokens":10,"cache_read_input_tokens":5,"output_tokens":2}}});
        assert_eq!(context_tokens(&a), Some(17));
        assert_eq!(context_tokens(&json!({"message":{"usage":{}}})), None);
        let r = json!({"modelUsage":{"a":{"contextWindow":200000},"b":{"contextWindow":1000000}}});
        assert_eq!(context_window(&r), Some(1_000_000));
    }

    #[test]
    fn texts() {
        let i = system_instruction("/w/x", "fix-bug", "main");
        assert!(i.starts_with("<system_instruction>") && i.ends_with("</system_instruction>"));
        assert!(
            i.contains("/w/x")
                && i.contains("fix-bug")
                && i.contains("\"main\"")
                && i.contains(".multiplex/")
        );
        assert!(i.contains("Do not switch branches or edit outside this folder"));
        let t = agent_text("hello", &["a.png".into()], Some("<si/>"));
        assert_eq!(t, "<si/>\n\nhello\n\nAttached files:\n- a.png\n");
        assert_eq!(agent_text("hi", &[], None), "hi");
    }

    #[test]
    fn plan_files() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = write_plan_file(dir.path(), "# Add a feature\nx").unwrap();
        assert!(p1.ends_with(".multiplex/plans/add-a-feature.md"));
        assert_eq!(std::fs::read_to_string(&p1).unwrap(), "# Add a feature\nx");
        let same = write_plan_file(dir.path(), "# Add a feature\nx").unwrap();
        assert_eq!(same, p1);
        let p2 = write_plan_file(dir.path(), "# Add a feature\ny").unwrap();
        assert!(p2.ends_with("add-a-feature-2.md"));
    }

    #[test]
    fn resumed_runs_do_not_count_restored_costs() {
        use serde_json::json;
        let result = |total: f64, cum_out: u64, turn_out: u64| {
            json!({"type": "result", "total_cost_usd": total,
                   "usage": {"output_tokens": turn_out},
                   "modelUsage": {"claude-haiku-5-5": {"outputTokens": cum_out, "costUSD": total}}})
        };
        // Observed live: run 1 ended at $0.0117 (506 output tokens); the
        // resumed run's first turn reports $0.0128 cumulative, 511 tokens of
        // which 5 are its own.
        let prev = result(0.01171623, 506, 380);
        let first = result(0.01282445, 511, 5);
        let base = resumed_cost_baseline(&prev, &first);
        assert_eq!(base, 0.01171623);
        assert!((0.01282445 - base - 0.00110822).abs() < 1e-9);
        // The CLI did not restore (fresh process accounting): from zero.
        assert_eq!(resumed_cost_baseline(&prev, &result(0.002, 30, 25)), 0.0);
        // A cumulative total below the earlier one cannot include it.
        assert_eq!(resumed_cost_baseline(&prev, &result(0.011, 900, 5)), 0.0);
        // No usage data: no baseline.
        assert_eq!(
            resumed_cost_baseline(
                &json!({"total_cost_usd": 0.5}),
                &json!({"total_cost_usd": 0.7})
            ),
            0.0
        );
    }
}
