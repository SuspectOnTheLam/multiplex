//! M2 git operations against real temp repos: status, commit (with hooks),
//! push (with lease and typed rejections), sync (rebase and merge, aborted
//! on conflicts), fetch and the file list.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use mx_git::{files, status, worktree};
use mx_proto::ErrorReason;
use mx_proto::local::{FileChange, GitOperation, SyncOutcome, SyncStrategy};

const T: Duration = Duration::from_secs(30);

/// origin (bare) ← main checkout `r` ← workspace worktree on `feature/x`.
fn setup(sb: &Sandbox) -> (PathBuf, PathBuf, PathBuf) {
    let origin = sb.bare("origin.git");
    let r = sb.repo("r");
    git(&r, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&r, &["push", "-q", "origin", "main"]);
    git(&r, &["fetch", "-q", "origin"]);
    let wt = sb.path("ws");
    worktree::add_worktree(&r, &wt, "feature/x", "HEAD").unwrap();
    worktree::exclude_scratch_dir(&wt).unwrap();
    (origin, r, wt)
}

/// A second clone of origin, to make commits "someone else" pushed.
fn other_clone(sb: &Sandbox, origin: &Path) -> PathBuf {
    let c = sb.path("other");
    git(
        &sb.root,
        &["clone", "-q", origin.to_str().unwrap(), c.to_str().unwrap()],
    );
    configure(&c);
    c
}

#[test]
fn status_counts_ahead_behind_and_commits() {
    let sb = Sandbox::new();
    let (origin, r, wt) = setup(&sb);
    let s = status::status(&wt, "main").unwrap();
    assert_eq!(s.branch.as_deref(), Some("feature/x"));
    assert_eq!(s.head, head(&wt));
    assert_eq!(s.target_ref, "origin/main");
    assert_eq!((s.ahead_of_target, s.behind_target), (0, 0));
    assert!(s.upstream.is_none());
    assert!(s.has_remote);
    assert!(s.commits.is_empty());
    assert_eq!(s.operation, None);

    write(&wt, "a.txt", "a\n");
    let c1 = commit_all(&wt, "Add a");
    write(&wt, "b.txt", "b\n");
    commit_all(&wt, "Add b");
    // Uncommitted: staged, unstaged, untracked, scratch ignored.
    write(&wt, "a.txt", "a2\n");
    git(&wt, &["add", "a.txt"]);
    write(&wt, "b.txt", "b2\n");
    write(&wt, "new.txt", "n\n");
    write(&wt, ".multiplex/todos.md", "x\n");
    // Target moves on origin.
    let other = other_clone(&sb, &origin);
    write(&other, "upstream.txt", "u\n");
    commit_all(&other, "Upstream change");
    git(&other, &["push", "-q", "origin", "main"]);
    git(&r, &["fetch", "-q", "origin"]);

    let s = status::status(&wt, "main").unwrap();
    assert_eq!((s.ahead_of_target, s.behind_target), (2, 1));
    let subjects: Vec<&str> = s.commits.iter().map(|c| c.subject.as_str()).collect();
    assert_eq!(subjects, vec!["Add b", "Add a"]);
    assert_eq!(s.commits[1].sha, c1);
    assert_eq!(s.commits[0].author, "Test");
    assert!(s.commits[0].ts > 1_600_000_000_000);
    let u = &s.uncommitted;
    assert_eq!(
        (u.staged, u.unstaged, u.untracked, u.conflicted),
        (1, 1, 1, 0)
    );
    assert!(u.files.iter().all(|f| !f.path.starts_with(".multiplex")));
    assert!(
        u.files
            .iter()
            .any(|f| f.path == "new.txt" && f.status == FileChange::Untracked)
    );
    // A target without a remote-tracking branch compares to itself.
    let s = status::status(&wt, "feature/x").unwrap();
    assert_eq!(s.target_ref, "feature/x");
    assert_eq!((s.ahead_of_target, s.behind_target), (0, 0));
}

