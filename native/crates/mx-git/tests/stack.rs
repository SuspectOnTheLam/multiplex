//! M4 stacked branches with real git: relation, fork point, restack onto a
//! rewritten parent, conflicts abort cleanly, dirty worktrees are refused.

mod common;

use common::*;
use mx_git::stack::{self, Restacked};
use mx_proto::ErrorReason;

/// main ← a (worktree `wa`) ← b (worktree `wb`).
fn stacked() -> (
    Sandbox,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let wa = sb.path("wa");
    git(
        &r,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "a",
            wa.to_str().unwrap(),
            "main",
        ],
    );
    write(&wa, "a.txt", "a1\n");
    commit_all(&wa, "a1");
    let wb = sb.path("wb");
    git(
        &r,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "b",
            wb.to_str().unwrap(),
            "a",
        ],
    );
    write(&wb, "b.txt", "b1\n");
    commit_all(&wb, "b1");
    (sb, r, wa, wb)
}

#[test]
fn relation_and_restack_after_parent_moves() {
    let (_sb, _r, wa, wb) = stacked();
    let rel = stack::relation(&wb, "a", "b").unwrap();
    assert!(!rel.needs_restack);
    assert_eq!((rel.ahead, rel.behind), (1, 0));
    assert_eq!(stack::restack(&wb, "a", None).unwrap(), Restacked::UpToDate);

    // The parent gets a new commit: b needs a restack.
    write(&wa, "a2.txt", "a2\n");
    commit_all(&wa, "a2");
    let rel = stack::relation(&wb, "a", "b").unwrap();
    assert!(rel.needs_restack);
    assert_eq!((rel.ahead, rel.behind), (1, 1));
    let r = stack::restack(&wb, "a", None).unwrap();
    assert!(matches!(r, Restacked::Rebased { .. }), "{r:?}");
    assert!(!stack::relation(&wb, "a", "b").unwrap().needs_restack);
    assert!(exists(&wb, "a2.txt") && exists(&wb, "b.txt"));
    // Only b's own commit sits on top of a.
    assert_eq!(git(&wb, &["rev-list", "--count", "a..b"]).trim(), "1");
}

#[test]
fn restack_onto_a_rewritten_parent_replays_only_child_commits() {
    let (_sb, _r, wa, wb) = stacked();
    let old_a = head(&wa);
    // Amend a's commit (a rewritten parent).
    write(&wa, "a.txt", "a1 amended\n");
    git(&wa, &["commit", "-q", "-a", "--amend", "-m", "a1'"]);
    let r = stack::restack(&wb, "a", Some(&old_a)).unwrap();
    assert!(matches!(r, Restacked::Rebased { .. }), "{r:?}");
    assert_eq!(read(&wb, "a.txt"), "a1 amended\n");
    assert_eq!(git(&wb, &["rev-list", "--count", "a..b"]).trim(), "1");
}

#[test]
fn conflict_aborts_and_leaves_the_worktree_clean() {
    let (_sb, _r, wa, wb) = stacked();
    write(&wb, "a.txt", "child edit\n");
    commit_all(&wb, "child edits a.txt");
    let before = head(&wb);
    write(&wa, "a.txt", "parent edit\n");
    commit_all(&wa, "parent edits a.txt");
    match stack::restack(&wb, "a", None).unwrap() {
        Restacked::Conflict { files } => assert_eq!(files, vec!["a.txt".to_owned()]),
        other => panic!("expected a conflict, got {other:?}"),
    }
    assert_eq!(head(&wb), before);
    assert_eq!(status(&wb), "");
    assert!(mx_git::checkpoint::busy_operation(&wb).unwrap().is_none());
}

#[test]
fn dirty_worktree_is_refused() {
    let (_sb, _r, wa, wb) = stacked();
    write(&wa, "a2.txt", "a2\n");
    commit_all(&wa, "a2");
    write(&wb, "wip.txt", "wip\n");
    let e = stack::restack(&wb, "a", None).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::InvalidState);
    assert_eq!(e.kind(), Some("dirty"));
}

#[test]
fn fork_point_and_counts() {
    let (_sb, _r, wa, wb) = stacked();
    let a_tip = head(&wa);
    assert_eq!(stack::fork_point(&wb, "a", "b").unwrap(), Some(a_tip));
    assert_eq!(stack::ahead_behind(&wb, "main", "b").unwrap(), (0, 2));
}

#[test]
fn base_refs() {
    let (_sb, r, wa, wb) = stacked();
    assert_eq!(stack::base(&wb, "ws1").unwrap(), None);
    let tip = head(&wa);
    stack::set_base(&wb, "ws1", &tip).unwrap();
    // Shared by every worktree of the repository.
    assert_eq!(stack::base(&r, "ws1").unwrap(), Some(tip));
    stack::clear_base(&wb, "ws1").unwrap();
    assert_eq!(stack::base(&wb, "ws1").unwrap(), None);
    assert!(stack::set_base(&wb, "../x", "HEAD").is_err());
}
