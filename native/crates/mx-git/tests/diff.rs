mod common;

use std::fs;

use common::*;
use mx_git::{diff, worktree};
use mx_proto::{DiffFile, DiffFileStatus, DiffLineKind, DiffStats, ErrorReason};

fn find<'a>(files: &'a [DiffFile], path: &str) -> &'a DiffFile {
    files.iter().find(|f| f.path == path).unwrap_or_else(|| {
        panic!(
            "{path} not in {:?}",
            files.iter().map(|f| &f.path).collect::<Vec<_>>()
        )
    })
}

/// A workspace branched off main, with main moving on afterwards.
fn workspace(sb: &Sandbox) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let r = sb.repo("r");
    write(&r, "lib.rs", "fn a() {}\nfn b() {}\nfn c() {}\n");
    write(&r, "old name.txt", "same content\nline 2\nline 3\n");
    write(&r, "gone.txt", "bye\n");
    write_bytes(&r, "logo.png", b"\x89PNG\r\n\x1a\n\x00\x01\x02");
    let base = commit_all(&r, "base");
    let wt = sb.path("ws");
    worktree::add_worktree(&r, &wt, "ws", &base).unwrap();
    // Main moves on; none of this belongs in the workspace diff.
    write(&r, "main-only.txt", "main\n");
    commit_all(&r, "main moves");
    (r, wt, base)
}

#[test]
fn branch_diff_covers_commits_staged_unstaged_and_untracked() {
    let sb = Sandbox::new();
    let (_r, wt, base) = workspace(&sb);
    write(&wt, "committed.txt", "c\n");
    commit_all(&wt, "agent commit");
    write(&wt, "staged.txt", "s\n");
    git(&wt, &["add", "staged.txt"]);
    write(&wt, "lib.rs", "fn a() {}\nfn b2() {}\nfn c() {}\n");
    write(&wt, "dir with space/untracked file.txt", "u1\nu2\n");
    write(&wt, "debug.log", "ignored\n");
    git(&wt, &["mv", "old name.txt", "new name.txt"]);
    fs::remove_file(wt.join("gone.txt")).unwrap();
    write_bytes(&wt, "logo.png", b"\x89PNG\r\n\x1a\n\x00\x09\x09");
    let index_before = index_fingerprint(&wt);

    let d = diff::branch_diff(&wt, "main").unwrap();
    assert_eq!(
        index_fingerprint(&wt),
        index_before,
        "the real index is untouched"
    );
    assert_eq!(d.base, base);
    let mut paths: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            "committed.txt",
            "dir with space/untracked file.txt",
            "gone.txt",
            "lib.rs",
            "logo.png",
            "new name.txt",
            "staged.txt"
        ]
    );
    assert!(!paths.contains(&"main-only.txt"));

    let untracked = find(&d.files, "dir with space/untracked file.txt");
    assert_eq!(untracked.status, DiffFileStatus::Added);
    assert_eq!(untracked.additions, 2);

    let renamed = find(&d.files, "new name.txt");
    assert_eq!(renamed.status, DiffFileStatus::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("old name.txt"));
    assert!(renamed.hunks.is_empty());

    assert_eq!(find(&d.files, "gone.txt").status, DiffFileStatus::Deleted);
    let png = find(&d.files, "logo.png");
    assert!(png.binary);
    assert_eq!((png.additions, png.deletions), (0, 0));

    let lib = find(&d.files, "lib.rs");
    assert_eq!((lib.additions, lib.deletions), (1, 1));
    let lines = &lib.hunks[0].lines;
    assert_eq!(lines[1].kind, DiffLineKind::Del);
    assert_eq!(lines[1].text, "fn b() {}");
    assert_eq!(lines[1].old_no, Some(2));
    assert_eq!(lines[2].kind, DiffLineKind::Add);
    assert_eq!(lines[2].new_no, Some(2));

    assert_eq!(d.stats, DiffStats::from_files(&d.files));
    assert_eq!(
        diff::branch_stats(&wt, "main").unwrap(),
        d.stats,
        "numstat agrees with the full diff"
    );
    assert_eq!(d.stats.files, 7);
}

#[test]
fn uncommitted_diff_is_head_to_worktree() {
    let sb = Sandbox::new();
    let (_r, wt, _) = workspace(&sb);
    write(&wt, "committed.txt", "c\n");
    let head = commit_all(&wt, "agent commit");
    assert!(diff::uncommitted_diff(&wt).unwrap().files.is_empty());

    write(&wt, "new.txt", "n\n");
    write(&wt, "lib.rs", "changed\n");
    let d = diff::uncommitted_diff(&wt).unwrap();
    assert_eq!(d.base, head);
    let paths: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["lib.rs", "new.txt"]);
    assert_eq!(
        diff::uncommitted_stats(&wt).unwrap(),
        DiffStats {
            files: 2,
            additions: 2,
            deletions: 3
        }
    );
}