#[test]
fn commit_stages_everything_and_reports_stats() {
    let sb = Sandbox::new();
    let (_o, _r, wt) = setup(&sb);
    let e = status::commit(&wt, "nothing", false).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::InvalidState);

    write(&wt, "README.md", "changed\nmore\n");
    write(&wt, "new.txt", "n\n");
    write(&wt, ".multiplex/todos.md", "scratch\n");
    let c = status::commit(&wt, "Do the thing\n\nBody.", false).unwrap();
    assert_eq!(c.commit, head(&wt));
    assert_eq!(c.summary, "Do the thing");
    assert_eq!(c.stats.files, 2);
    assert_eq!(c.stats.additions, 3);
    assert_eq!(c.stats.deletions, 1);
    let files = git(&wt, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(files, "README.md\nnew.txt");
    // Amend while unpushed: message changes, same parent.
    let parent = git(&wt, &["rev-parse", "HEAD^"]);
    let a = status::commit(&wt, "Reworded", true).unwrap();
    assert_eq!(a.summary, "Reworded");
    assert_eq!(git(&wt, &["rev-parse", "HEAD^"]), parent);
    // Once pushed, amending is refused.
    git(
        &wt,
        &["push", "-q", "-u", "origin", "HEAD:refs/heads/feature/x"],
    );
    write(&wt, "late.txt", "l\n");
    let e = status::commit(&wt, "Amend pushed", true).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::InvalidState);
    assert!(e.to_string().contains("pushed"), "{e}");
}

#[test]
fn commit_hook_failure_is_typed_with_output() {
    let sb = Sandbox::new();
    let (_o, r, wt) = setup(&sb);
    // Hooks live in the common dir; the test config points hooksPath away.
    git(&r, &["config", "--unset", "core.hooksPath"]);
    let hooks = PathBuf::from(git(
        &wt,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ))
    .join("hooks");
    script(
        &hooks.join("pre-commit"),
        "echo 'lint: 2 problems in a.ts' >&2\nexit 1",
    );
    write(&wt, "a.ts", "x\n");
    let e = status::commit(&wt, "Try", false).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::GitFailed);
    assert_eq!(e.kind(), Some("hook"));
    assert!(e.output().unwrap().contains("lint: 2 problems"), "{e:?}");
    assert_eq!(git(&wt, &["rev-list", "--count", "HEAD"]), "1");
}

#[test]
fn commit_refuses_during_a_merge() {
    let sb = Sandbox::new();
    let (_o, _r, wt) = setup(&sb);
    let gitdir = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"]));
    std::fs::write(gitdir.join("MERGE_HEAD"), head(&wt)).unwrap();
    write(&wt, "x.txt", "x\n");
    let e = status::commit(&wt, "x", false).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::GitBusy);
    let s = status::status(&wt, "main").unwrap();
    assert_eq!(s.operation, Some(GitOperation::Merge));
}

