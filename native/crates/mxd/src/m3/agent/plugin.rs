//! The bundled Multiplex plugin (skills) and the system-prompt paragraph
//! (m3-parity §7.6 skills-support, prompt-injection).
//!
//! The plugin's files live in `apps/macos/Resources/MultiplexPlugin/` and
//! are compiled into the daemon. Each session gets a copy written to
//! `<data dir>/agent-plugin/<variant>/`: `full`, or `core` without the
//! artifacts skill when `Settings.artifactsEnabled` is off.

use std::path::{Path, PathBuf};

const PLUGIN_JSON: &str =
    include_str!("../../../../../apps/macos/Resources/MultiplexPlugin/.claude-plugin/plugin.json");
const SKILL: &str =
    include_str!("../../../../../apps/macos/Resources/MultiplexPlugin/skills/multiplex/SKILL.md");
const ARTIFACTS_SKILL: &str = include_str!(
    "../../../../../apps/macos/Resources/MultiplexPlugin/skills/multiplex-artifacts/SKILL.md"
);

/// The plugin's files for a variant: (relative path, contents).
pub fn files(artifacts: bool) -> Vec<(&'static str, &'static str)> {
    let mut f = vec![
        (".claude-plugin/plugin.json", PLUGIN_JSON),
        ("skills/multiplex/SKILL.md", SKILL),
    ];
    if artifacts {
        f.push(("skills/multiplex-artifacts/SKILL.md", ARTIFACTS_SKILL));
    }
    f
}

/// Writes the variant under `root` (only what changed) and returns its
/// folder. A stale artifacts skill in the `core` folder is removed.
pub fn materialize(root: &Path, artifacts: bool) -> std::io::Result<PathBuf> {
    let dir = root.join(if artifacts { "full" } else { "core" });
    for (rel, body) in files(artifacts) {
        let p = dir.join(rel);
        if std::fs::read_to_string(&p).ok().as_deref() == Some(body) {
            continue;
        }
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // A unique temp file, so sessions starting at once don't race.
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        let tmp = p.with_file_name(format!(
            ".{name}.{}.{}.tmp",
            std::process::id(),
            crate::new_id()
        ));
        let written = std::fs::write(&tmp, body).and_then(|_| std::fs::rename(&tmp, &p));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            // Another session may have written the same file meanwhile.
            if std::fs::read_to_string(&p).ok().as_deref() != Some(body) {
                return Err(e);
            }
        }
    }
    if !artifacts {
        let _ = std::fs::remove_dir_all(dir.join("skills/multiplex-artifacts"));
    }
    Ok(dir)
}

/// What the agent is told about Multiplex, appended to the system prompt.
pub fn prompt_append(artifacts: bool, workspace_tools: bool) -> String {
    let mut s = String::from(
        "You are working inside Multiplex, a Mac app that runs several coding agents in parallel, each in its own git worktree (a workspace) on its own branch. \
Multiplex gives you tools on its `multiplex` MCP server: GetWorkspaceDiff to review your branch's changes, DiffComment to leave review comments on specific lines (use it instead of listing review findings in chat), GetTerminalOutput to read the run script, setup script and terminals, NotifyUser to tell the user when a long task is done or you need them, plus SetTargetBranch and LinkPullRequest. \
Keep scratch files in the worktree's `.multiplex/` folder, which is never committed: plans go in `.multiplex/plans/`, the user's attachments arrive in `.multiplex/attachments/`, and `.multiplex/tmp/` is for throwaway output. \
Use the port in $MULTIPLEX_PORT (and the nine after it) for dev servers. The `multiplex` skill has the details.",
    );
    if artifacts {
        s.push_str(
            "\n\nWhen you make something for the user to look at rather than to commit (a report, an HTML page, a diagram), save it in `.multiplex/artifacts/` and put a tag like <artifact path=\".multiplex/artifacts/report.html\"/> on its own line in your reply; Multiplex displays it there. The `multiplex-artifacts` skill explains how.",
        );
    }
    if workspace_tools {
        s.push_str(
            "\n\nThe user also lets you manage Multiplex itself: workspaces (ListWorkspaces, GetWorkspaces, CreateWorkspace, ArchiveWorkspaces, RenameWorkspace, SetWorkspaceStatus, MoveWorkspaceToSection), other chats (WhoAmI, ListSessions, GetSessions, CreateSession, SendSessionMessage, WaitForSessions, ListSessionMessages, CancelSessions, RenameSessions, ArchiveSessions, ListModels), sidebar sections, repositories and projects, pull request links, artifacts and the organization's artifact templates. To run work in parallel chats, start each with CreateSession, wait with WaitForSessions, then read the answers with ListSessionMessages. Use these tools only when the user asks for that kind of help.",
        );
    }
    s
}