#[test]
fn awkward_paths() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    write(&r, "a b/c d.txt", "1\n");
    write(&r, "x b/y", "1\n");
    write(&r, "quote\"d.txt", "1\n");
    write(&r, "tab\there.txt", "1\n");
    write(&r, "ünïcode é.txt", "1\n");
    write(&r, "trailing space ", "1\n");
    write(&r, "--looks-like-option", "1\n");
    commit_all(&r, "awkward");
    for p in [
        "a b/c d.txt",
        "x b/y",
        "quote\"d.txt",
        "tab\there.txt",
        "ünïcode é.txt",
        "trailing space ",
        "--looks-like-option",
    ] {
        write(&r, p, "2\n");
    }
    write(&r, "new dir/new file.txt", "new\n");
    let d = diff::uncommitted_diff(&r).unwrap();
    let mut paths: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort();
    let mut expected = vec![
        "--looks-like-option",
        "a b/c d.txt",
        "new dir/new file.txt",
        "quote\"d.txt",
        "tab\there.txt",
        "trailing space ",
        "x b/y",
        "ünïcode é.txt",
    ];
    expected.sort();
    assert_eq!(paths, expected);
    for f in &d.files {
        assert_eq!(f.hunks.len(), 1, "{}", f.path);
    }
    // Renames with spaces on both sides.
    git(&r, &["add", "-A"]);
    git(&r, &["commit", "-qm", "two"]);
    fs::create_dir_all(r.join("e f")).unwrap();
    git(&r, &["mv", "a b/c d.txt", "e f/g h.txt"]);
    let d = diff::uncommitted_diff(&r).unwrap();
    assert_eq!(d.files.len(), 1);
    assert_eq!(d.files[0].path, "e f/g h.txt");
    assert_eq!(d.files[0].old_path.as_deref(), Some("a b/c d.txt"));
}

#[test]
fn hostile_user_config_does_not_break_parsing() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    write(&r, "my file.txt", "one\n\nthree\n");
    write(&r, "ünï.txt", "x\n");
    commit_all(&r, "base");
    for (k, v) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("core.quotePath", "false"),
        ("color.ui", "always"),
        ("color.diff", "always"),
        ("diff.renames", "false"),
        ("diff.suppressBlankEmpty", "true"),
        ("diff.relative", "true"),
        ("diff.external", "/bin/false"),
        ("status.showUntrackedFiles", "no"),
    ] {
        git(&r, &["config", k, v]);
    }
    write(&r, "my file.txt", "one\n\nTHREE\n");
    write(&r, "ünï.txt", "y\n");
    write(&r, "untracked.txt", "u\n");
    let d = diff::uncommitted_diff(&r).unwrap();
    let mut paths: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, ["my file.txt", "untracked.txt", "ünï.txt"]);
    let f = find(&d.files, "my file.txt");
    assert_eq!((f.additions, f.deletions), (1, 1));
    let texts: Vec<&str> = f.hunks[0].lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, ["one", "", "three", "THREE"]);
}

#[test]
fn no_newline_at_end_of_file() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    write(&r, "n.txt", "a\nb");
    commit_all(&r, "base");
    write(&r, "n.txt", "a\nc");
    let d = diff::uncommitted_diff(&r).unwrap();
    let f = &d.files[0];
    assert_eq!((f.additions, f.deletions), (1, 1));
    let texts: Vec<(DiffLineKind, &str)> = f.hunks[0]
        .lines
        .iter()
        .map(|l| (l.kind, l.text.as_str()))
        .collect();
    assert_eq!(
        texts,
        [
            (DiffLineKind::Context, "a"),
            (DiffLineKind::Del, "b"),
            (DiffLineKind::Add, "c")
        ]
    );
}

#[test]
fn errors_and_edge_cases() {
    let sb = Sandbox::new();
    let empty = sb.empty_repo("empty");
    write(&empty, "first.txt", "1\n");
    let d = diff::uncommitted_diff(&empty).unwrap();
    assert_eq!(d.base, diff::empty_tree(&empty).unwrap());
    assert_eq!(d.files.len(), 1);
    assert_eq!(
        diff::branch_diff(&empty, "main").unwrap_err().reason(),
        ErrorReason::NoCommits
    );

    let r = sb.repo("r");
    assert_eq!(
        diff::branch_diff(&r, "no-such-branch")
            .unwrap_err()
            .reason(),
        ErrorReason::NotFound
    );
    git(&r, &["checkout", "-q", "--orphan", "lonely"]);
    commit_all(&r, "unrelated");
    assert_eq!(
        diff::branch_diff(&r, "main").unwrap_err().reason(),
        ErrorReason::NotFound
    );
    assert!(diff::diff(&r, "--output=/tmp/x", "HEAD").is_err());
}

#[test]
fn diff_from_a_subdirectory_sees_the_whole_tree() {
    let sb = Sandbox::new();
    let (_r, wt, _) = workspace(&sb);
    write(&wt, "top.txt", "t\n");
    write(&wt, "sub/inner.txt", "i\n");
    let d = diff::branch_diff(&wt.join("sub"), "main").unwrap();
    let paths: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["sub/inner.txt", "top.txt"]);
}
