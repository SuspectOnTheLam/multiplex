mod common;

use std::fs;

use common::*;
use mx_git::{Error, checkpoint, worktree};
use mx_proto::{DiffFileStatus, DiffStats, ErrorReason};

/// A repo with tracked files, an ignored file and a staged change.
fn project(sb: &Sandbox) -> std::path::PathBuf {
    let r = sb.repo("r");
    write(&r, "src/a.txt", "a1\n");
    write(&r, "src/b.txt", "b1\n");
    write(&r, "my file.txt", "spaces\n");
    commit_all(&r, "files");
    r
}

#[test]
fn save_touches_nothing() {
    let sb = Sandbox::new();
    let r = project(&sb);
    write(&r, "src/a.txt", "a2 staged\n");
    git(&r, &["add", "src/a.txt"]);
    write(&r, "src/a.txt", "a3 unstaged\n");
    write(&r, "new.txt", "untracked\n");
    write(&r, "debug.log", "ignored\n");
    fs::remove_file(r.join("src/b.txt")).unwrap();
    let status_before = git(&r, &["status", "--porcelain", "--untracked-files=all"]);
    let index_before = index_fingerprint(&r);
    let head_before = head(&r);

    let cp = checkpoint::save(&r, "session-s1-turn-t1-start").unwrap();

    assert_eq!(
        index_fingerprint(&r),
        index_before,
        "the real index is byte-identical and not rewritten"
    );
    assert_eq!(head(&r), head_before);
    assert_eq!(
        git(&r, &["status", "--porcelain", "--untracked-files=all"]),
        status_before
    );
    assert_eq!(read(&r, "src/a.txt"), "a3 unstaged\n");

    assert_eq!(
        cp.ref_name,
        "refs/multiplex/checkpoints/session-s1-turn-t1-start"
    );
    assert_eq!(git(&r, &["rev-parse", &cp.ref_name]), cp.commit);
    assert_eq!(cp.head.as_deref(), Some(head_before.as_str()));
    assert_eq!(
        git(&r, &["rev-parse", &format!("{}^{{tree}}", cp.commit)]),
        cp.worktree_tree
    );
    assert_eq!(
        git(&r, &["rev-parse", &format!("{}^1", cp.commit)]),
        head_before
    );
    assert_eq!(
        git(&r, &["rev-parse", &format!("{}^2^{{tree}}", cp.commit)]),
        cp.index_tree,
        "index tree reachable"
    );
    // What each tree holds.
    assert_eq!(
        git(&r, &["show", &format!("{}:src/a.txt", cp.worktree_tree)]),
        "a3 unstaged"
    );
    assert_eq!(
        git(&r, &["show", &format!("{}:src/a.txt", cp.index_tree)]),
        "a2 staged"
    );
    assert_eq!(
        git(&r, &["show", &format!("{}:new.txt", cp.worktree_tree)]),
        "untracked"
    );
    assert!(
        !git_raw(
            &r,
            &["cat-file", "-e", &format!("{}:debug.log", cp.worktree_tree)]
        )
        .status
        .success()
    );
    assert!(
        !git_raw(
            &r,
            &["cat-file", "-e", &format!("{}:src/b.txt", cp.worktree_tree)]
        )
        .status
        .success()
    );
    assert!(
        git_raw(
            &r,
            &["cat-file", "-e", &format!("{}:src/b.txt", cp.index_tree)]
        )
        .status
        .success()
    );

    // Message and identity.
    let body = git(&r, &["cat-file", "commit", &cp.commit]);
    assert!(body.contains(&format!("head: {head_before}")));
    assert!(body.contains(&format!("index-tree: {}", cp.index_tree)));
    assert!(body.contains(&format!("worktree-tree: {}", cp.worktree_tree)));
    assert!(body.contains("author Multiplex <checkpoints@multiplex.local>"));
    assert!(!body.contains("gpgsig"));

    assert_eq!(
        checkpoint::load(&r, "session-s1-turn-t1-start").unwrap(),
        cp
    );
    assert_eq!(checkpoint::list(&r).unwrap(), ["session-s1-turn-t1-start"]);
}

