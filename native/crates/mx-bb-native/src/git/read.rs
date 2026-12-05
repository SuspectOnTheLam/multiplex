//! In-process answers for read-only git commands, byte-identical to the git
//! CLI or not answered at all.
//!
//! [`read`] takes the argv bb would pass to `git` (without the `git` itself)
//! and returns the exact stdout and exit code the CLI would produce, or `None`
//! when it cannot be sure. `None` means "run the real git": every shape that
//! is not listed below, every repository state that is not plain (bare
//! repositories, sub-directories for path output, reftable or SHA-256
//! repositories, untrusted ownership, symbolic refs where git's own
//! resolution rules matter, ambiguous short names, more than one merge base,
//! missing objects, paths that are not UTF-8) and every failure the CLI would
//! report on stderr. The caller keeps the git CLI as the fallback, so a
//! `None` costs one `git` process, never a wrong answer.
//!
//! Supported argv shapes (the ones bb's `createGitQueries`, the `bb--git`
//! host entry and its commit cache run on hot paths):
//!
//! - `rev-parse` with any of `--is-inside-work-tree`, `--is-bare-repository`,
//!   `--git-dir`, `--absolute-git-dir`, `--git-common-dir`, `--show-toplevel`,
//!   `--git-path index`, run from the top of a work tree
//! - `rev-parse [--verify] HEAD`
//! - `rev-parse --verify [--end-of-options] <rev>^{commit}`, `<rev>` being
//!   `HEAD`, a full ref name or a full object id
//! - `symbolic-ref --quiet --short HEAD`, `symbolic-ref --quiet <full ref>`
//! - `for-each-ref [--count=N] --format=<f> <refs/heads|refs/remotes|refs/tags>`
//!   with `<f>` one of `%(refname)`, `%(refname:short)`,
//!   `%(refname:short)%09%(symref)`
//! - `show-ref --verify --quiet <full ref>`
//! - `merge-base <a> <b>` with `HEAD` or full object ids
//! - `hash-object -t tree --stdin` with empty input (the empty tree id)

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use gix::bstr::ByteSlice;

/// What the git CLI would have printed to stdout, and its exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOutput {
    pub stdout: String,
    pub exit_code: i32,
}

fn ok(stdout: String) -> Option<ReadOutput> {
    Some(ReadOutput {
        stdout,
        exit_code: 0,
    })
}

fn exit(exit_code: i32) -> Option<ReadOutput> {
    Some(ReadOutput {
        stdout: String::new(),
        exit_code,
    })
}

const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Answer `git <args>` run in `cwd` (with `input` on stdin), or `None`.
pub fn read(cwd: &Path, args: &[&str], input: Option<&str>) -> Option<ReadOutput> {
    let repo = open(cwd)?;
    match args {
        ["rev-parse", rest @ ..] => rev_parse(&repo, cwd, rest),
        ["symbolic-ref", "--quiet", "--short", "HEAD"] => symbolic_head_short(&repo),
        ["symbolic-ref", "--quiet", name] => symbolic_ref(&repo, name),
        ["for-each-ref", rest @ ..] => for_each_ref(&repo, rest),
        ["show-ref", "--verify", "--quiet", name] => show_ref_verify(&repo, name),
        ["merge-base", one, two] => merge_base(&repo, one, two),
        ["hash-object", "-t", "tree", "--stdin"] if input == Some("") => {
            ok(format!("{EMPTY_TREE_SHA1}\n"))
        }
        _ => None,
    }
}

fn open(cwd: &Path) -> Option<gix::Repository> {
    if !cwd.is_absolute() {
        return None;
    }
    let repo = gix::discover(cwd).ok()?;
    if repo.git_dir_trust() != gix::sec::Trust::Full {
        return None;
    }
    if repo.object_hash() != gix::hash::Kind::Sha1 {
        return None;
    }
    Some(repo)
}

fn utf8(path: &Path) -> Option<&str> {
    path.to_str()
}

