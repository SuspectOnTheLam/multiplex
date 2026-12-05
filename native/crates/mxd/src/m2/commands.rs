//! `workspace.commands` without a live agent (protocols.md §2.5 M2): the
//! project's and user's `.claude/commands/**/*.md`, plus the agent's
//! built-ins that work in headless sessions.

use std::collections::BTreeMap;
use std::path::Path;

use mx_proto::local::{CommandScope, SlashCommandInfo};

/// Built-in commands that work in a headless session.
pub const HEADLESS_BUILTINS: &[(&str, &str, Option<&str>)] = &[
    (
        "compact",
        "Clear the conversation history but keep a summary in context",
        Some("[instructions]"),
    ),
    (
        "init",
        "Initialize a CLAUDE.md file with codebase documentation",
        None,
    ),
    ("review", "Review a pull request", Some("[pr]")),
    (
        "security-review",
        "Complete a security review of the pending changes on the current branch",
        None,
    ),
    (
        "pr-comments",
        "Get comments from a GitHub pull request",
        Some("[pr]"),
    ),
];

/// Longest description taken from a file's first line.
const MAX_DESCRIPTION: usize = 100;
/// Files read per folder at most (a runaway tree stays cheap).
const MAX_FILES: usize = 500;

/// `description` and `argument-hint` from YAML-ish front matter, else the
/// first non-empty line of the body as the description.
pub fn parse_command_file(text: &str) -> (String, Option<String>) {
    let mut description = None;
    let mut hint = None;
    let mut body = text;
    if let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
        && let Some(end) = rest.find("\n---")
    {
        for line in rest[..end].lines() {
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let v = v.trim().trim_matches('"').trim_matches('\'').trim();
            match k.trim() {
                "description" if !v.is_empty() => description = Some(v.to_owned()),
                "argument-hint" if !v.is_empty() => hint = Some(v.to_owned()),
                _ => {}
            }
        }
        body = rest[end + 4..].trim_start_matches(['-', '\r', '\n']);
    }
    let description = description.unwrap_or_else(|| {
        let first = body
            .lines()
            .map(|l| l.trim().trim_start_matches('#').trim())
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let mut d: String = first.chars().take(MAX_DESCRIPTION).collect();
        if first.chars().count() > MAX_DESCRIPTION {
            d.pop();
            d.push('…');
        }
        d
    });
    (description, hint)
}

/// Commands under `dir` (`a/b.md` → `a:b`), blocking.
pub fn scan_dir(dir: &Path, scope: CommandScope) -> Vec<SlashCommandInfo> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((d, prefix)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if out.len() >= MAX_FILES {
                return out;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push((e.path(), format!("{prefix}{name}:")));
            } else if let Some(stem) = name.strip_suffix(".md")
                && !stem.is_empty()
            {
                let text = std::fs::read_to_string(e.path()).unwrap_or_default();
                let (description, argument_hint) = parse_command_file(&text);
                out.push(SlashCommandInfo {
                    name: format!("{prefix}{stem}"),
                    description,
                    argument_hint,
                    scope,
                    aliases: None,
                });
            }
        }
    }
    out
}

/// The scan answer for a worktree: built-ins, then project commands, then
/// user commands (a project command hides a user one of the same name).
pub fn scan(worktree: &Path, home: &Path) -> Vec<SlashCommandInfo> {
    let mut by_name: BTreeMap<String, SlashCommandInfo> = BTreeMap::new();
    for c in scan_dir(&home.join(".claude/commands"), CommandScope::User) {
        by_name.insert(c.name.clone(), c);
    }
    for c in scan_dir(&worktree.join(".claude/commands"), CommandScope::Project) {
        by_name.insert(c.name.clone(), c);
    }
    let mut out: Vec<SlashCommandInfo> = HEADLESS_BUILTINS
        .iter()
        .map(|(name, description, hint)| SlashCommandInfo {
            name: (*name).to_owned(),
            description: (*description).to_owned(),
            argument_hint: hint.map(str::to_owned),
            scope: CommandScope::Builtin,
            aliases: None,
        })
        .collect();
    let builtins: Vec<String> = out.iter().map(|c| c.name.clone()).collect();
    let mut custom: Vec<SlashCommandInfo> = by_name
        .into_values()
        .filter(|c| !builtins.contains(&c.name))
        .collect();
    custom.sort_by(|a, b| {
        let rank = |s: CommandScope| if s == CommandScope::Project { 0 } else { 1 };
        rank(a.scope).cmp(&rank(b.scope)).then(a.name.cmp(&b.name))
    });
    out.extend(custom);
    out
}

/// Whether `text` is a slash command message (`/name` or `/name args`):
/// the name has no `/`, so a path like `/Users/me` is not one.
pub fn is_slash_command(text: &str) -> bool {
    let Some(rest) = text.trim_start().strip_prefix('/') else {
        return false;
    };
    let name: &str = rest.split(char::is_whitespace).next().unwrap_or("");
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_matter_and_first_line() {
        let (d, h) = parse_command_file(
            "---\ndescription: Run the frontend tests\nargument-hint: \"<suite>\"\n---\nRun $ARGUMENTS\n",
        );
        assert_eq!(d, "Run the frontend tests");
        assert_eq!(h.as_deref(), Some("<suite>"));
        let (d, h) = parse_command_file("\n# Deploy the app\n\nSteps...\n");
        assert_eq!((d.as_str(), h), ("Deploy the app", None));
        let (d, _) = parse_command_file(&"y".repeat(300));
        assert_eq!(d.chars().count(), 100);
    }

    #[test]
    fn scans_project_and_user_commands() {
        let wt = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let w = wt.path().join(".claude/commands");
        std::fs::create_dir_all(w.join("frontend")).unwrap();
        std::fs::write(w.join("frontend/test.md"), "Run frontend tests").unwrap();
        std::fs::write(w.join("deploy.md"), "---\ndescription: Deploy\n---\n").unwrap();
        std::fs::write(w.join("notes.txt"), "not a command").unwrap();
        let u = home.path().join(".claude/commands");
        std::fs::create_dir_all(&u).unwrap();
        std::fs::write(u.join("deploy.md"), "User deploy").unwrap();
        std::fs::write(u.join("mine.md"), "Mine").unwrap();
        let cmds = scan(wt.path(), home.path());
        let rows: Vec<(String, CommandScope)> =
            cmds.iter().map(|c| (c.name.clone(), c.scope)).collect();
        assert_eq!(rows[0], ("compact".into(), CommandScope::Builtin));
        assert_eq!(rows.len(), HEADLESS_BUILTINS.len() + 3);
        let custom = &rows[HEADLESS_BUILTINS.len()..];
        assert_eq!(
            custom,
            &[
                ("deploy".into(), CommandScope::Project),
                ("frontend:test".into(), CommandScope::Project),
                ("mine".into(), CommandScope::User),
            ]
        );
        assert_eq!(cmds[HEADLESS_BUILTINS.len()].description, "Deploy");
    }

    #[test]
    fn slash_detection() {
        assert!(is_slash_command("/compact"));
        assert!(is_slash_command("/review 12"));
        assert!(is_slash_command("/frontend:test unit"));
        assert!(!is_slash_command("/Users/me/file.txt explain"));
        assert!(!is_slash_command("hello /compact"));
        assert!(!is_slash_command("/"));
        assert!(!is_slash_command("/ space"));
    }
}