/// The system-prompt append of a Codex chat (M4, protocols §6.4.5): Codex
/// has neither the `multiplex` server nor skills, so this names no tools,
/// only the worktree, `.multiplex/` and port guidance and artifact tags.
pub fn codex_prompt_append(artifacts: bool) -> String {
    let mut s = String::from(
        "You are working inside Multiplex, a Mac app that runs several coding agents in parallel, each in its own git worktree (a workspace) on its own branch. Stay inside this worktree. \
Keep scratch files in the worktree's `.multiplex/` folder, which is never committed: plans go in `.multiplex/plans/`, the user's attachments arrive in `.multiplex/attachments/`, and `.multiplex/tmp/` is for throwaway output. \
Use the port in $MULTIPLEX_PORT (and the nine after it) for dev servers.",
    );
    if artifacts {
        s.push_str(
            "\n\nWhen you make something for the user to look at rather than to commit (a report, an HTML page, a diagram), save it in `.multiplex/artifacts/` and put a tag like <artifact path=\".multiplex/artifacts/report.html\"/> on its own line in your reply; Multiplex displays it there.",
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants() {
        let root = tempfile::tempdir().unwrap();
        let full = materialize(root.path(), true).unwrap();
        assert!(full.join(".claude-plugin/plugin.json").is_file());
        assert!(full.join("skills/multiplex/SKILL.md").is_file());
        assert!(full.join("skills/multiplex-artifacts/SKILL.md").is_file());
        let core = materialize(root.path(), false).unwrap();
        assert_ne!(core, full);
        assert!(core.join("skills/multiplex/SKILL.md").is_file());
        assert!(!core.join("skills/multiplex-artifacts").exists());
        // Idempotent.
        assert_eq!(materialize(root.path(), true).unwrap(), full);
        let manifest: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(full.join(".claude-plugin/plugin.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["name"], "multiplex");
        assert!(SKILL.starts_with("---\nname: multiplex\n"));
        assert!(SKILL.contains("DiffComment"));
        assert!(SKILL.contains("MULTIPLEX_PORT"));
        assert!(ARTIFACTS_SKILL.contains("<artifact path="));
    }

    #[test]
    fn codex_guidance_names_no_tools() {
        for artifacts in [false, true] {
            let s = codex_prompt_append(artifacts);
            assert!(s.contains("MULTIPLEX_PORT"));
            assert!(s.contains(".multiplex/"));
            assert!(!s.contains("MCP"), "{s}");
            assert!(!s.contains("GetWorkspaceDiff"), "{s}");
            assert!(!s.contains("skill"), "{s}");
            assert_eq!(s.contains("<artifact path="), artifacts);
        }
    }

    #[test]
    fn concurrent_writers_all_succeed() {
        let root = tempfile::tempdir().unwrap();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let r = root.path().to_path_buf();
                std::thread::spawn(move || materialize(&r, true))
            })
            .collect();
        for h in handles {
            assert!(h.join().unwrap().is_ok());
        }
        let dir = root.path().join("full/skills/multiplex");
        assert_eq!(
            std::fs::read_to_string(dir.join("SKILL.md")).unwrap(),
            SKILL
        );
        // No temp files left behind.
        assert!(
            std::fs::read_dir(&dir).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
    }

    #[test]
    fn prompt_mentions_what_is_enabled() {
        let p = prompt_append(false, false);
        assert!(p.contains("NotifyUser") && p.contains(".multiplex/"));
        assert!(!p.contains("<artifact"));
        assert!(!p.contains("CreateWorkspace"));
        let p = prompt_append(true, true);
        assert!(p.contains("<artifact path="));
        assert!(p.contains("CreateWorkspace"));
    }
}