fn canonical(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_full_hex(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_plain_ref_name(value: &str) -> bool {
    value.starts_with("refs/")
        && value.is_ascii()
        && gix::validate::reference::name(value.as_bytes().as_bstr()).is_ok()
}

struct Layout {
    top: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    plain: bool,
}

fn layout(repo: &gix::Repository, cwd: &Path) -> Option<Layout> {
    let top = canonical(repo.workdir()?)?;
    if canonical(cwd)? != top {
        return None;
    }
    let git_dir = canonical(repo.git_dir())?;
    let common_dir = canonical(repo.common_dir())?;
    let dot_git = top.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).ok()?;
    if meta.is_dir() {
        if git_dir != dot_git || common_dir != dot_git {
            return None;
        }
        return Some(Layout {
            top,
            git_dir,
            common_dir,
            plain: true,
        });
    }
    if !meta.is_file() {
        return None;
    }
    let declared = std::fs::read_to_string(&dot_git).ok()?;
    let declared = declared.strip_prefix("gitdir: ")?.trim_end_matches('\n');
    if Path::new(declared) != git_dir {
        return None;
    }
    if lexical(repo.common_dir()) != common_dir {
        return None;
    }
    Some(Layout {
        top,
        git_dir,
        common_dir,
        plain: false,
    })
}

fn rev_parse(repo: &gix::Repository, cwd: &Path, rest: &[&str]) -> Option<ReadOutput> {
    match rest {
        ["HEAD"] | ["--verify", "HEAD"] => {
            let id = repo.head_id().ok()?;
            ok(format!("{id}\n"))
        }
        ["--verify", "--end-of-options", spec] | ["--verify", spec] => {
            let rev = spec.strip_suffix("^{commit}")?;
            let id = resolve_rev(repo, rev)?;
            let commit = repo.find_object(id).ok()?.peel_to_commit().ok()?;
            ok(format!("{}\n", commit.id))
        }
        _ => rev_parse_layout(repo, cwd, rest),
    }
}

fn rev_parse_layout(repo: &gix::Repository, cwd: &Path, rest: &[&str]) -> Option<ReadOutput> {
    if rest.is_empty() || repo.is_bare() {
        return None;
    }
    let layout = layout(repo, cwd)?;
    let mut out = String::new();
    let mut index = 0;
    while index < rest.len() {
        let line = match rest[index] {
            "--is-inside-work-tree" => "true".to_string(),
            "--is-bare-repository" => "false".to_string(),
            "--git-dir" if layout.plain => ".git".to_string(),
            "--git-dir" | "--absolute-git-dir" => utf8(&layout.git_dir)?.to_string(),
            "--git-common-dir" if layout.plain => ".git".to_string(),
            "--git-common-dir" => utf8(&layout.common_dir)?.to_string(),
            "--show-toplevel" => utf8(&layout.top)?.to_string(),
            "--git-path" if rest.get(index + 1) == Some(&"index") => {
                index += 1;
                if layout.plain {
                    ".git/index".to_string()
                } else {
                    utf8(&layout.git_dir.join("index"))?.to_string()
                }
            }
            _ => return None,
        };
        out.push_str(&line);
        out.push('\n');
        index += 1;
    }
    ok(out)
}

fn resolve_rev(repo: &gix::Repository, rev: &str) -> Option<gix::ObjectId> {
    if rev == "HEAD" {
        return repo.head_id().ok().map(|id| id.detach());
    }
    if is_full_hex(rev) {
        let id = gix::ObjectId::from_hex(rev.as_bytes()).ok()?;
        return repo.has_object(id).then_some(id);
    }
    if !is_plain_ref_name(rev) {
        return None;
    }
    let mut reference = exact_reference(repo, rev)?;
    let id = reference.peel_to_id().ok()?.detach();
    Some(id)
}

fn exact_reference<'r>(repo: &'r gix::Repository, name: &str) -> Option<gix::Reference<'r>> {
    let found = repo.try_find_reference(name).ok()??;
    (found.name().as_bstr() == name.as_bytes().as_bstr()).then_some(found)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Existence {
    Yes,
    No,
    Unsure,
}

enum RefOracle<'r> {
    Lookup(&'r gix::Repository),
    Known {
        repo: &'r gix::Repository,
        symbolic_by_name: HashMap<String, bool>,
    },
}

