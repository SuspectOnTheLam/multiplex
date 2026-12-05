//! Helpers for tests that build real repositories in temp dirs.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

/// A temp dir holding one or more repos; deleted on drop.
pub struct Sandbox {
    _dir: TempDir,
    pub root: PathBuf,
}

impl Sandbox {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("mx-git-test")
            .tempdir()
            .unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        Sandbox { _dir: dir, root }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// A fresh repo at `<root>/<name>` with branch `main` and no commits.
    pub fn empty_repo(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "-q", "-b", "main"]);
        configure(&path);
        path
    }

    /// A repo with one commit: README.md and a .gitignore.
    pub fn repo(&self, name: &str) -> PathBuf {
        let path = self.empty_repo(name);
        write(&path, "README.md", "hello\n");
        write(
            &path,
            ".gitignore",
            "*.log\nnode_modules/\n.env*\n!.env.example\nbuild/\n",
        );
        commit_all(&path, "init");
        path
    }

    /// A bare repo to use as `origin`.
    pub fn bare(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        git(
            &self.root,
            &["init", "-q", "--bare", "-b", "main", path.to_str().unwrap()],
        );
        path
    }
}

/// Local config that shields tests from the user's global config.
pub fn configure(repo: &Path) {
    for (k, v) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
        ("core.excludesFile", "/dev/null/none"),
        ("core.autocrlf", "false"),
        ("core.hooksPath", ".git/no-hooks"),
    ] {
        git(repo, &["config", k, v]);
    }
}

/// Run git; panic with stderr on failure. Returns trimmed stdout.
pub fn git(cwd: &Path, args: &[&str]) -> String {
    let out = git_raw(cwd, args);
    assert!(
        out.status.success(),
        "git {args:?} in {} failed: {}",
        cwd.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// Run git and return the raw output, whatever the exit code.
pub fn git_raw(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap()
}

pub fn write(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
}

pub fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, content).unwrap();
}

pub fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap()
}

pub fn exists(root: &Path, rel: &str) -> bool {
    fs::symlink_metadata(root.join(rel)).is_ok()
}

pub fn commit_all(repo: &Path, message: &str) -> String {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

pub fn head(repo: &Path) -> String {
    git(repo, &["rev-parse", "HEAD"])
}

/// Write an executable script.
pub fn script(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// The bytes and mtime of the real index, to prove it was not touched.
pub fn index_fingerprint(repo: &Path) -> (Vec<u8>, std::time::SystemTime) {
    let p = PathBuf::from(git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    ));
    let meta = fs::metadata(&p).unwrap();
    (fs::read(&p).unwrap(), meta.modified().unwrap())
}

/// `git status --porcelain` (untracked files listed individually).
pub fn status(repo: &Path) -> String {
    git(repo, &["status", "--porcelain", "--untracked-files=all"])
}
