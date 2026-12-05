//! M3 git against a fake gh: PR extras, check logs, re-runs, review
//! threads, ready / edit / auto-merge / approve / reviewers / link; and,
//! with real git, the merge-tree conflict check, discard and diff options.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use mx_git::{GhConfig, checks, gh, review, status};
use mx_proto::ErrorReason;
use mx_proto::local::{CheckState, MergeMethod, PrCheck};
use mx_proto::m3::git::{CheckLogSource, ReviewerState};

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

fn check(name: &str, state: CheckState, run: Option<u64>, job: Option<u64>) -> PrCheck {
    PrCheck {
        name: name.into(),
        workflow: Some("CI".into()),
        state,
        url: Some("https://x/1".into()),
        started_at: None,
        completed_at: None,
        required: None,
        run_id: run,
        job_id: job,
        duration_ms: None,
    }
}

#[test]
fn extras_and_check_logs() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let gh = fake_gh(
        &sb.root,
        r#"case "$1 $2" in
  "api graphql") echo '{"data":{"repository":{"pullRequest":{"autoMergeRequest":null,"mergeQueueEntry":null,
    "latestOpinionatedReviews":{"nodes":[{"state":"APPROVED","author":{"login":"ann"}}]},"reviewRequests":{"nodes":[]},
    "commits":{"nodes":[{"commit":{"deployments":{"nodes":[]},"statusCheckRollup":{"contexts":{"nodes":[
      {"__typename":"CheckRun","name":"build","databaseId":77,"isRequired":true,"checkSuite":{"workflowRun":{"databaseId":5}}}]}}}}]}}}}}' ;;
  "run view")
    if [ "$6" = "--log-failed" ]; then printf 'build\tTest\t2025-01-02T03:04:05.0000000Z error: boom\nbuild\tTest\t2025-01-02T03:04:05.0000000Z line2\n'; fi ;;
  "api repos/{owner}/{repo}/check-runs/9/annotations") echo '[{"path":"a.rs","start_line":2,"annotation_level":"failure","message":"bad"}]' ;;
  *) echo "unexpected: $*" >&2; exit 2 ;;
esac"#,
    );
    let gh = config(gh);
    let x = checks::pr_extras(&r, 12, &gh).unwrap();
    assert_eq!(x.reviewers[0].state, ReviewerState::Approved);
    assert_eq!(
        x.checks[&(String::new(), "build".to_owned())].run_id,
        Some(5)
    );
    let args = read(&sb.root, "gh-args.txt");
    assert!(
        args.contains("api\ngraphql\n-F\nowner={owner}\n-F\nname={repo}\n-F\nnumber=12\n"),
        "{args}"
    );

    // Actions: the failed steps, cleaned and cut to the last lines.
    let log = checks::check_log(
        &r,
        &check("build", CheckState::Failure, Some(5), Some(77)),
        1,
        &gh,
    )
    .unwrap();
    assert_eq!(log.source, CheckLogSource::Actions);
    assert_eq!(log.text, "line2");
    assert!(log.truncated);
    assert!(read(&sb.root, "gh-args.txt").contains("run\nview\n5\n--job\n77\n--log-failed\n"));

    // A non-Actions check run: its annotations.
    let log = checks::check_log(
        &r,
        &check("ext", CheckState::Failure, None, Some(9)),
        50,
        &gh,
    )
    .unwrap();
    assert_eq!(log.source, CheckLogSource::Annotations);
    assert_eq!(log.text, "a.rs:2: failure: bad");

    // A status context: nothing but the link.
    let log = checks::check_log(
        &r,
        &check("legacy", CheckState::Failure, None, None),
        50,
        &gh,
    )
    .unwrap();
    assert_eq!(log.source, CheckLogSource::None);
    assert_eq!(log.url.as_deref(), Some("https://x/1"));
}