impl RefOracle<'_> {
    fn repo(&self) -> &gix::Repository {
        match self {
            RefOracle::Lookup(repo) | RefOracle::Known { repo, .. } => repo,
        }
    }

    fn exists(&self, name: &str) -> Existence {
        if !name.starts_with("refs/") {
            let repo = self.repo();
            let at_root =
                repo.git_dir().join(name).exists() || repo.common_dir().join(name).exists();
            return if at_root || name == "HEAD" {
                Existence::Unsure
            } else {
                Existence::No
            };
        }
        if !is_plain_ref_name(name) {
            return Existence::Unsure;
        }
        let symbolic = match self {
            RefOracle::Known {
                symbolic_by_name, ..
            } => symbolic_by_name.get(name).copied(),
            RefOracle::Lookup(repo) => match repo.try_find_reference(name) {
                Ok(Some(found)) if found.name().as_bstr() == name.as_bytes().as_bstr() => {
                    Some(matches!(found.target(), gix::refs::TargetRef::Symbolic(_)))
                }
                Ok(_) => None,
                Err(_) => return Existence::Unsure,
            },
        };
        match symbolic {
            None => Existence::No,
            Some(false) => Existence::Yes,
            Some(true) => Existence::Unsure,
        }
    }
}

const REV_PARSE_RULES: [(&str, &str); 6] = [
    ("", ""),
    ("refs/", ""),
    ("refs/tags/", ""),
    ("refs/heads/", ""),
    ("refs/remotes/", ""),
    ("refs/remotes/", "/HEAD"),
];

fn shorten_with(refname: &str, strict: bool, oracle: &RefOracle<'_>) -> Option<String> {
    for i in (1..REV_PARSE_RULES.len()).rev() {
        let (prefix, suffix) = REV_PARSE_RULES[i];
        let Some(short) = refname
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
        else {
            continue;
        };
        if short.is_empty() {
            continue;
        }
        let rules_to_fail = if strict { REV_PARSE_RULES.len() } else { i };
        let mut ambiguous = false;
        for (j, (prefix, suffix)) in REV_PARSE_RULES.iter().enumerate().take(rules_to_fail) {
            if i == j {
                continue;
            }
            match oracle.exists(&format!("{prefix}{short}{suffix}")) {
                Existence::Yes => {
                    ambiguous = true;
                    break;
                }
                Existence::No => {}
                Existence::Unsure => return None,
            }
        }
        if !ambiguous {
            return Some(short.to_string());
        }
    }
    Some(refname.to_string())
}

/// git's `shorten_unambiguous_ref`, answered only when its strict and
/// non-strict forms agree (so `core.warnAmbiguousRefs` cannot matter).
fn shorten(refname: &str, oracle: &RefOracle<'_>) -> Option<String> {
    let strict = shorten_with(refname, true, oracle)?;
    let loose = shorten_with(refname, false, oracle)?;
    (strict == loose).then_some(strict)
}

fn symbolic_head_short(repo: &gix::Repository) -> Option<ReadOutput> {
    let head = repo.head().ok()?;
    if head.is_detached() {
        return exit(1);
    }
    let name = head.referent_name()?.as_bstr().to_str().ok()?.to_string();
    let short = shorten(&name, &RefOracle::Lookup(repo))?;
    ok(format!("{short}\n"))
}

fn symbolic_ref(repo: &gix::Repository, name: &str) -> Option<ReadOutput> {
    if !is_plain_ref_name(name) {
        return None;
    }
    match repo.try_find_reference(name).ok()? {
        None => exit(1),
        Some(found) if found.name().as_bstr() != name.as_bytes().as_bstr() => None,
        Some(found) => match found.target() {
            gix::refs::TargetRef::Symbolic(target) => {
                ok(format!("{}\n", target.as_bstr().to_str().ok()?))
            }
            gix::refs::TargetRef::Object(_) => exit(1),
        },
    }
}

fn show_ref_verify(repo: &gix::Repository, name: &str) -> Option<ReadOutput> {
    if !is_plain_ref_name(name) {
        return None;
    }
    match repo.try_find_reference(name).ok()? {
        None => exit(1),
        Some(found) if found.name().as_bstr() != name.as_bytes().as_bstr() => None,
        Some(found) => match found.target() {
            gix::refs::TargetRef::Object(id) if repo.has_object(id) => exit(0),
            _ => None,
        },
    }
}

