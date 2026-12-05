//! Tool summaries (§2.4) and tool classification (§2.8, §3.3).

use serde_json::Value;

/// Maximum length (in characters) of a compact-JSON summary.
pub const MAX_JSON_SUMMARY_CHARS: usize = 140;

/// Tools whose writes are confined to `allowedWriteRoots` (matcher
/// `Write|Edit|MultiEdit|NotebookEdit`).
pub const EDIT_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit"];

/// Tools exempt from `session.toolGate` (they never modify the worktree).
pub const TOOL_GATE_EXEMPT: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "LS",
    "WebFetch",
    "WebSearch",
    "TodoWrite",
    "Task",
    "Agent",
    "ExitPlanMode",
];

/// Web tools (offered "Always allow `<tool>`").
pub const WEB_TOOLS: &[&str] = &["WebFetch", "WebSearch"];

pub fn is_edit_tool(name: &str) -> bool {
    EDIT_TOOLS.contains(&name)
}

/// True when the sidecar must call `session.toolGate` before `name` runs.
pub fn requires_tool_gate(name: &str) -> bool {
    !TOOL_GATE_EXEMPT.contains(&name)
}

pub fn is_mcp_tool(name: &str) -> bool {
    name.starts_with("mcp__")
}

pub fn is_web_tool(name: &str) -> bool {
    WEB_TOOLS.contains(&name)
}

/// The path an edit tool writes (`file_path`, or `notebook_path` for NotebookEdit).
pub fn edit_target(input: &Value) -> Option<&str> {
    input
        .get("file_path")
        .and_then(Value::as_str)
        .or_else(|| input.get("notebook_path").and_then(Value::as_str))
}

/// Shows `path` relative to `root` when it is inside it.
pub fn relative_to_root(path: &str, root: &str) -> String {
    let root = root.trim_end_matches('/');
    if root.is_empty() {
        return path.to_owned();
    }
    if path == root {
        return ".".to_owned();
    }
    match path
        .strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        Some(rel) if !rel.is_empty() => rel.to_owned(),
        _ => path.to_owned(),
    }
}

fn str_field<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Collapses multi-line text to its first non-blank line, adding ` …` when
/// lines were dropped.
fn one_line(s: &str) -> String {
    let s = s.trim();
    let mut lines = s
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty());
    let first = lines.next().unwrap_or("").trim();
    if lines.next().is_some() {
        format!("{first} …")
    } else {
        first.to_owned()
    }
}

fn compact_json(input: &Value) -> String {
    let json = serde_json::to_string(input).unwrap_or_default();
    if json.chars().count() <= MAX_JSON_SUMMARY_CHARS {
        json
    } else {
        let mut out: String = json.chars().take(MAX_JSON_SUMMARY_CHARS - 1).collect();
        out.push('…');
        out
    }
}

/// One-line summary of a tool call, with paths relative to the worktree `root`.
///
/// - Bash: the command
/// - Read/Write/Edit/MultiEdit: the file (NotebookEdit: the notebook)
/// - Grep: `pattern in path` (just the pattern without a path)
/// - Glob: the pattern
/// - WebFetch: the URL; WebSearch: the query
/// - Task/Agent: the description
/// - TodoWrite: "Updated the task list"
/// - AskUserQuestion: "Has a question for you"; ExitPlanMode: "Plan ready for review"
/// - anything else: compact JSON, at most 140 characters
pub fn summarize_tool(name: &str, input: &Value, root: &str) -> String {
    let rel = |key: &str| relative_to_root(str_field(input, key), root);
    let summary = match name {
        "Bash" => str_field(input, "command").to_owned(),
        "Read" | "Write" | "Edit" | "MultiEdit" => rel("file_path"),
        "NotebookEdit" => {
            if input.get("notebook_path").is_some() {
                rel("notebook_path")
            } else {
                rel("file_path")
            }
        }
        "Grep" => {
            let pattern = str_field(input, "pattern");
            match input
                .get("path")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
            {
                Some(path) => format!("{pattern} in {}", relative_to_root(path, root)),
                None => pattern.to_owned(),
            }
        }
        "Glob" => str_field(input, "pattern").to_owned(),
        "WebFetch" => str_field(input, "url").to_owned(),
        "WebSearch" => str_field(input, "query").to_owned(),
        "Task" | "Agent" => str_field(input, "description").to_owned(),
        "TodoWrite" => "Updated the task list".to_owned(),
        "AskUserQuestion" => "Has a question for you".to_owned(),
        "ExitPlanMode" => "Plan ready for review".to_owned(),
        _ => return compact_json(input),
    };
    one_line(&summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths() {
        assert_eq!(relative_to_root("/w/a/b.rs", "/w"), "a/b.rs");
        assert_eq!(relative_to_root("/w/a/b.rs", "/w/"), "a/b.rs");
        assert_eq!(relative_to_root("/w", "/w"), ".");
        assert_eq!(relative_to_root("/wx/a", "/w"), "/wx/a");
        assert_eq!(relative_to_root("rel/x", "/w"), "rel/x");
        assert_eq!(relative_to_root("/w/x", ""), "/w/x");
    }

    #[test]
    fn classification() {
        assert!(is_edit_tool("MultiEdit"));
        assert!(!is_edit_tool("Bash"));
        assert!(requires_tool_gate("Bash"));
        assert!(requires_tool_gate("Write"));
        assert!(requires_tool_gate("mcp__x__y"));
        assert!(!requires_tool_gate("Read"));
        assert!(!requires_tool_gate("Agent"));
        assert!(is_mcp_tool("mcp__github__create_issue"));
        assert!(is_web_tool("WebFetch"));
        assert_eq!(
            edit_target(&serde_json::json!({"notebook_path": "/a.ipynb"})),
            Some("/a.ipynb")
        );
        assert_eq!(
            edit_target(&serde_json::json!({"file_path": "/a"})),
            Some("/a")
        );
        assert_eq!(edit_target(&serde_json::json!({})), None);
    }
}