#[test]
fn rerun_failed_runs() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let gh = config(fake_gh(&sb.root, "exit 0"));
    let runs = checks::failed_runs(&[
        check("a", CheckState::Failure, Some(5), Some(1)),
        check("b", CheckState::Failure, Some(5), Some(2)),
        check("c", CheckState::Success, Some(6), Some(3)),
    ]);
    assert_eq!(runs, vec![5]);
    assert_eq!(checks::rerun_failed(&r, &runs, &gh).unwrap(), 1);
    assert!(read(&sb.root, "gh-args.txt").contains("run\nrerun\n5\n--failed\n"));

    let bad = config(fake_gh(
        &sb.path("bad"),
        "echo 'HTTP 403: Must have admin rights' >&2; exit 1",
    ));
    let e = checks::rerun_failed(&r, &[5], &bad).unwrap_err();
    assert_eq!(e.reason(), ErrorReason::GhFailed);
}

#[test]
fn review_threads_and_resolve() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let gh = config(fake_gh(
        &sb.root,
        r#"case "$*" in
  *resolveReviewThread*) echo '{"data":{"resolveReviewThread":{"thread":{"id":"T1","path":"a.rs","line":3,"diffSide":"RIGHT","isResolved":true,"isOutdated":false,"comments":{"nodes":[]}}}}}' ;;
  *reviewThreads*) echo '{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[{"id":"T1","path":"a.rs","line":3,"diffSide":"RIGHT","isResolved":false,"isOutdated":false,"comments":{"nodes":[{"id":"C1","body":"why?","createdAt":"2025-01-02T03:04:05Z","url":"https://github.com/o/r/pull/1#r1","author":{"login":"ann"}}]}}]}}}}}' ;;
  *) echo "unexpected" >&2; exit 2 ;;
esac"#,
    ));
    let t = review::review_threads(&r, 1, &gh).unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].comments[0].author, "ann");
    let resolved = review::resolve_thread(&r, "T1", true, &gh).unwrap();
    assert!(resolved.is_resolved);
    assert!(read(&sb.root, "gh-args.txt").contains("threadId=T1"));
    assert!(review::resolve_thread(&r, "bad id", true, &gh).is_err());

    let errors = config(fake_gh(
        &sb.path("e"),
        r#"echo '{"errors":[{"message":"Could not resolve to a node"}]}'"#,
    ));
    let e = review::review_threads(&r, 1, &errors).unwrap_err();
    assert!(e.to_string().contains("Could not resolve"), "{e}");
}

#[test]
fn pr_actions() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let gh = config(fake_gh(
        &sb.root,
        r#"case "$1 $2" in
  "pr view") echo '{"number":12,"url":"https://github.com/o/r/pull/12","title":"T","state":"OPEN","isDraft":true}' ;;
  "api repos/{owner}/{repo}/assignees?per_page=100") echo '[{"login":"ann"}][{"login":"bob"}]' ;;
  "pr merge") case "$*" in *--auto*) echo 'GraphQL: Auto merge is not allowed for this repository (enablePullRequestAutoMerge)' >&2; exit 1 ;; esac ;;
  *) cat > /dev/null; exit 0 ;;
esac"#,
    ));
    gh::pr_ready(&r, 12, true, &gh).unwrap();
    gh::pr_ready(&r, 12, false, &gh).unwrap();
    gh::pr_edit(&r, 12, Some("New"), Some("Body"), Some("main"), &gh).unwrap();
    gh::pr_approve(&r, 12, "abc123", None, &gh).unwrap();
    gh::pr_request_review(&r, 12, &["ann".into(), "org/team".into()], &gh).unwrap();
    assert!(gh::pr_request_review(&r, 12, &["bad name".into()], &gh).is_err());
    let args = read(&sb.root, "gh-args.txt");
    assert!(args.contains("pr\nready\n12\n--\n"), "{args}");
    assert!(args.contains("pr\nready\n12\n--undo\n"));
    assert!(args.contains("pr\nedit\n12\n--title=New\n--base=main\n--body-file=-\n"));
    assert!(args.contains("event=APPROVE\n-f\ncommit_id=abc123\n"));
    assert!(args.contains("--add-reviewer\nann,org/team\n"));

    let e = gh::pr_auto_merge(&r, 12, true, MergeMethod::Squash, &gh).unwrap_err();
    assert_eq!(e.kind(), Some("notAllowed"));
    gh::pr_auto_merge(&r, 12, false, MergeMethod::Squash, &gh).unwrap();

    let linked = gh::pr_view_ref(&r, "https://github.com/o/r/pull/12", vec![], &gh).unwrap();
    assert_eq!(linked.number, 12);
    assert!(gh::pr_view_ref(&r, "12; rm", vec![], &gh).is_err());

    let users = gh::reviewer_candidates(&r, "", &gh).unwrap();
    assert_eq!(users.len(), 2);
}