#[derive(Clone, Copy)]
enum RefFormat {
    Name,
    Short,
    ShortSymref,
    NameObjectSymrefNul,
}

struct ListedRef {
    name: String,
    object: String,
    symref: Option<String>,
}

/// git's `match_name_as_path` for a literal pattern: the ref itself or
/// anything below it.
fn matches_pattern(name: &str, pattern: &str) -> bool {
    name.strip_prefix(pattern)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || pattern.ends_with('/'))
}

fn is_literal_pattern(pattern: &str) -> bool {
    let name = pattern.trim_end_matches('/');
    name.starts_with("refs/") && !pattern.contains(['*', '?', '[', '\\']) && is_plain_ref_name(name)
}

fn for_each_ref(repo: &gix::Repository, rest: &[&str]) -> Option<ReadOutput> {
    let mut count: Option<usize> = None;
    let mut format: Option<RefFormat> = None;
    let mut patterns: Vec<&str> = Vec::new();
    for arg in rest {
        if let Some(value) = arg.strip_prefix("--count=") {
            count = Some(value.parse().ok()?);
        } else if let Some(value) = arg.strip_prefix("--format=") {
            format = Some(match value {
                "%(refname)" => RefFormat::Name,
                "%(refname:short)" => RefFormat::Short,
                "%(refname:short)%09%(symref)" => RefFormat::ShortSymref,
                "%(refname)%00%(objectname)%00%(symref)" => RefFormat::NameObjectSymrefNul,
                _ => return None,
            });
        } else if arg.starts_with('-') {
            return None;
        } else {
            patterns.push(arg);
        }
    }
    let format = format?;
    if patterns.is_empty() || !patterns.iter().all(|pattern| is_literal_pattern(pattern)) {
        return None;
    }

    let mut symbolic_by_name = HashMap::new();
    let mut listed = Vec::new();
    let platform = repo.references().ok()?;
    for reference in platform.all().ok()? {
        let reference = reference.ok()?;
        let name = reference.name().as_bstr().to_str().ok()?.to_string();
        let symbolic = matches!(reference.target(), gix::refs::TargetRef::Symbolic(_));
        symbolic_by_name.insert(name.clone(), symbolic);
        if !patterns
            .iter()
            .any(|pattern| matches_pattern(&name, pattern))
        {
            continue;
        }
        if !is_plain_ref_name(&name) {
            return None;
        }
        let (object, symref) = match reference.target() {
            gix::refs::TargetRef::Object(id) => {
                if !repo.has_object(id) {
                    return None;
                }
                (id.to_string(), None)
            }
            gix::refs::TargetRef::Symbolic(target) => {
                let target = target.as_bstr().to_str().ok()?.to_string();
                let resolved = exact_reference(repo, &target)?;
                let id = match resolved.target() {
                    gix::refs::TargetRef::Object(id) if repo.has_object(id) => id.to_string(),
                    _ => return None,
                };
                (id, Some(target))
            }
        };
        listed.push(ListedRef {
            name,
            object,
            symref,
        });
    }
    listed.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    if let Some(count) = count {
        listed.truncate(count);
    }
    let oracle = RefOracle::Known {
        repo,
        symbolic_by_name,
    };
    let mut out = String::new();
    for entry in &listed {
        let symref = entry.symref.as_deref().unwrap_or("");
        match format {
            RefFormat::Name => out.push_str(&entry.name),
            RefFormat::Short => out.push_str(&shorten(&entry.name, &oracle)?),
            RefFormat::ShortSymref => {
                out.push_str(&shorten(&entry.name, &oracle)?);
                out.push('\t');
                out.push_str(symref);
            }
            RefFormat::NameObjectSymrefNul => {
                out.push_str(&entry.name);
                out.push('\0');
                out.push_str(&entry.object);
                out.push('\0');
                out.push_str(symref);
            }
        }
        out.push('\n');
    }
    ok(out)
}

fn commit_id(repo: &gix::Repository, rev: &str) -> Option<gix::ObjectId> {
    let id = if rev == "HEAD" {
        repo.head_id().ok()?.detach()
    } else if is_full_hex(rev) {
        gix::ObjectId::from_hex(rev.as_bytes()).ok()?
    } else {
        return None;
    };
    let object = repo.try_find_object(id).ok()??;
    (object.kind == gix::object::Kind::Commit).then_some(id)
}

