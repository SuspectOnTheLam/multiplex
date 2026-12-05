//! `gh pr view`, repo merge settings and `gh pr merge` against a fake gh.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use mx_git::{GhConfig, gh};
use mx_proto::local::{CheckState, MergeMethod};
use mx_proto::{ChecksSummary, ErrorReason, PrState};

/// A fake `gh` that logs its arguments (one per line, calls separated by
/// `--`) and then runs `body` (which sees "$1" "$2" ...).
fn fake_gh(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("bin/gh");
    let log = dir.join("gh-args.txt");
    script(
        &path,
        &format!(
            "for a in \"$@\"; do printf '%s\\n' \"$a\" >> '{log}'; done\necho -- >> '{log}'\n{body}",
            log = log.display()
        ),
    );
    path
}

fn config(gh: PathBuf) -> GhConfig {
    GhConfig {
        program: Some(gh),
        env: vec![],
        timeout: Duration::from_secs(20),
    }
}

const VIEW: &str = r#"{"number":12,"url":"https://github.com/o/r/pull/12","title":"Fix","state":"OPEN","isDraft":false,"baseRefName":"main","headRefName":"feature/x","headRefOid":"abc123","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","reviewDecision":"APPROVED","additions":5,"deletions":2,"updatedAt":"2025-01-02T03:04:05Z","statusCheckRollup":[{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"FAILURE","workflowName":"CI","detailsUrl":"https://x/1"}]}"#;

#[test]
fn pr_view_found_missing_and_signed_out() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let gh = fake_gh(&sb.root, &format!("echo '{VIEW}'"));
    let pr = gh::pr_view(&r, "feature/x", vec![MergeMethod::Squash], &config(gh))
        .unwrap()
        .unwrap();
    assert_eq!(pr.number, 12);
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(pr.head_sha, "abc123");
    assert_eq!(pr.checks[0].state, CheckState::Failure);
    assert_eq!(pr.checks_summary, ChecksSummary::Failing);
    assert_eq!(pr.allowed_merge_methods, vec![MergeMethod::Squash]);
    let args = read(&sb.root, "gh-args.txt");
    assert!(
        args.starts_with(&format!(
            "pr\nview\nfeature/x\n--json\n{}\n",
            gh::PR_VIEW_FIELDS
        )),
        "{args}"
    );

    let none = sb.path("none");
    let gh = fake_gh(
        &none,
        "echo 'no pull requests found for branch \"feature/x\"' >&2\nexit 1",
    );
    assert_eq!(
        gh::pr_view(&r, "feature/x", vec![], &config(gh)).unwrap(),
        None
    );

    let auth = sb.path("auth");
    let gh = fake_gh(
        &auth,
        "echo 'To get started with GitHub CLI, please run:  gh auth login' >&2\nexit 4",
    );
    let e = gh::pr_view(&r, "feature/x", vec![], &config(gh)).unwrap_err();
    assert_eq!(
        (e.reason(), e.kind()),
        (ErrorReason::GhFailed, Some("auth"))
    );

    let missing = GhConfig {
        program: Some(sb.path("nope/gh")),
        ..Default::default()
    };
    let e = gh::pr_view(&r, "feature/x", vec![], &missing).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::GhMissing);
    // Option injection through the branch is refused before gh runs.
    let gh = fake_gh(&sb.path("inj"), "exit 0");
    assert!(gh::pr_view(&r, "--web", vec![], &config(gh)).is_err());
    assert!(!sb.path("inj/gh-args.txt").exists());
}

#[test]
fn allowed_merge_methods_in_preference_order() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let gh = fake_gh(
        &sb.root,
        r#"echo '{"squashMergeAllowed":true,"rebaseMergeAllowed":true,"mergeCommitAllowed":true}'"#,
    );
    assert_eq!(
        gh::allowed_merge_methods(&r, &config(gh)).unwrap(),
        vec![MergeMethod::Squash, MergeMethod::Rebase, MergeMethod::Merge]
    );
    let gh = fake_gh(
        &sb.path("b"),
        r#"echo '{"squashMergeAllowed":false,"rebaseMergeAllowed":false,"mergeCommitAllowed":true}'"#,
    );
    assert_eq!(
        gh::allowed_merge_methods(&r, &config(gh)).unwrap(),
        vec![MergeMethod::Merge]
    );
}

#[test]
fn merge_passes_the_head_and_deletes_only_the_remote_branch() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let gh = fake_gh(&sb.root, "exit 0");
    gh::pr_merge(
        &r,
        12,
        MergeMethod::Squash,
        "abc123",
        Some("feature/x"),
        &config(gh),
    )
    .unwrap();
    assert_eq!(
        read(&sb.root, "gh-args.txt"),
        "pr\nmerge\n12\n--squash\n--match-head-commit\nabc123\n--\n\
         api\n--method\nDELETE\nrepos/{owner}/{repo}/git/refs/heads/feature/x\n--\n"
    );
    // Without deleteBranch: no api call, and never gh's --delete-branch.
    let gh = fake_gh(&sb.path("keep"), "exit 0");
    gh::pr_merge(&r, 3, MergeMethod::Rebase, "abc", None, &config(gh)).unwrap();
    let args = read(&sb.path("keep"), "gh-args.txt");
    assert_eq!(
        args,
        "pr\nmerge\n3\n--rebase\n--match-head-commit\nabc\n--\n"
    );
}

#[test]
fn merge_failures_are_typed() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    for (i, (stderr, kind)) in [
        (
            "GraphQL: Head branch was modified. Review and try the merge again.",
            "headMismatch",
        ),
        (
            "X Pull request o/r#12 is not mergeable: the merge commit cannot be cleanly created.",
            "notMergeable",
        ),
        ("something odd", "failed"),
        ("gh auth login required", "auth"),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = sb.path(&format!("k{i}"));
        let gh = fake_gh(&dir, &format!("echo '{stderr}' >&2\nexit 1"));
        let e = gh::pr_merge(&r, 1, MergeMethod::Merge, "abc", None, &config(gh)).unwrap_err();
        assert_eq!(e.reason(), ErrorReason::GhFailed);
        assert_eq!(e.kind(), Some(kind), "{stderr}");
        assert!(e.output().unwrap().contains(stderr));
    }
}
