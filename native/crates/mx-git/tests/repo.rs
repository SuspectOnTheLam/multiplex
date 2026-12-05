mod common;

use std::fs;

use common::*;
use mx_git::{Error, repo};
use mx_proto::ErrorReason;

#[test]
fn toplevel_is_realpath_and_rejects_non_repos() {
    let sb = Sandbox::new();
    let r = sb.repo("proj");
    fs::create_dir_all(r.join("src/deep")).unwrap();
    assert_eq!(repo::toplevel(&r.join("src/deep")).unwrap(), r);

    // Through a symlink, the realpath comes back.
    std::os::unix::fs::symlink(&r, sb.path("link")).unwrap();
    assert_eq!(repo::toplevel(&sb.path("link")).unwrap(), r);

    fs::create_dir_all(sb.path("plain")).unwrap();
    let err = repo::toplevel(&sb.path("plain")).unwrap_err();
    assert_eq!(err.reason(), ErrorReason::NotAGitRepo);
    assert!(matches!(
        repo::toplevel(&sb.path("missing")),
        Err(Error::NotAGitRepo { .. })
    ));

    let bare = sb.bare("bare.git");
    assert!(matches!(
        repo::toplevel(&bare),
        Err(Error::NotAGitRepo { .. })
    ));
}

#[test]
fn commits_and_inspect() {
    let sb = Sandbox::new();
    let empty = sb.empty_repo("empty");
    assert!(!repo::has_commits(&empty).unwrap());
    assert_eq!(repo::head_commit(&empty).unwrap(), None);
    assert_eq!(
        repo::inspect(&empty).unwrap_err().reason(),
        ErrorReason::NoCommits
    );

    let r = sb.repo("My-Proj");
    assert!(repo::has_commits(&r).unwrap());
    let info = repo::inspect(&r.join(".")).unwrap();
    assert_eq!(info.path, r);
    assert_eq!(info.name, "My-Proj");
    assert_eq!(info.default_branch, "main");
    assert_eq!(info.remote_url, None);
    assert_eq!(info.repo_key, "my-proj");

    git(
        &r,
        &["remote", "add", "origin", "git@github.com:Owner/Name.git"],
    );
    let info = repo::inspect(&r).unwrap();
    assert_eq!(
        info.remote_url.as_deref(),
        Some("git@github.com:Owner/Name.git")
    );
    assert_eq!(info.repo_key, "owner/name");
    assert_eq!(repo::repo_key(&r).unwrap(), "owner/name");
}

