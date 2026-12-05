//! `agent.outputStyles`: Claude Code's built-in output styles plus the
//! user's (`~/.claude/output-styles/*.md`) and a repo's
//! (`.claude/output-styles/*.md`). The name comes from the front matter,
//! else the file name.

use std::path::Path;

use mx_proto::m3::agent::{OutputStyle, OutputStyleSource};

pub const BUILTIN: &[(&str, &str)] = &[
    ("default", "Claude Code's standard responses"),
    (
        "Explanatory",
        "Explains its choices and the codebase as it works",
    ),
    (
        "Learning",
        "Works with you and leaves small parts for you to write",
    ),
];

/// `name:` and `description:` of a Markdown file's front matter.
fn front_matter(raw: &str) -> (Option<String>, Option<String>) {
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let (mut name, mut desc) = (None, None);
    for line in lines {
        let line = line.trim();
        if line == "---" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim().trim_matches('"').trim_matches('\'').to_owned();
            if v.is_empty() {
                continue;
            }
            match k.trim() {
                "name" => name = Some(v),
                "description" => desc = Some(v),
                _ => {}
            }
        }
    }
    (name, desc)
}

fn scan_dir(dir: &Path, source: OutputStyleSource, out: &mut Vec<OutputStyle>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    files.sort();
    for f in files {
        let raw = std::fs::read_to_string(&f).unwrap_or_default();
        let (name, description) = front_matter(&raw);
        let name = name.unwrap_or_else(|| {
            f.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        if name.is_empty() || out.iter().any(|s| s.name == name) {
            continue;
        }
        out.push(OutputStyle {
            name,
            description,
            source,
        });
    }
}

/// Built-ins, then the repo's, then the user's (a project style shadows a
/// user style of the same name).
pub fn list(home: &Path, repo: Option<&Path>) -> Vec<OutputStyle> {
    let mut out: Vec<OutputStyle> = BUILTIN
        .iter()
        .map(|(n, d)| OutputStyle {
            name: (*n).to_owned(),
            description: Some((*d).to_owned()),
            source: OutputStyleSource::Builtin,
        })
        .collect();
    if let Some(r) = repo {
        scan_dir(
            &r.join(".claude/output-styles"),
            OutputStyleSource::Project,
            &mut out,
        );
    }
    scan_dir(
        &home.join(".claude/output-styles"),
        OutputStyleSource::User,
        &mut out,
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_builtin_user_and_project() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let ud = home.path().join(".claude/output-styles");
        std::fs::create_dir_all(&ud).unwrap();
        std::fs::write(
            ud.join("terse.md"),
            "---\nname: Terse\ndescription: \"Short answers\"\n---\nBe brief.",
        )
        .unwrap();
        std::fs::write(ud.join("plain.md"), "No front matter").unwrap();
        std::fs::write(ud.join("notes.txt"), "ignored").unwrap();
        let pd = repo.path().join(".claude/output-styles");
        std::fs::create_dir_all(&pd).unwrap();
        std::fs::write(pd.join("team.md"), "---\nname: Team\n---\n").unwrap();
        std::fs::write(pd.join("terse.md"), "---\nname: Terse\n---\n").unwrap();

        let s = list(home.path(), Some(repo.path()));
        let names: Vec<_> = s.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "default",
                "Explanatory",
                "Learning",
                "Team",
                "Terse",
                "plain"
            ]
        );
        let terse = s.iter().find(|s| s.name == "Terse").unwrap();
        assert_eq!(terse.source, OutputStyleSource::Project);
        let plain = s.iter().find(|s| s.name == "plain").unwrap();
        assert_eq!(plain.source, OutputStyleSource::User);
        assert_eq!(list(home.path(), None).len(), 5);
    }
}
