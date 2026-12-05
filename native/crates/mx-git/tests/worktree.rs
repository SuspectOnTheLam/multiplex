mod common;

use std::fs;

use common::*;
use mx_git::{Error, worktree};
use mx_proto::ErrorReason;

#[test]
fn add_list_and_remove() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let base = head(&r);
    write(&r, "later.txt", "after base\n");
    commit_all(&r, "main moves on");

    let path = sb.path("workspaces/r/lisbon");
    let added = worktree::add_worktree(&r, &path, "feat/lisbon", &base).unwrap();
    assert_eq!(added.path, path);
    assert_eq!(added.commit, base);
    assert_eq!(added.warning, None);
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), base);
    assert_eq!(git(&path, &["branch", "--show-current"]), "feat/lisbon");
    assert!(!exists(&path, "later.txt"));
    // No upstream is configured from a commit id.
    assert!(!git_raw(&path, &["rev-parse", "@{u}"]).status.success());

    let list = worktree::list_worktrees(&r).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].path, r);
    assert_eq!(list[0].branch.as_deref(), Some("main"));
    assert_eq!(list[1].path, path);
    assert_eq!(list[1].branch.as_deref(), Some("feat/lisbon"));
    assert_eq!(list[1].head.as_deref(), Some(base.as_str()));
    assert_eq!(
        worktree::branch_checked_out_at(&r, "feat/lisbon").unwrap(),
        Some(path.clone())
    );
    assert_eq!(worktree::branch_checked_out_at(&r, "nope").unwrap(), None);

    // Dirty, untracked and ignored content is removed with it.
    write(&path, "README.md", "changed\n");
    write(&path, "untracked.txt", "u\n");
    write(&path, "node_modules/pkg/index.js", "x\n");
    worktree::remove_worktree(&r, &path).unwrap();
    assert!(!path.exists());
    assert_eq!(worktree::list_worktrees(&r).unwrap().len(), 1);
    assert!(
        mx_git::repo::local_branch_exists(&r, "feat/lisbon").unwrap(),
        "the branch is kept"
    );
    // Removing again is fine.
    worktree::remove_worktree(&r, &path).unwrap();

    // Restore it from the existing branch, then delete the branch.
    let again = worktree::add_worktree_for_branch(&r, &path, "feat/lisbon").unwrap();
    assert_eq!(again.commit, base);
    assert_eq!(git(&path, &["branch", "--show-current"]), "feat/lisbon");
    assert_eq!(
        worktree::delete_branch(&r, "feat/lisbon", true)
            .unwrap_err()
            .reason(),
        ErrorReason::BranchCheckedOut
    );
    worktree::remove_worktree(&r, &path).unwrap();
    worktree::delete_branch(&r, "feat/lisbon", true).unwrap();
    assert!(!mx_git::repo::local_branch_exists(&r, "feat/lisbon").unwrap());
    assert_eq!(
        worktree::delete_branch(&r, "feat/lisbon", true)
            .unwrap_err()
            .reason(),
        ErrorReason::NotFound
    );
}

#[test]
fn add_refuses_existing_branch_and_occupied_path() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    git(&r, &["branch", "taken"]);
    let err = worktree::add_worktree(&r, &sb.path("a"), "taken", "HEAD").unwrap_err();
    assert_eq!(err.reason(), ErrorReason::BranchExists);

    write(&sb.root, "occupied/file.txt", "x");
    let err = worktree::add_worktree(&r, &sb.path("occupied"), "fresh", "HEAD").unwrap_err();
    assert_eq!(err.reason(), ErrorReason::PathOccupied);
    assert!(
        !mx_git::repo::local_branch_exists(&r, "fresh").unwrap(),
        "nothing was created"
    );
    assert!(exists(&sb.root, "occupied/file.txt"));

    // An empty directory is fine.
    fs::create_dir_all(sb.path("emptydir")).unwrap();
    worktree::add_worktree(&r, &sb.path("emptydir"), "fresh", "HEAD").unwrap();

    let err = worktree::add_worktree(&r, &sb.path("b"), "x", "no-such-rev").unwrap_err();
    assert_eq!(err.reason(), ErrorReason::NotFound);
    let err = worktree::add_worktree(&r, &sb.path("c"), "bad name", "HEAD").unwrap_err();
    assert!(matches!(err, Error::InvalidName { .. }));
}