#[test]
fn default_branch_prefers_origin_head_then_current() {
    let sb = Sandbox::new();
    let origin = sb.repo("origin");
    git(&origin, &["branch", "-m", "main", "trunk"]);
    let clone = sb.path("clone");
    git(
        &sb.root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    configure(&clone);
    git(&clone, &["checkout", "-q", "-b", "feature"]);
    assert_eq!(repo::default_branch(&clone).unwrap(), "trunk");

    let local = sb.repo("local");
    git(&local, &["checkout", "-q", "-b", "dev"]);
    assert_eq!(repo::default_branch(&local).unwrap(), "dev");
    git(&local, &["checkout", "-q", "--detach"]);
    assert_eq!(repo::default_branch(&local).unwrap(), "main");
    assert_eq!(repo::current_branch(&local).unwrap(), None);
}

#[test]
fn branches_and_existence() {
    let sb = Sandbox::new();
    let origin = sb.repo("origin");
    git(&origin, &["branch", "remote-only"]);
    let clone = sb.path("clone");
    git(
        &sb.root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    configure(&clone);
    git(&clone, &["branch", "feature/x"]);

    let b = repo::branches(&clone).unwrap();
    assert_eq!(b.local, ["feature/x", "main"]);
    assert_eq!(
        b.remote,
        ["origin/main", "origin/remote-only"],
        "origin/HEAD is left out"
    );
    assert_eq!(b.default, "main");

    assert_eq!(
        repo::branch_exists(&clone, "feature/x").unwrap(),
        repo::BranchPresence {
            local: true,
            remote: false
        }
    );
    let p = repo::branch_exists(&clone, "remote-only").unwrap();
    assert_eq!(
        p,
        repo::BranchPresence {
            local: false,
            remote: true
        }
    );
    assert!(p.any());
    assert!(!repo::branch_exists(&clone, "nope").unwrap().any());
    assert!(repo::local_branch_exists(&clone, "main").unwrap());
    assert!(repo::remote_branch_exists(&clone, "origin", "main").unwrap());
    assert!(!repo::remote_branch_exists(&clone, "origin", "feature/x").unwrap());

    assert!(repo::validate_branch_name(&clone, "good/name-1").is_ok());
    for bad in ["bad name", "-x", "a..b", "x.lock", "HEAD", ""] {
        assert!(repo::validate_branch_name(&clone, bad).is_err(), "{bad}");
    }
}

#[test]
fn revisions_and_merge_base() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let base = head(&r);
    assert_eq!(repo::resolve_commit(&r, "HEAD").unwrap(), base);
    assert_eq!(repo::resolve_commit(&r, "main").unwrap(), base);
    assert_eq!(
        repo::resolve_commit(&r, "nope").unwrap_err().reason(),
        ErrorReason::NotFound
    );
    assert!(matches!(
        repo::resolve_commit(&r, "--all"),
        Err(Error::InvalidName { .. })
    ));
    // A tree is not a commit.
    assert_eq!(repo::try_resolve_commit(&r, "HEAD^{tree}").unwrap(), None);

    git(&r, &["checkout", "-q", "-b", "feature"]);
    write(&r, "f.txt", "f\n");
    let f = commit_all(&r, "feature");
    git(&r, &["checkout", "-q", "main"]);
    write(&r, "m.txt", "m\n");
    let m = commit_all(&r, "main moves");
    assert_eq!(
        repo::merge_base(&r, "main", "feature").unwrap().as_deref(),
        Some(base.as_str())
    );
    assert!(repo::is_ancestor(&r, &base, &f).unwrap());
    assert!(!repo::is_ancestor(&r, &m, &f).unwrap());

    git(&r, &["checkout", "-q", "--orphan", "lonely"]);
    git(&r, &["rm", "-rq", "--cached", "."]);
    let lonely = commit_all(&r, "unrelated");
    assert_eq!(repo::merge_base(&r, &lonely, "main").unwrap(), None);
}

#[test]
fn target_rev_picks_the_newer_of_local_and_origin() {
    let sb = Sandbox::new();
    let origin = sb.repo("origin");
    let clone = sb.path("clone");
    git(
        &sb.root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    configure(&clone);
    // Equal: local wins (it contains origin's).
    assert_eq!(repo::target_rev(&clone, "main").unwrap(), "refs/heads/main");
    // Origin ahead.
    write(&origin, "o.txt", "o\n");
    commit_all(&origin, "origin moves");
    git(&clone, &["fetch", "-q"]);
    assert_eq!(
        repo::target_rev(&clone, "main").unwrap(),
        "refs/remotes/origin/main"
    );
    // Local ahead of origin.
    git(&clone, &["merge", "-q", "--ff-only", "origin/main"]);
    write(&clone, "l.txt", "l\n");
    commit_all(&clone, "local moves");
    assert_eq!(repo::target_rev(&clone, "main").unwrap(), "refs/heads/main");
    // Only remote / neither.
    git(&origin, &["branch", "only-remote"]);
    git(&clone, &["fetch", "-q"]);
    assert_eq!(
        repo::target_rev(&clone, "only-remote").unwrap(),
        "refs/remotes/origin/only-remote"
    );
    assert_eq!(repo::target_rev(&clone, "v1.0").unwrap(), "v1.0");
}

#[test]
fn main_checkout_git_dirs_and_dirty() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    let wt = sb.path("wt");
    git(
        &r,
        &["worktree", "add", "-q", "-b", "w", wt.to_str().unwrap()],
    );
    assert_eq!(repo::main_checkout(&wt).unwrap(), r);
    assert_eq!(repo::common_dir(&wt).unwrap(), r.join(".git"));
    assert!(
        repo::git_dir(&wt)
            .unwrap()
            .starts_with(r.join(".git/worktrees"))
    );
    assert!(
        repo::git_path(&wt, "index")
            .unwrap()
            .starts_with(r.join(".git/worktrees"))
    );
    assert_eq!(
        repo::git_path(&wt, "info/exclude").unwrap(),
        r.join(".git/info/exclude")
    );

    assert!(!repo::is_dirty(&wt).unwrap());
    write(&wt, "debug.log", "ignored\n");
    assert!(!repo::is_dirty(&wt).unwrap(), "ignored files are not dirt");
    write(&wt, "new.txt", "x\n");
    assert!(repo::is_dirty(&wt).unwrap());
}

#[test]
fn fetch_from_origin() {
    let sb = Sandbox::new();
    let origin = sb.repo("origin");
    let clone = sb.path("clone");
    git(
        &sb.root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    write(&origin, "n.txt", "n\n");
    let new = commit_all(&origin, "new");
    repo::fetch(
        &clone,
        "origin",
        &["main"],
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(git(&clone, &["rev-parse", "origin/main"]), new);
    assert!(repo::fetch(&clone, "nowhere", &[], std::time::Duration::from_secs(30)).is_err());
}

#[test]
fn fetch_refuses_option_injection_through_refspecs() {
    let sb = Sandbox::new();
    let origin = sb.repo("origin");
    let clone = sb.path("clone");
    git(
        &sb.root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let marker = sb.path("PWNED");
    let evil = format!(
        "--upload-pack=touch '{}'; git-upload-pack",
        marker.display()
    );
    let timeout = std::time::Duration::from_secs(30);
    for refspecs in [vec![evil.as_str()], vec!["main", evil.as_str()]] {
        let err = repo::fetch(&clone, "origin", &refspecs, timeout).unwrap_err();
        assert!(matches!(err, Error::InvalidName { .. }), "{err}");
    }
    assert!(matches!(
        repo::fetch(&clone, &evil, &[], timeout),
        Err(Error::InvalidName { .. })
    ));
    assert!(matches!(
        repo::fetch(&clone, "origin", &["ma\0in"], timeout),
        Err(Error::InvalidName { .. })
    ));
    assert!(!marker.exists(), "no command ran");
    // Force refspecs (leading '+') are still accepted.
    repo::fetch(
        &clone,
        "origin",
        &["+refs/heads/main:refs/remotes/origin/main"],
        timeout,
    )
    .unwrap();
}

#[test]
fn head_ref_names_the_attached_branch() {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    assert_eq!(
        repo::head_ref(&r).unwrap().as_deref(),
        Some("refs/heads/main")
    );
    git(&r, &["checkout", "-q", "--detach"]);
    assert_eq!(repo::head_ref(&r).unwrap(), None);
    let fresh = sb.empty_repo("fresh");
    assert_eq!(
        repo::head_ref(&fresh).unwrap().as_deref(),
        Some("refs/heads/main"),
        "unborn branches count"
    );
}