#[test]
fn push_counts_sets_upstream_and_types_rejections() {
    let sb = Sandbox::new();
    let (origin, _r, wt) = setup(&sb);
    write(&wt, "a.txt", "a\n");
    commit_all(&wt, "a");
    write(&wt, "b.txt", "b\n");
    commit_all(&wt, "b");
    let p = status::push(&wt, "feature/x", false, &[], T).unwrap();
    assert_eq!(p.upstream, "origin/feature/x");
    assert_eq!(p.pushed, 2);
    assert_eq!(
        git(&origin, &["rev-parse", "refs/heads/feature/x"]),
        head(&wt)
    );
    let s = status::status(&wt, "main").unwrap();
    assert_eq!(s.upstream.as_deref(), Some("origin/feature/x"));
    assert_eq!((s.ahead, s.behind), (0, 0));
    // Nothing new: pushed 0.
    assert_eq!(
        status::push(&wt, "feature/x", false, &[], T)
            .unwrap()
            .pushed,
        0
    );

    // Someone else pushes to the branch: a plain push is rejected...
    let other = other_clone(&sb, &origin);
    git(&other, &["checkout", "-q", "feature/x"]);
    write(&other, "theirs.txt", "t\n");
    commit_all(&other, "theirs");
    git(&other, &["push", "-q", "origin", "feature/x"]);
    write(&wt, "c.txt", "c\n");
    commit_all(&wt, "c");
    let e = status::push(&wt, "feature/x", false, &[], T).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::GitFailed);
    assert_eq!(e.kind(), Some("rejected"), "{e:?}");
    // ...and a lease based on stale info is refused too (never a blind force).
    let e = status::push(&wt, "feature/x", true, &[], T).unwrap_err();
    assert_eq!(e.kind(), Some("rejected"), "{e:?}");
    // After fetching, the lease holds and the push goes through.
    status::fetch_branches(&wt, "main", Some("feature/x"), &[], T).unwrap();
    let p = status::push(&wt, "feature/x", true, &[], T).unwrap();
    assert_eq!(p.pushed, 1);
    assert_eq!(
        git(&origin, &["rev-parse", "refs/heads/feature/x"]),
        head(&wt)
    );
}

#[test]
fn push_without_origin_or_reachable_remote() {
    let sb = Sandbox::new();
    let r = sb.repo("solo");
    let e = status::push(&r, "main", false, &[], T).unwrap_err();
    assert_eq!(
        (e.reason(), e.kind()),
        (ErrorReason::GitFailed, Some("noRemote"))
    );
    git(
        &r,
        &[
            "remote",
            "add",
            "origin",
            sb.path("missing.git").to_str().unwrap(),
        ],
    );
    let e = status::push(&r, "main", false, &[], T).unwrap_err();
    assert_eq!(e.kind(), Some("noRemote"), "{e:?}");
    assert!(
        !status::status(&sb.repo("other"), "main")
            .unwrap()
            .has_remote
    );
    // Option injection is refused before git runs.
    assert!(status::push(&r, "--upload-pack=x", false, &[], T).is_err());
    assert!(status::fetch_branches(&r, "-x", None, &[], T).is_err());
    assert!(status::sync(&r, "--exec=x", SyncStrategy::Rebase).is_err());
}

fn diverge(sb: &Sandbox, origin: &Path, r: &Path, wt: &Path, theirs: &str, ours: &str) {
    let other = other_clone(sb, origin);
    write(&other, "README.md", theirs);
    commit_all(&other, "theirs");
    git(&other, &["push", "-q", "origin", "main"]);
    git(r, &["fetch", "-q", "origin"]);
    write(wt, "README.md", ours);
    commit_all(wt, "ours");
}

#[test]
fn sync_rebase_and_merge_bring_in_the_target() {
    for strategy in [SyncStrategy::Rebase, SyncStrategy::Merge] {
        let sb = Sandbox::new();
        let (origin, r, wt) = setup(&sb);
        let s = status::sync(&wt, "origin/main", strategy).unwrap();
        assert_eq!(s.outcome, SyncOutcome::UpToDate);
        // Non-conflicting divergence, with uncommitted work (autostash).
        let other = other_clone(&sb, &origin);
        write(&other, "theirs.txt", "t\n");
        commit_all(&other, "theirs");
        git(&other, &["push", "-q", "origin", "main"]);
        git(&r, &["fetch", "-q", "origin"]);
        write(&wt, "ours.txt", "o\n");
        commit_all(&wt, "ours");
        write(&wt, "dirty.txt", "d\n");
        let s = status::sync(&wt, "origin/main", strategy).unwrap();
        assert_eq!(s.outcome, SyncOutcome::Updated, "{strategy:?}");
        assert_eq!(s.head, head(&wt));
        assert!(exists(&wt, "theirs.txt") && exists(&wt, "ours.txt"));
        assert_eq!(read(&wt, "dirty.txt"), "d\n", "autostash restored");
        let st = status::status(&wt, "main").unwrap();
        assert_eq!(st.behind_target, 0);
        assert_eq!(st.operation, None);
    }
}