#[test]
fn restore_brings_back_files_index_and_removes_new_files() {
    let sb = Sandbox::new();
    let r = project(&sb);
    write(&r, "src/a.txt", "a2 staged\n");
    git(&r, &["add", "src/a.txt"]);
    write(&r, "src/a.txt", "a3 unstaged\n");
    write(&r, "kept-untracked.txt", "was there\n");
    write(&r, "debug.log", "ignored v1\n");
    let staged_before = git(&r, &["diff", "--cached", "--name-status"]);
    let unstaged_before = git(&r, &["diff"]);
    checkpoint::save(&r, "start").unwrap();
    let b_mtime = fs::metadata(r.join("src/b.txt"))
        .unwrap()
        .modified()
        .unwrap();

    // The "agent" works.
    write(&r, "src/a.txt", "agent rewrote\n");
    fs::remove_file(r.join("my file.txt")).unwrap();
    write(&r, "brand/new/dir/file.txt", "new\n");
    write(&r, "another new.txt", "new\n");
    fs::remove_file(r.join("kept-untracked.txt")).unwrap();
    write(&r, "debug.log", "ignored v2\n");
    write(&r, "node_modules/x/index.js", "installed\n");
    git(&r, &["add", "-A"]);

    checkpoint::restore(&r, "start").unwrap();

    assert_eq!(read(&r, "src/a.txt"), "a3 unstaged\n");
    assert_eq!(read(&r, "my file.txt"), "spaces\n");
    assert_eq!(read(&r, "kept-untracked.txt"), "was there\n");
    assert!(
        !exists(&r, "brand"),
        "new files and their now-empty dirs are gone"
    );
    assert!(!exists(&r, "another new.txt"));
    assert_eq!(
        read(&r, "debug.log"),
        "ignored v2\n",
        "ignored files are untouched"
    );
    assert!(exists(&r, "node_modules/x/index.js"));
    assert_eq!(
        fs::metadata(r.join("src/b.txt"))
            .unwrap()
            .modified()
            .unwrap(),
        b_mtime,
        "unchanged files not rewritten"
    );
    assert_eq!(
        git(&r, &["diff", "--cached", "--name-status"]),
        staged_before
    );
    assert_eq!(git(&r, &["diff"]), unstaged_before);
    assert_eq!(
        status(&r),
        "MM src/a.txt\n?? kept-untracked.txt".to_string()
    );
}

#[test]
fn restore_resets_head_after_an_agent_commit() {
    let sb = Sandbox::new();
    let r = project(&sb);
    let before = head(&r);
    checkpoint::save(&r, "start").unwrap();
    write(&r, "feature.txt", "done\n");
    write(&r, "src/a.txt", "changed\n");
    commit_all(&r, "agent commit");
    write(&r, "after-commit.txt", "more\n");

    checkpoint::restore(&r, "start").unwrap();
    assert_eq!(head(&r), before);
    assert_eq!(git(&r, &["branch", "--show-current"]), "main");
    assert!(!exists(&r, "feature.txt"));
    assert!(!exists(&r, "after-commit.txt"));
    assert_eq!(read(&r, "src/a.txt"), "a1\n");
    assert_eq!(status(&r), "");
}

#[test]
fn restore_forward_to_a_later_checkpoint() {
    let sb = Sandbox::new();
    let r = project(&sb);
    checkpoint::save(&r, "t1-start").unwrap();
    write(&r, "src/a.txt", "turn one\n");
    write(&r, "t1.txt", "t1\n");
    let end = checkpoint::save(&r, "t1-end").unwrap();
    checkpoint::restore(&r, "t1-start").unwrap();
    assert!(!exists(&r, "t1.txt"));
    checkpoint::restore(&r, "t1-end").unwrap();
    assert_eq!(read(&r, "t1.txt"), "t1\n");
    assert_eq!(read(&r, "src/a.txt"), "turn one\n");
    assert_eq!(mx_git::worktree_tree(&r).unwrap(), end.worktree_tree);
}

#[test]
fn refuses_outside_the_toplevel() {
    let sb = Sandbox::new();
    let r = project(&sb);
    checkpoint::save(&r, "ok").unwrap();
    let sub = r.join("src");
    let err = checkpoint::save(&sub, "nope").unwrap_err();
    assert_eq!(err.reason(), ErrorReason::InvalidState);
    assert!(matches!(err, Error::NotWorktreeRoot { .. }));
    let err = checkpoint::restore(&sub, "ok").unwrap_err();
    assert!(matches!(err, Error::NotWorktreeRoot { .. }));

    // A plain folder inside an enclosing repo is refused too.
    fs::create_dir_all(r.join("inner")).unwrap();
    assert!(matches!(
        checkpoint::restore(&r.join("inner"), "ok"),
        Err(Error::NotWorktreeRoot { .. })
    ));
    let plain = sb.path("plain");
    fs::create_dir_all(&plain).unwrap();
    assert_eq!(
        checkpoint::save(&plain, "x").unwrap_err().reason(),
        ErrorReason::NotAGitRepo
    );
}