#[test]
fn merge_tree_conflicts() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    write(&r, "a.txt", "base\n");
    commit_all(&r, "base");
    git(&r, &["checkout", "-q", "-b", "other"]);
    write(&r, "a.txt", "theirs\n");
    commit_all(&r, "theirs");
    git(&r, &["checkout", "-q", "-"]);
    git(&r, &["checkout", "-q", "-b", "mine"]);
    write(&r, "b.txt", "unrelated\n");
    commit_all(&r, "unrelated");
    assert_eq!(
        status::merge_check(&r, "other").unwrap(),
        status::MergeCheck::Clean
    );
    write(&r, "a.txt", "mine\n");
    commit_all(&r, "mine");
    match status::merge_check(&r, "other").unwrap() {
        status::MergeCheck::Conflicts(files) => assert_eq!(files, vec!["a.txt".to_owned()]),
        other => panic!("expected conflicts, got {other:?}"),
    }
    // Nothing in the worktree or index moved.
    assert_eq!(read(&r, "a.txt"), "mine\n");
    assert!(status(&r).is_empty(), "{}", status(&r));
}

#[test]
fn discard_tracked_staged_and_untracked() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    write(&r, "a.txt", "one\n");
    commit_all(&r, "a");
    write(&r, "a.txt", "changed\n");
    write(&r, "new.txt", "new\n");
    write(&r, "staged.txt", "staged\n");
    git(&r, &["add", "staged.txt"]);
    write(&r, "dir/x.txt", "x\n");
    write(&r, "keep.txt", "keep\n");
    let done = status::discard_paths(
        &r,
        &[
            "a.txt".into(),
            "new.txt".into(),
            "staged.txt".into(),
            "dir".into(),
        ],
    )
    .unwrap();
    assert_eq!(done.len(), 4);
    assert_eq!(read(&r, "a.txt"), "one\n");
    assert!(!exists(&r, "new.txt"));
    assert!(!exists(&r, "staged.txt"));
    assert!(!exists(&r, "dir/x.txt"));
    assert!(exists(&r, "keep.txt"));
    assert_eq!(status(&r).trim(), "?? keep.txt");
    assert!(status::discard_paths(&r, &["../etc".into()]).is_err());
    assert!(status::discard_paths(&r, &[".git/config".into()]).is_err());
}