#[test]
fn branch_checked_out_elsewhere() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let err = worktree::ensure_branch_not_checked_out(&r, "main").unwrap_err();
    assert_eq!(err.reason(), ErrorReason::BranchCheckedOut);
    match err {
        Error::BranchCheckedOut { path, .. } => assert_eq!(path, r),
        other => panic!("{other}"),
    }
    git(&r, &["branch", "free"]);
    worktree::ensure_branch_not_checked_out(&r, "free").unwrap();
    let err = worktree::add_worktree_for_branch(&r, &sb.path("x"), "main").unwrap_err();
    assert_eq!(err.reason(), ErrorReason::BranchCheckedOut);
}

#[test]
fn nonzero_exit_with_valid_worktree_is_a_warning() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let hooks = sb.path("hooks");
    script(
        &hooks.join("post-checkout"),
        "echo 'hook says no' >&2; exit 3",
    );
    git(&r, &["config", "core.hooksPath", hooks.to_str().unwrap()]);

    let path = sb.path("wt");
    let added = worktree::add_worktree(&r, &path, "hooked", "HEAD").unwrap();
    let warning = added.warning.expect("a warning");
    assert!(warning.contains("hook says no"), "{warning}");
    assert_eq!(git(&path, &["branch", "--show-current"]), "hooked");
}

#[test]
fn failed_add_cleans_up() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    // A parent that is a file makes the add fail before a worktree exists.
    write(&sb.root, "afile", "x");
    let err = worktree::add_worktree(&r, &sb.path("afile/sub"), "never", "HEAD").unwrap_err();
    assert!(
        matches!(err.reason(), ErrorReason::Internal | ErrorReason::GitFailed),
        "{err}"
    );
    assert!(!mx_git::repo::local_branch_exists(&r, "never").unwrap());
    assert_eq!(worktree::list_worktrees(&r).unwrap().len(), 1);
}

#[test]
fn remove_never_touches_the_main_checkout_or_strangers() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    assert!(worktree::remove_worktree(&r, &r).is_err());
    assert!(exists(&r, "README.md"));

    write(&sb.root, "stranger/keep.txt", "mine");
    assert!(worktree::remove_worktree(&r, &sb.path("stranger")).is_err());
    assert!(exists(&sb.root, "stranger/keep.txt"));
}

#[test]
fn remove_deletes_a_folder_git_forgot() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let path = sb.path("wt");
    worktree::add_worktree(&r, &path, "w", "HEAD").unwrap();
    write(&path, "node_modules/x.js", "x");
    // Git loses track of it (its admin dir is gone), the folder stays.
    fs::remove_dir_all(r.join(".git/worktrees/wt")).unwrap();
    worktree::remove_worktree(&r, &path).unwrap();
    assert!(!path.exists());
}

#[test]
fn exclude_is_shared_and_idempotent() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let path = sb.path("wt");
    worktree::add_worktree(&r, &path, "w", "HEAD").unwrap();

    assert!(worktree::exclude_scratch_dir(&path).unwrap());
    assert!(!worktree::exclude_scratch_dir(&path).unwrap());
    assert!(
        !worktree::exclude_scratch_dir(&r).unwrap(),
        "shared with the main checkout"
    );
    let text = read(&r, ".git/info/exclude");
    assert_eq!(text.matches(".multiplex/").count(), 1);
    assert!(text.ends_with(".multiplex/\n"));

    write(&path, ".multiplex/todos.md", "- [ ] x\n");
    write(&path, ".multiplex/plans/p.md", "# plan\n");
    assert_eq!(status(&path), "");
    assert!(!exists(&r, ".gitignore") || !read(&r, ".gitignore").contains(".multiplex"));

    // A missing info dir and an unterminated last line are handled.
    fs::remove_dir_all(r.join(".git/info")).unwrap();
    assert!(worktree::add_exclude(&r, "/one").unwrap());
    fs::write(r.join(".git/info/exclude"), "one-without-newline").unwrap();
    assert!(worktree::add_exclude(&r, ".multiplex/").unwrap());
    assert_eq!(
        read(&r, ".git/info/exclude"),
        "one-without-newline\n.multiplex/\n"
    );
    assert!(
        !worktree::add_exclude(&r, "/.multiplex/").unwrap(),
        "a leading slash is the same pattern"
    );
}