#[test]
fn sync_conflicts_abort_and_leave_everything_as_it_was() {
    for strategy in [SyncStrategy::Rebase, SyncStrategy::Merge] {
        let sb = Sandbox::new();
        let (origin, r, wt) = setup(&sb);
        diverge(&sb, &origin, &r, &wt, "theirs\n", "ours\n");
        write(&wt, "dirty.txt", "d\n");
        let before = head(&wt);
        let s = status::sync(&wt, "origin/main", strategy).unwrap();
        assert_eq!(s.outcome, SyncOutcome::Conflicts, "{strategy:?}");
        assert_eq!(
            s.conflicted_files.as_deref(),
            Some(&["README.md".to_owned()][..])
        );
        assert_eq!(head(&wt), before);
        assert_eq!(s.head, before);
        assert_eq!(read(&wt, "README.md"), "ours\n");
        assert_eq!(read(&wt, "dirty.txt"), "d\n");
        assert_eq!(status::status(&wt, "main").unwrap().operation, None);
        assert_eq!(git(&wt, &["stash", "list"]), "", "no stash left behind");
    }
}

#[test]
fn sync_refuses_while_busy() {
    let sb = Sandbox::new();
    let (_o, _r, wt) = setup(&sb);
    let gitdir = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"]));
    std::fs::create_dir_all(gitdir.join("rebase-merge")).unwrap();
    let e = status::sync(&wt, "origin/main", SyncStrategy::Rebase).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::GitBusy);
}

#[test]
fn default_strategy_follows_pull_rebase() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    assert_eq!(status::default_strategy(&r).unwrap(), SyncStrategy::Merge);
    git(&r, &["config", "pull.rebase", "true"]);
    assert_eq!(status::default_strategy(&r).unwrap(), SyncStrategy::Rebase);
}

#[test]
fn fetch_skips_a_branch_origin_does_not_have() {
    let sb = Sandbox::new();
    let (origin, _r, wt) = setup(&sb);
    let other = other_clone(&sb, &origin);
    write(&other, "n.txt", "n\n");
    let c = commit_all(&other, "n");
    git(&other, &["push", "-q", "origin", "main"]);
    status::fetch_branches(&wt, "main", Some("feature/x"), &[], T).unwrap();
    assert_eq!(git(&wt, &["rev-parse", "origin/main"]), c);
    // An unreachable origin is a typed network/remote error.
    git(
        &wt,
        &["remote", "set-url", "origin", "https://127.0.0.1:9/x.git"],
    );
    let e = status::fetch_branches(&wt, "main", None, &[], T).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::GitFailed);
    assert!(e.kind().is_some(), "{e:?}");
}

#[test]
fn file_list_and_changed_paths() {
    let sb = Sandbox::new();
    let (_o, _r, wt) = setup(&sb);
    write(&wt, "src/AppModel.swift", "x\n");
    write(&wt, "docs/app-model.md", "y\n");
    commit_all(&wt, "files");
    write(&wt, "untracked.txt", "u\n");
    write(&wt, "debug.log", "ignored\n");
    write(&wt, ".multiplex/todos.md", "s\n");
    write(&wt, "dir with space/ünïcode.txt", "z\n");
    let list = files::list_files(&wt).unwrap();
    assert_eq!(
        list,
        vec![
            ".gitignore",
            "README.md",
            "dir with space/ünïcode.txt",
            "docs/app-model.md",
            "src/AppModel.swift",
            "untracked.txt"
        ]
    );
    let changed = files::changed_paths(&wt, "main").unwrap();
    let mut changed: Vec<_> = changed.into_iter().collect();
    changed.sort();
    assert_eq!(
        changed,
        vec![
            "dir with space/ünïcode.txt",
            "docs/app-model.md",
            "src/AppModel.swift",
            "untracked.txt"
        ]
    );
}