fn merge_base(repo: &gix::Repository, one: &str, two: &str) -> Option<ReadOutput> {
    let one = commit_id(repo, one)?;
    let two = commit_id(repo, two)?;
    let bases = repo.merge_bases_many(one, &[two]).ok()?;
    match bases.as_slice() {
        [base] => ok(format!("{base}\n")),
        _ => None,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    fn git_cmd(dir: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .env("LANGUAGE", "C");
        command
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = git_cmd(dir).args(args).output().expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn cli(dir: &Path, args: &[&str], input: Option<&str>) -> ReadOutput {
        use std::io::Write;
        let mut child = git_cmd(dir)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("git");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.unwrap_or("").as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        ReadOutput {
            stdout: String::from_utf8(out.stdout).unwrap(),
            exit_code: out.status.code().unwrap_or(-1),
        }
    }

    fn commit(dir: &Path, file: &str, content: &str, message: &str) {
        std::fs::write(dir.join(file), content).unwrap();
        git(dir, &["add", file]);
        git(dir, &["commit", "-q", "-m", message]);
    }

    /// Every argv shape bb runs on hot paths, plus near misses that must fall
    /// back. Returns how many the native side answered.
    fn assert_parity(dir: &Path, extra: &[Vec<String>]) -> usize {
        let mut argvs: Vec<Vec<String>> = [
            vec![
                "rev-parse",
                "--is-inside-work-tree",
                "--is-bare-repository",
                "--git-dir",
                "--absolute-git-dir",
                "--git-common-dir",
            ],
            vec!["rev-parse", "--absolute-git-dir"],
            vec!["rev-parse", "--git-common-dir"],
            vec!["rev-parse", "--git-dir"],
            vec!["rev-parse", "--show-toplevel"],
            vec!["rev-parse", "--git-path", "index"],
            vec!["rev-parse", "HEAD"],
            vec!["rev-parse", "--verify", "HEAD"],
            vec!["rev-parse", "--verify", "--end-of-options", "HEAD^{commit}"],
            vec![
                "rev-parse",
                "--verify",
                "--end-of-options",
                "refs/heads/main^{commit}",
            ],
            vec![
                "rev-parse",
                "--verify",
                "--end-of-options",
                "refs/remotes/origin/main^{commit}",
            ],
            vec![
                "rev-parse",
                "--verify",
                "--end-of-options",
                "refs/tags/v1^{commit}",
            ],
            vec![
                "rev-parse",
                "--verify",
                "--end-of-options",
                "refs/heads/missing^{commit}",
            ],
            vec!["rev-parse", "--verify", "main^{commit}"],
            vec!["symbolic-ref", "--quiet", "--short", "HEAD"],
            vec!["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
            vec!["symbolic-ref", "--quiet", "refs/remotes/upstream/HEAD"],
            vec!["symbolic-ref", "--quiet", "refs/heads/main"],
            vec!["for-each-ref", "--format=%(refname:short)", "refs/heads"],
            vec![
                "for-each-ref",
                "--count=1",
                "--format=%(refname:short)",
                "refs/heads",
            ],
            vec![
                "for-each-ref",
                "--format=%(refname:short)%09%(symref)",
                "refs/remotes",
            ],
            vec!["for-each-ref", "--format=%(refname)", "refs/tags"],
            vec!["for-each-ref", "--format=%(refname:short)", "refs/tags"],
            vec![
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(symref)",
                "refs/heads/main",
                "refs/remotes/main",
                "refs/remotes/origin/main",
            ],
            vec![
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(symref)",
                "refs/heads/feature",
                "refs/remotes/origin/HEAD",
                "refs/tags/v1",
                "refs/heads/topic",
            ],
            vec![
                "for-each-ref",
                "--format=%(refname)",
                "refs/heads/",
                "refs/remotes/origin",
            ],
            vec!["for-each-ref", "--format=%(refname)", "refs/heads/top*"],
            vec!["show-ref", "--verify", "--quiet", "refs/heads/main"],
            vec![
                "show-ref",
                "--verify",
                "--quiet",
                "refs/remotes/origin/main",
            ],
            vec!["show-ref", "--verify", "--quiet", "refs/heads/nope"],
            vec![
                "show-ref",
                "--verify",
                "--quiet",
                "refs/remotes/origin/HEAD",
            ],
        ]
        .iter()
        .map(|argv| argv.iter().map(|s| s.to_string()).collect())
        .collect();
        argvs.extend(extra.iter().cloned());
        let mut answered = 0;
        for argv in &argvs {
            let args: Vec<&str> = argv.iter().map(String::as_str).collect();
            let input = (args.first() == Some(&"hash-object")).then_some("");
            if let Some(native) = read(dir, &args, input) {
                answered += 1;
                let expected = cli(dir, &args, input);
                assert_eq!(native, expected, "git {args:?} in {}", dir.display());
            }
        }
        answered
    }

    fn strings(argv: &[&str]) -> Vec<String> {
        argv.iter().map(|s| s.to_string()).collect()
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    /// A repository with branches, a remote with a symbolic HEAD, an
    /// annotated tag, a tag that shadows a branch, packed and loose refs,
    /// a criss-cross merge, renames, a binary file, untracked and ignored
    /// files, a submodule and a linked worktree.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit(&repo, "a.txt", "a\n", "one");
        commit(&repo, "b.txt", "b\n", "two");
        git(&repo, &["tag", "-a", "v1", "-m", "v1"]);
        git(&repo, &["branch", "feature"]);
        git(&repo, &["branch", "topic/x"]);
        git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&repo, &["update-ref", "refs/remotes/origin/dev", "HEAD~1"]);
        git(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git(&repo, &["pack-refs", "--all"]);
        git(&repo, &["branch", "loose-after-pack"]);
        git(&repo, &["tag", "feature"]);
        std::fs::write(repo.join("bin.dat"), [0u8, 1, 2, 3, 0, 255]).unwrap();
        git(&repo, &["add", "bin.dat"]);
        git(&repo, &["mv", "a.txt", "renamed.txt"]);
        git(&repo, &["commit", "-q", "-m", "three"]);
        std::fs::write(repo.join(".gitignore"), "ignored.log\n").unwrap();
        std::fs::write(repo.join("ignored.log"), "x\n").unwrap();
        std::fs::write(repo.join("untracked.txt"), "u\n").unwrap();
        std::fs::write(repo.join("b.txt"), "b changed\n").unwrap();
        Fixture { _dir: dir, root }
    }

    #[test]
    fn plain_repository_matches_the_cli() {
        let fx = fixture();
        let repo = fx.root.join("repo");
        let head = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        let feature = git(&repo, &["rev-parse", "feature"]).trim().to_string();
        let extra = vec![
            strings(&["merge-base", &head, &feature]),
            strings(&["merge-base", "HEAD", &feature]),
            strings(&["hash-object", "-t", "tree", "--stdin"]),
        ];
        let answered = assert_parity(&repo, &extra);
        let must = [
            vec![
                "rev-parse",
                "--is-inside-work-tree",
                "--is-bare-repository",
                "--git-dir",
                "--absolute-git-dir",
                "--git-common-dir",
            ],
            vec!["rev-parse", "--git-path", "index"],
            vec!["rev-parse", "--verify", "HEAD"],
            vec![
                "rev-parse",
                "--verify",
                "--end-of-options",
                "refs/tags/v1^{commit}",
            ],
            vec!["symbolic-ref", "--quiet", "--short", "HEAD"],
            vec!["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
            vec![
                "for-each-ref",
                "--format=%(refname:short)%09%(symref)",
                "refs/remotes",
            ],
            vec!["show-ref", "--verify", "--quiet", "refs/heads/nope"],
        ];
        for argv in must {
            assert!(
                read(&repo, &argv, None).is_some(),
                "expected a native answer for {argv:?}"
            );
        }
        assert!(read(&repo, &["merge-base", &head, &feature], None).is_some());
        assert!(read(&repo, &["hash-object", "-t", "tree", "--stdin"], Some("")).is_some());
        assert!(answered >= 20, "answered {answered}");
        // `feature` is both a branch and a tag: git prints `heads/feature`.
        assert_eq!(
            read(
                &repo,
                &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
                None
            )
            .unwrap()
            .stdout,
            git(
                &repo,
                &["for-each-ref", "--format=%(refname:short)", "refs/heads"]
            )
        );
        assert!(
            git(
                &repo,
                &["for-each-ref", "--format=%(refname:short)", "refs/heads"]
            )
            .contains("heads/feature")
        );
        // Unsupported shapes fall back.
        assert!(read(&repo, &["status", "--porcelain=v2"], None).is_none());
        assert!(read(&repo, &["rev-parse", "--verify", "main^{commit}"], None).is_none());
        assert!(read(&repo, &["hash-object", "-t", "tree", "--stdin"], Some("x")).is_none());
    }

    #[test]
    fn subdirectory_detached_and_unborn_match_the_cli() {
        let fx = fixture();
        let repo = fx.root.join("repo");
        let sub = repo.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        assert_parity(&sub, &[]);
        assert!(read(&sub, &["rev-parse", "--git-dir"], None).is_none());
        git(&repo, &["checkout", "-q", "--detach", "HEAD~1"]);
        assert_parity(&repo, &[]);
        assert_eq!(
            read(&repo, &["symbolic-ref", "--quiet", "--short", "HEAD"], None),
            Some(ReadOutput {
                stdout: String::new(),
                exit_code: 1
            })
        );
        let unborn = fx.root.join("unborn");
        std::fs::create_dir_all(&unborn).unwrap();
        git(&unborn, &["init", "-q", "-b", "trunk"]);
        assert_parity(
            &unborn,
            &[strings(&["hash-object", "-t", "tree", "--stdin"])],
        );
        assert!(read(&unborn, &["rev-parse", "--verify", "HEAD"], None).is_none());
    }

    #[test]
    fn linked_worktree_separate_git_dir_and_submodule_match_the_cli() {
        let fx = fixture();
        let repo = fx.root.join("repo");
        let worktree = fx.root.join("wt");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt-branch",
                worktree.to_str().unwrap(),
            ],
        );
        assert!(assert_parity(&worktree, &[]) >= 15);
        assert!(read(&worktree, &["rev-parse", "--git-path", "index"], None).is_some());

        let separate = fx.root.join("sep");
        git(
            &fx.root,
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                fx.root.join("sep.git").to_str().unwrap(),
                separate.to_str().unwrap(),
            ],
        );
        commit(&separate, "s.txt", "s\n", "s");
        assert_parity(&separate, &[]);

        let parent = fx.root.join("parent");
        std::fs::create_dir_all(&parent).unwrap();
        git(&parent, &["init", "-q", "-b", "main"]);
        commit(&parent, "p.txt", "p\n", "p");
        git(
            &parent,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                repo.to_str().unwrap(),
                "child",
            ],
        );
        assert_parity(&parent, &[]);
        assert_parity(&parent.join("child"), &[]);
    }

    #[test]
    fn criss_cross_merge_bases_fall_back() {
        let fx = fixture();
        let repo = fx.root.join("repo");
        git(&repo, &["checkout", "-q", "-b", "left", "main"]);
        commit(&repo, "l.txt", "l\n", "l");
        git(&repo, &["checkout", "-q", "-b", "right", "main"]);
        commit(&repo, "r.txt", "r\n", "r");
        git(&repo, &["checkout", "-q", "left"]);
        git(&repo, &["merge", "-q", "--no-edit", "right"]);
        git(&repo, &["checkout", "-q", "right"]);
        git(&repo, &["merge", "-q", "--no-edit", "left~1"]);
        let left = git(&repo, &["rev-parse", "left"]).trim().to_string();
        let right = git(&repo, &["rev-parse", "right"]).trim().to_string();
        let all = git(&repo, &["merge-base", "--all", &left, &right]);
        assert_eq!(all.lines().count(), 2);
        assert!(read(&repo, &["merge-base", &left, &right], None).is_none());
        let main = git(&repo, &["rev-parse", "main"]).trim().to_string();
        assert_parity(&repo, &[strings(&["merge-base", &main, &left])]);
        assert!(read(&repo, &["merge-base", &main, &left], None).is_some());
    }
}