#[test]
fn diff_options_and_commit_scope() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    write(&r, "a.txt", "x = 1\nb\nc\nd\ne\nf\ng\nh\ni\n");
    let first = commit_all(&r, "first");
    write(&r, "a.txt", "x  =  1\nb\nc\nd\ne\nf\ng\nh\nI\n");
    let second = commit_all(&r, "second");
    let opts = mx_git::diff::DiffOptions::default();
    let d = mx_git::diff::commit_diff(&r, &second, opts).unwrap();
    assert_eq!(d.base, first);
    assert_eq!(d.stats.additions, 2);
    // Whitespace-only changes disappear with ignore_whitespace.
    let ws = mx_git::diff::commit_diff(
        &r,
        &second,
        mx_git::diff::DiffOptions {
            ignore_whitespace: true,
            ..opts
        },
    )
    .unwrap();
    assert_eq!(ws.stats.additions, 1);
    // More context: the hunk reaches the first line.
    let wide = mx_git::diff::commit_diff(
        &r,
        &second,
        mx_git::diff::DiffOptions {
            ignore_whitespace: true,
            context: 20,
        },
    )
    .unwrap();
    assert!(wide.files[0].hunks[0].lines.len() >= 9);
    // The root commit diffs against the empty tree.
    let root_sha = git(&r, &["rev-list", "--max-parents=0", "HEAD"]);
    let root = mx_git::diff::commit_diff(&r, root_sha.trim(), opts).unwrap();
    assert!(root.files.iter().any(|f| f.path == "README.md"));
    // Raw text, cut on a line boundary.
    let text = mx_git::diff::diff_text(&r, &first, Some(&second), &[], 60).unwrap();
    assert!(text.contains("[diff truncated"), "{text}");
}

/// M4 L13: check contexts are read in pages of 100; `isRequired` of check
/// #130 (on the second page) survives.
#[test]
fn check_contexts_are_paginated() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let ctx = |i: usize| {
        format!(
            r#"{{"__typename":"CheckRun","name":"c{i}","databaseId":{i},"isRequired":{},"checkSuite":{{"workflowRun":{{"databaseId":9}}}}}}"#,
            i == 130
        )
    };
    let page = |range: std::ops::Range<usize>, next: Option<&str>| {
        let nodes: Vec<String> = range.map(ctx).collect();
        let info = match next {
            Some(c) => format!(r#"{{"hasNextPage":true,"endCursor":"{c}"}}"#),
            None => r#"{"hasNextPage":false,"endCursor":null}"#.to_owned(),
        };
        format!(
            r#"{{"data":{{"repository":{{"pullRequest":{{"latestOpinionatedReviews":{{"nodes":[]}},"reviewRequests":{{"nodes":[]}},
            "commits":{{"nodes":[{{"commit":{{"deployments":{{"nodes":[]}},"statusCheckRollup":{{"contexts":{{"pageInfo":{info},"nodes":[{}]}}}}}}}}]}}}}}}}}}}"#,
            nodes.join(",")
        )
    };
    write(&sb.root, "page1.json", &page(1..101, Some("CUR100")));
    write(&sb.root, "page2.json", &page(101..151, None));
    let gh = fake_gh(
        &sb.root,
        &format!(
            r#"for a in "$@"; do case "$a" in after=CUR100) cat '{p2}'; exit 0 ;; esac; done
cat '{p1}'"#,
            p1 = sb.root.join("page1.json").display(),
            p2 = sb.root.join("page2.json").display()
        ),
    );
    let x = checks::pr_extras(&r, 7, &config(gh)).unwrap();
    assert_eq!(x.checks.len(), 150);
    let c130 = &x.checks[&(String::new(), "c130".to_owned())];
    assert_eq!(c130.required, Some(true));
    assert_eq!(c130.job_id, Some(130));
    assert_eq!(
        x.checks[&(String::new(), "c5".to_owned())].required,
        Some(false)
    );
    let args = read(&sb.root, "gh-args.txt");
    assert_eq!(args.matches("api\ngraphql\n").count(), 2, "{args}");
    assert!(args.contains("after=CUR100"), "{args}");
}

/// M4 L13: a cursor that never ends stops after 1,000 contexts.
#[test]
fn check_context_pages_stop_at_the_cap() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    write(
        &sb.root,
        "page.json",
        r#"{"data":{"repository":{"pullRequest":{"commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":true,"endCursor":"MORE"},"nodes":[]}}}}]}}}}}"#,
    );
    let gh = fake_gh(
        &sb.root,
        &format!("cat '{}'", sb.root.join("page.json").display()),
    );
    checks::pr_extras(&r, 7, &config(gh)).unwrap();
    let args = read(&sb.root, "gh-args.txt");
    assert_eq!(args.matches("api\ngraphql\n").count(), 10, "{args}");
}