/// Make `git merge other` stop with a conflict in src/a.txt.
fn conflicted_merge(r: &std::path::Path) {
    git(r, &["checkout", "-q", "-b", "other"]);
    write(r, "src/a.txt", "other side\n");
    commit_all(r, "other");
    git(r, &["checkout", "-q", "main"]);
    write(r, "src/a.txt", "main side\n");
    commit_all(r, "main");
    assert!(
        !git_raw(r, &["merge", "other"]).status.success(),
        "conflict"
    );
}

#[test]
fn restore_refuses_during_a_merge_but_save_works() {
    let sb = Sandbox::new();
    let r = project(&sb);
    checkpoint::save(&r, "before").unwrap();
    conflicted_merge(&r);
    write(&r, "scratch.txt", "must survive\n");
    // (git status may refresh the index, so it runs before the fingerprint.)
    let status_before = status(&r);
    let index_before = index_fingerprint(&r);

    let err = checkpoint::restore(&r, "before").unwrap_err();
    assert_eq!(err.reason(), ErrorReason::GitBusy);
    assert!(
        matches!(err, Error::GitBusy { operation: "merge" }),
        "{err}"
    );
    assert!(exists(&r, "scratch.txt"));
    assert_eq!(checkpoint::busy_operation(&r).unwrap(), Some("merge"));
    assert!(checkpoint::has_unmerged(&r).unwrap());

    // Save still works, so turn checkpoints (and so the agent) can go on.
    let cp = checkpoint::save(&r, "during").unwrap();
    assert_eq!(cp.busy.as_deref(), Some("merge"));
    assert!(cp.unmerged);
    assert_eq!(cp.branch.as_deref(), Some("refs/heads/main"));
    assert_eq!(
        cp.index_tree,
        git(&r, &["rev-parse", "HEAD^{tree}"]),
        "a conflicted index has no tree; HEAD's stands in"
    );
    let conflicted = git(&r, &["show", &format!("{}:src/a.txt", cp.worktree_tree)]);
    assert!(conflicted.contains("<<<<<<<"), "{conflicted}");
    assert_eq!(
        git(&r, &["show", &format!("{}:scratch.txt", cp.worktree_tree)]),
        "must survive"
    );
    assert_eq!(index_fingerprint(&r), index_before, "nothing touched");
    assert_eq!(status(&r), status_before);
    assert_eq!(checkpoint::busy_operation(&r).unwrap(), Some("merge"));
    let body = git(&r, &["cat-file", "commit", &cp.commit]);
    assert!(body.contains("busy: merge\nunmerged: true"), "{body}");
    assert_eq!(checkpoint::load(&r, "during").unwrap(), cp);

    // Unmerged entries alone (merge state cleared by hand) block restore too.
    fs::remove_file(r.join(".git/MERGE_HEAD")).unwrap();
    let err = checkpoint::restore(&r, "before").unwrap_err();
    assert!(matches!(err, Error::Unmerged), "{err}");
    assert_eq!(err.reason(), ErrorReason::GitBusy);
    let cp2 = checkpoint::save(&r, "during-2").unwrap();
    assert_eq!(cp2.busy, None);
    assert!(cp2.unmerged);

    git(&r, &["reset", "-q", "--hard"]);
    assert_eq!(checkpoint::busy_operation(&r).unwrap(), None);
    assert!(!checkpoint::has_unmerged(&r).unwrap());

    // The mid-merge checkpoint restores its files, with nothing staged.
    checkpoint::restore(&r, "during").unwrap();
    assert!(read(&r, "src/a.txt").contains("<<<<<<<"));
    assert_eq!(read(&r, "scratch.txt"), "must survive\n");
    assert_eq!(git(&r, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(status(&r), " M src/a.txt\n?? scratch.txt");
}

#[test]
fn save_works_during_a_conflicted_rebase() {
    let sb = Sandbox::new();
    let r = project(&sb);
    conflicted_merge(&r);
    git(&r, &["merge", "--abort"]);
    git(&r, &["checkout", "-q", "other"]);
    assert!(
        !git_raw(&r, &["rebase", "main"]).status.success(),
        "conflict"
    );
    let cp = checkpoint::save(&r, "mid-rebase").unwrap();
    assert_eq!(cp.busy.as_deref(), Some("rebase"));
    assert!(cp.unmerged);
    assert_eq!(cp.branch, None, "a rebase runs on a detached HEAD");
    assert!(git(&r, &["show", &format!("{}:src/a.txt", cp.worktree_tree)]).contains("<<<<<<<"));
    assert!(matches!(
        checkpoint::restore(&r, "mid-rebase"),
        Err(Error::GitBusy {
            operation: "rebase"
        })
    ));
}

#[test]
fn cherry_pick_and_rebase_markers_block_restore_only() {
    let sb = Sandbox::new();
    let r = project(&sb);
    checkpoint::save(&r, "x").unwrap();
    let h = head(&r);
    fs::write(r.join(".git/CHERRY_PICK_HEAD"), format!("{h}\n")).unwrap();
    assert!(matches!(
        checkpoint::restore(&r, "x"),
        Err(Error::GitBusy {
            operation: "cherry-pick"
        })
    ));
    let cp = checkpoint::save(&r, "y").unwrap();
    assert_eq!(cp.busy.as_deref(), Some("cherry-pick"));
    assert!(!cp.unmerged);
    fs::remove_file(r.join(".git/CHERRY_PICK_HEAD")).unwrap();
    fs::create_dir_all(r.join(".git/rebase-merge")).unwrap();
    assert!(matches!(
        checkpoint::restore(&r, "x"),
        Err(Error::GitBusy {
            operation: "rebase"
        })
    ));
    assert_eq!(
        checkpoint::save(&r, "y").unwrap().busy.as_deref(),
        Some("rebase")
    );
    fs::remove_dir_all(r.join(".git/rebase-merge")).unwrap();
    let cp = checkpoint::save(&r, "y").unwrap();
    assert_eq!(cp.busy, None);
    assert!(
        !git(&r, &["cat-file", "commit", &cp.commit]).contains("busy:"),
        "optional fields are only written when set"
    );
    checkpoint::restore(&r, "x").unwrap();
}

#[test]
fn works_in_a_linked_worktree() {
    let sb = Sandbox::new();
    let r = project(&sb);
    let wt = sb.path("wt");
    worktree::add_worktree(&r, &wt, "w", "HEAD").unwrap();
    worktree::exclude_scratch_dir(&wt).unwrap();
    write(&wt, ".multiplex/todos.md", "todo\n");
    let index_before = index_fingerprint(&wt);
    let main_index_before = index_fingerprint(&r);

    checkpoint::save(&wt, "wt-start").unwrap();
    assert_eq!(index_fingerprint(&wt), index_before);
    assert_eq!(index_fingerprint(&r), main_index_before);
    write(&wt, "agent.txt", "x\n");
    write(&wt, ".multiplex/plans/p.md", "plan\n");
    checkpoint::restore(&wt, "wt-start").unwrap();
    assert!(!exists(&wt, "agent.txt"));
    assert!(
        exists(&wt, ".multiplex/plans/p.md"),
        "the excluded scratch dir is untouched"
    );
    // Refs are shared with the main checkout.
    assert_eq!(checkpoint::list(&r).unwrap(), ["wt-start"]);
    // The main checkout was not touched.
    assert_eq!(status(&r), "");
}

#[test]
fn assume_unchanged_and_skip_worktree_files_are_captured() {
    let sb = Sandbox::new();
    let r = project(&sb);
    git(&r, &["update-index", "--assume-unchanged", "src/a.txt"]);
    git(&r, &["update-index", "--skip-worktree", "src/b.txt"]);
    write(&r, "src/a.txt", "hidden change a\n");
    write(&r, "src/b.txt", "hidden change b\n");
    let cp = checkpoint::save(&r, "flags").unwrap();
    assert_eq!(
        git(&r, &["show", &format!("{}:src/a.txt", cp.worktree_tree)]),
        "hidden change a"
    );
    assert_eq!(
        git(&r, &["show", &format!("{}:src/b.txt", cp.worktree_tree)]),
        "hidden change b"
    );
    // The real index keeps its flags.
    let flags = git(&r, &["ls-files", "-v", "src"]);
    assert!(flags.contains("h src/a.txt"), "{flags}");
    assert!(flags.contains("S src/b.txt"), "{flags}");
}

#[test]
fn unborn_branch() {
    let sb = Sandbox::new();
    let r = sb.empty_repo("fresh");
    write(&r, "first.txt", "1\n");
    let cp = checkpoint::save(&r, "empty-start").unwrap();
    assert_eq!(cp.head, None);
    write(&r, "second.txt", "2\n");
    checkpoint::restore(&r, "empty-start").unwrap();
    assert!(exists(&r, "first.txt"));
    assert!(!exists(&r, "second.txt"));

    // A commit made after the checkpoint is undone back to an unborn branch.
    commit_all(&r, "first");
    checkpoint::restore(&r, "empty-start").unwrap();
    assert_eq!(mx_git::repo::head_commit(&r).unwrap(), None);
    assert_eq!(status(&r), "?? first.txt");
}

#[test]
fn ids_refs_and_deletion() {
    let sb = Sandbox::new();
    let r = project(&sb);
    assert_eq!(
        checkpoint::load(&r, "missing").unwrap_err().reason(),
        ErrorReason::NotFound
    );
    assert_eq!(
        checkpoint::restore(&r, "missing").unwrap_err().reason(),
        ErrorReason::NotFound
    );
    for bad in ["", "a/b", "-x", "has space", "a..b", "x.lock"] {
        assert!(
            matches!(checkpoint::save(&r, bad), Err(Error::InvalidName { .. })),
            "{bad:?}"
        );
    }
    for id in [
        "session-s1-turn-1-start",
        "session-s1-turn-1-end",
        "session-s2-turn-1-start",
    ] {
        checkpoint::save(&r, id).unwrap();
    }
    // Saving the same id again replaces it.
    write(&r, "x.txt", "x");
    let again = checkpoint::save(&r, "session-s1-turn-1-start").unwrap();
    assert_eq!(
        checkpoint::load(&r, "session-s1-turn-1-start")
            .unwrap()
            .commit,
        again.commit
    );

    assert_eq!(
        checkpoint::delete_checkpoints(&r, "session-s1-").unwrap(),
        2
    );
    assert_eq!(checkpoint::list(&r).unwrap(), ["session-s2-turn-1-start"]);
    assert_eq!(
        checkpoint::delete_checkpoints(&r, "session-s1-").unwrap(),
        0
    );
    assert!(checkpoint::delete_refs(&r, "refs/heads/").is_err());
    assert!(checkpoint::delete_refs(&r, "refs/multiplexed/").is_err());
    checkpoint::delete(&r, "session-s2-turn-1-start").unwrap();
    checkpoint::delete(&r, "session-s2-turn-1-start").unwrap();
    assert!(checkpoint::list(&r).unwrap().is_empty());
    assert!(mx_git::repo::local_branch_exists(&r, "main").unwrap());
    git(&r, &["update-ref", "refs/multiplex/other/thing", "HEAD"]);
    assert_eq!(checkpoint::delete_refs(&r, "refs/multiplex/").unwrap(), 1);
}

#[test]
fn diff_between_checkpoints() {
    let sb = Sandbox::new();
    let r = project(&sb);
    checkpoint::save(&r, "t-start").unwrap();
    write(&r, "src/a.txt", "a1\na2\n");
    write(&r, "new file.txt", "n1\nn2\nn3\n");
    fs::remove_file(r.join("src/b.txt")).unwrap();
    write(&r, "debug.log", "ignored\n");
    checkpoint::save(&r, "t-end").unwrap();

    let files = checkpoint::diff(&r, "t-start", "t-end").unwrap();
    let summary: Vec<(&str, DiffFileStatus, u32, u32)> = files
        .iter()
        .map(|f| (f.path.as_str(), f.status, f.additions, f.deletions))
        .collect();
    assert_eq!(
        summary,
        [
            ("new file.txt", DiffFileStatus::Added, 3, 0),
            ("src/a.txt", DiffFileStatus::Modified, 1, 0),
            ("src/b.txt", DiffFileStatus::Deleted, 0, 1),
        ]
    );
    let stats = checkpoint::diff_stats(&r, "t-start", "t-end").unwrap();
    assert_eq!(
        stats,
        DiffStats {
            files: 3,
            additions: 4,
            deletions: 1
        }
    );
    assert_eq!(stats, DiffStats::from_files(&files));
    assert!(
        checkpoint::diff(&r, "t-start", "t-start")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn restore_after_the_agent_switched_branches() {
    let sb = Sandbox::new();
    let r = project(&sb);
    git(&r, &["branch", "other"]);
    git(&r, &["checkout", "-q", "other"]);
    write(&r, "other.txt", "on other\n");
    let other_commit = commit_all(&r, "other work");
    git(&r, &["checkout", "-q", "main"]);
    let main_commit = head(&r);
    write(&r, "src/a.txt", "uncommitted on main\n");
    let cp = checkpoint::save(&r, "s1").unwrap();
    assert_eq!(cp.branch.as_deref(), Some("refs/heads/main"));
    let body = git(&r, &["cat-file", "commit", &cp.commit]);
    assert!(body.contains("branch: refs/heads/main\n"), "{body}");

    // The agent stashes nothing, switches branch and commits there.
    git(&r, &["checkout", "-q", "-f", "other"]);
    write(&r, "more.txt", "more\n");
    let other_after = commit_all(&r, "more other work");

    let restored = checkpoint::restore(&r, "s1").unwrap();
    assert!(restored.moved_aside.is_empty());
    assert_eq!(
        git(&r, &["symbolic-ref", "HEAD"]),
        "refs/heads/main",
        "HEAD is back on the workspace branch"
    );
    assert_eq!(head(&r), main_commit);
    assert_eq!(
        git(&r, &["rev-parse", "refs/heads/other"]),
        other_after,
        "the other branch keeps its commits"
    );
    assert_ne!(other_after, other_commit);
    assert_eq!(read(&r, "src/a.txt"), "uncommitted on main\n");
    assert!(!exists(&r, "other.txt"));
    assert!(!exists(&r, "more.txt"));
    assert_eq!(status(&r), " M src/a.txt");
}

#[test]
fn restore_unborn_checkpoint_after_detaching() {
    let sb = Sandbox::new();
    let r = sb.empty_repo("fresh");
    write(&r, "first.txt", "1\n");
    let cp = checkpoint::save(&r, "u1").unwrap();
    assert_eq!(cp.head, None);
    assert_eq!(cp.branch.as_deref(), Some("refs/heads/main"));
    let c1 = commit_all(&r, "first");
    git(&r, &["checkout", "-q", "--detach"]);
    write(&r, "second.txt", "2\n");

    checkpoint::restore(&r, "u1").unwrap();
    assert!(exists(&r, ".git/HEAD"), "HEAD survives");
    assert_eq!(git(&r, &["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(mx_git::repo::head_commit(&r).unwrap(), None, "unborn again");
    assert_eq!(status(&r), "?? first.txt");
    assert!(!exists(&r, "second.txt"));
    // The commit is still in the object store (HEAD's reflog keeps it).
    assert!(
        git_raw(&r, &["cat-file", "-e", &format!("{c1}^{{commit}}")])
            .status
            .success()
    );
}

#[test]
fn restore_unborn_checkpoint_after_switching_to_another_branch() {
    let sb = Sandbox::new();
    let r = sb.empty_repo("fresh");
    write(&r, "first.txt", "1\n");
    checkpoint::save(&r, "u1").unwrap();
    commit_all(&r, "first");
    git(&r, &["checkout", "-q", "-b", "feature"]);
    let feature = commit_all(&r, "feature work");

    checkpoint::restore(&r, "u1").unwrap();
    assert_eq!(git(&r, &["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(mx_git::repo::head_commit(&r).unwrap(), None);
    assert!(!mx_git::repo::local_branch_exists(&r, "main").unwrap());
    assert_eq!(git(&r, &["rev-parse", "refs/heads/feature"]), feature);
    assert_eq!(status(&r), "?? first.txt");
}

#[test]
fn restore_a_detached_checkpoint() {
    let sb = Sandbox::new();
    let r = project(&sb);
    let c1 = head(&r);
    git(&r, &["checkout", "-q", "--detach"]);
    let cp = checkpoint::save(&r, "d").unwrap();
    assert_eq!(cp.branch, None);
    assert!(git(&r, &["cat-file", "commit", &cp.commit]).contains("branch: detached\n"));
    git(&r, &["checkout", "-q", "main"]);
    write(&r, "later.txt", "x\n");
    let main_after = commit_all(&r, "later");

    checkpoint::restore(&r, "d").unwrap();
    assert!(
        !git_raw(&r, &["symbolic-ref", "-q", "HEAD"])
            .status
            .success()
    );
    assert_eq!(head(&r), c1);
    assert_eq!(git(&r, &["rev-parse", "refs/heads/main"]), main_after);
    assert!(!exists(&r, "later.txt"));
    assert_eq!(status(&r), "");
}

#[test]
fn restore_refuses_when_the_branch_is_checked_out_elsewhere() {
    let sb = Sandbox::new();
    let r = project(&sb);
    let main_commit = head(&r);
    checkpoint::save(&r, "s").unwrap();
    git(&r, &["checkout", "-q", "-b", "side"]);
    write(&r, "side.txt", "side\n");
    let side = commit_all(&r, "side");
    let other = sb.path("other-wt");
    git(
        &r,
        &["worktree", "add", "-q", other.to_str().unwrap(), "main"],
    );

    let err = checkpoint::restore(&r, "s").unwrap_err();
    assert_eq!(err.reason(), ErrorReason::BranchCheckedOut, "{err}");
    assert_eq!(git(&r, &["symbolic-ref", "HEAD"]), "refs/heads/side");
    assert_eq!(head(&r), side);
    assert_eq!(git(&r, &["rev-parse", "refs/heads/main"]), main_commit);
    assert!(exists(&r, "side.txt"), "nothing changed");
}

#[test]
fn legacy_checkpoint_without_branch_uses_the_current_branch() {
    let sb = Sandbox::new();
    let r = project(&sb);
    let cp = checkpoint::save(&r, "new").unwrap();
    let old_message = format!(
        "multiplex checkpoint old\n\nhead: {}\nindex-tree: {}\nworktree-tree: {}\n",
        cp.head.as_deref().unwrap(),
        cp.index_tree,
        cp.worktree_tree
    );
    let out = std::process::Command::new("git")
        .current_dir(&r)
        .args(["commit-tree", &cp.worktree_tree, "-p", &head(&r), "-m"])
        .arg(&old_message)
        .output()
        .unwrap();
    assert!(out.status.success());
    let commit = String::from_utf8(out.stdout).unwrap().trim().to_string();
    git(
        &r,
        &["update-ref", "refs/multiplex/checkpoints/old", &commit],
    );
    let old = checkpoint::load(&r, "old").unwrap();
    assert_eq!(old.branch.as_deref(), Some("refs/heads/main"));
    assert_eq!(old.busy, None);
    assert!(!old.unmerged);
    write(&r, "x.txt", "x\n");
    checkpoint::restore(&r, "old").unwrap();
    assert_eq!(status(&r), "");
}

#[test]
fn untracked_nested_repositories_do_not_break_checkpoints() {
    let sb = Sandbox::new();
    let r = project(&sb);
    // One with no commits (git init sub) and one with commits (a clone).
    git(&r, &["init", "-q", "sub"]);
    write(&r, "sub/inside.txt", "nested file\n");
    let full = r.join("vendor/full");
    fs::create_dir_all(&full).unwrap();
    git(&full, &["init", "-q", "-b", "main"]);
    configure(&full);
    write(&full, "f.txt", "f\n");
    commit_all(&full, "nested commit");
    write(&r, "b.txt", "x\n");

    let cp = checkpoint::save(&r, "nested").unwrap();
    let files = git(&r, &["ls-tree", "-r", "--name-only", &cp.worktree_tree]);
    assert!(files.lines().any(|l| l == "b.txt"), "{files}");
    assert!(
        !files
            .lines()
            .any(|l| l.starts_with("sub") || l.starts_with("vendor")),
        "nested repositories are left out: {files}"
    );
    let stats = mx_git::diff::uncommitted_stats(&r).unwrap();
    assert_eq!(stats.files, 1);
    let diff = mx_git::diff::uncommitted_diff(&r).unwrap();
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "b.txt");
    // From a subdirectory too.
    assert_eq!(
        mx_git::diff::uncommitted_stats(&r.join("src")).unwrap(),
        stats
    );

    // The agent works; restore leaves both nested repos alone.
    write(&r, "agent.txt", "a\n");
    write(&r, "sub/agent-in-sub.txt", "b\n");
    checkpoint::restore(&r, "nested").unwrap();
    assert!(!exists(&r, "agent.txt"));
    assert_eq!(read(&r, "sub/inside.txt"), "nested file\n");
    assert!(exists(&r, "sub/agent-in-sub.txt"), "not ours to delete");
    assert!(exists(&r, "sub/.git"));
    assert_eq!(read(&full, "f.txt"), "f\n");
    assert_eq!(status(&full), "");
    assert_eq!(read(&r, "b.txt"), "x\n");
}

#[test]
fn restore_moves_ignored_content_aside_instead_of_deleting_it() {
    let sb = Sandbox::new();
    let r = project(&sb);
    // `out` is a file in the checkpoint ...
    write(&r, "out", "was a file\n");
    // ... and `data/` a directory.
    write(&r, "data/x.txt", "tracked\n");
    commit_all(&r, "out and data");
    fs::write(r.join(".git/info/exclude"), "/data\n").unwrap();
    let cp = checkpoint::save(&r, "d1").unwrap();

    // Now `out` is a directory holding ignored files, and `data` an ignored
    // file (the tracked dir was removed).
    fs::remove_file(r.join("out")).unwrap();
    write(&r, "out/important.log", "keep\n");
    write(&r, "out/deeper/more.log", "keep too\n");
    write(&r, "out/new.txt", "agent file\n");
    fs::remove_dir_all(r.join("data")).unwrap();
    write(&r, "data", "ignored file\n");
    // Ignored files that are not in the way stay where they are.
    write(&r, "debug.log", "stays\n");

    let restored = checkpoint::restore(&r, "d1").unwrap();
    assert_eq!(restored.checkpoint, cp);
    assert_eq!(read(&r, "out"), "was a file\n");
    assert_eq!(read(&r, "data/x.txt"), "tracked\n");
    assert_eq!(read(&r, "debug.log"), "stays\n");
    let moved: Vec<&str> = restored
        .moved_aside
        .iter()
        .map(|m| m.path.as_str())
        .collect();
    assert_eq!(moved, ["data", "out/deeper", "out/important.log"]);
    for m in &restored.moved_aside {
        assert!(
            m.moved_to.starts_with(r.join(".multiplex/restore-aside")),
            "{m:?}"
        );
        assert!(m.moved_to.ends_with(&m.path));
    }
    let aside = restored.moved_aside[0].moved_to.parent().unwrap();
    assert_eq!(read(aside, "out/important.log"), "keep\n");
    assert_eq!(read(aside, "out/deeper/more.log"), "keep too\n");
    assert_eq!(read(aside, "data"), "ignored file\n");
    assert_eq!(status(&r), "", "the aside dir is excluded");
    assert_eq!(mx_git::worktree_tree(&r).unwrap(), cp.worktree_tree);
}

#[test]
fn restore_moves_a_nested_repository_in_the_way_aside() {
    let sb = Sandbox::new();
    let r = project(&sb);
    write(&r, "sub", "a file in the checkpoint\n");
    commit_all(&r, "sub file");
    checkpoint::save(&r, "s").unwrap();
    fs::remove_file(r.join("sub")).unwrap();
    git(&r, &["init", "-q", "sub"]);
    write(&r, "sub/work.txt", "precious\n");

    let restored = checkpoint::restore(&r, "s").unwrap();
    assert_eq!(read(&r, "sub"), "a file in the checkpoint\n");
    assert_eq!(restored.moved_aside.len(), 1);
    let moved = &restored.moved_aside[0];
    assert_eq!(moved.path, "sub");
    assert_eq!(read(&moved.moved_to, "work.txt"), "precious\n");
    assert!(moved.moved_to.join(".git").exists());
    assert_eq!(status(&r), "");
}

/// Fork-to-workspace (L1): a new worktree on `<branch>-fork` at the
/// checkpoint's commit takes the files and the staged state of a checkpoint
/// saved in the source worktree, whose branch stays checked out there.
#[test]
fn restore_files_leaves_head_alone_and_reproduces_files_and_index() {
    let sb = Sandbox::new();
    let r = project(&sb);
    git(&r, &["checkout", "-q", "-b", "feature"]);
    write(&r, "src/a.txt", "a2 committed\n");
    let committed = commit_all(&r, "turn commit");
    // The turn's uncommitted state: a staged edit, an unstaged edit on top,
    // a new untracked file and a deletion.
    write(&r, "src/a.txt", "a3 staged\n");
    git(&r, &["add", "src/a.txt"]);
    write(&r, "src/a.txt", "a4 unstaged\n");
    write(&r, "new.txt", "untracked\n");
    fs::remove_file(r.join("src/b.txt")).unwrap();
    let cp = checkpoint::save(&r, "session-s-turn-t-end").unwrap();
    assert_eq!(cp.head.as_deref(), Some(committed.as_str()));
    let source_status = status(&r);

    // The fork: its own branch at the checkpoint's commit; `feature` stays
    // checked out in the source worktree.
    let fork = sb.path("fork-wt");
    git(
        &r,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature-fork",
            fork.to_str().unwrap(),
            &committed,
        ],
    );
    write(&fork, "stray.txt", "created before the restore\n");

    // `restore` would re-attach HEAD to `feature`, checked out elsewhere.
    let err = checkpoint::restore(&fork, &cp.id).unwrap_err();
    assert_eq!(err.reason(), ErrorReason::BranchCheckedOut, "{err}");

    let restored = checkpoint::restore_files(&fork, &cp.id).unwrap();
    assert!(restored.moved_aside.is_empty());
    assert_eq!(
        git(&fork, &["symbolic-ref", "HEAD"]),
        "refs/heads/feature-fork",
        "HEAD stays on the fork branch"
    );
    assert_eq!(head(&fork), committed);
    assert_eq!(git(&r, &["rev-parse", "refs/heads/feature"]), committed);
    assert_eq!(git(&r, &["symbolic-ref", "HEAD"]), "refs/heads/feature");
    assert_eq!(read(&fork, "src/a.txt"), "a4 unstaged\n");
    assert_eq!(read(&fork, "new.txt"), "untracked\n");
    assert!(!exists(&fork, "src/b.txt"));
    assert!(
        !exists(&fork, "stray.txt"),
        "files created since are removed"
    );
    assert_eq!(
        git(&fork, &["show", ":src/a.txt"]),
        "a3 staged",
        "the staged state comes back"
    );
    assert_eq!(status(&fork), source_status);
    // The source worktree is untouched.
    assert_eq!(read(&r, "src/a.txt"), "a4 unstaged\n");
}
