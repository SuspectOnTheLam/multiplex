mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use mx_git::{Error, GhConfig, PrRequest, pr, worktree};
use mx_proto::ErrorReason;

/// A workspace whose `origin` is a local bare repo.
fn setup(sb: &Sandbox) -> (PathBuf, PathBuf, PathBuf) {
    let origin = sb.bare("origin.git");
    let r = sb.repo("r");
    git(&r, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&r, &["push", "-q", "origin", "main"]);
    let wt = sb.path("ws");
    worktree::add_worktree(&r, &wt, "feature/x", "HEAD").unwrap();
    worktree::exclude_scratch_dir(&wt).unwrap();
    (origin, r, wt)
}

/// A fake `gh` that records its arguments and stdin, then runs `tail`.
fn fake_gh(dir: &Path, tail: &str) -> PathBuf {
    let path = dir.join("bin/gh");
    let log = dir.join("gh-args.txt");
    let body = dir.join("gh-body.txt");
    script(
        &path,
        &format!(
            "for a in \"$@\"; do printf '%s\\n' \"$a\" >> '{log}'; done\nprintf 'GH_PROMPT_DISABLED=%s\\n' \"$GH_PROMPT_DISABLED\" >> '{log}'\ncat > '{body}'\n{tail}",
            log = log.display(),
            body = body.display()
        ),
    );
    path
}

fn request(draft: bool) -> PrRequest {
    PrRequest {
        title: "-Add the thing".into(),
        body: "Body line 1\n--not-a-flag\n".into(),
        base: "main".into(),
        head: "feature/x".into(),
        draft,
    }
}

fn config(gh: PathBuf) -> GhConfig {
    GhConfig {
        program: Some(gh),
        env: vec![("GH_TOKEN".into(), "test-token".into())],
        timeout: Duration::from_secs(30),
    }
}

#[test]
fn commit_all_commits_only_when_dirty() {
    let sb = Sandbox::new();
    let (_o, _r, wt) = setup(&sb);
    assert_eq!(pr::commit_all(&wt, "nothing").unwrap(), None);

    write(&wt, "new.txt", "n\n");
    write(&wt, "README.md", "changed\n");
    write(&wt, ".multiplex/todos.md", "scratch\n");
    write(&wt, "debug.log", "ignored\n");
    let commit = pr::commit_all(&wt, "Agent work\n\nDetails.")
        .unwrap()
        .expect("a commit");
    assert_eq!(head(&wt), commit);
    assert_eq!(
        git(&wt, &["log", "-1", "--format=%B"]),
        "Agent work\n\nDetails."
    );
    let files = git(&wt, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(files, "README.md\nnew.txt");
    assert_eq!(status(&wt), "", "scratch and ignored files stay untracked");
}

#[test]
fn push_sets_upstream() {
    let sb = Sandbox::new();
    let (origin, _r, wt) = setup(&sb);
    write(&wt, "f.txt", "f\n");
    let c = commit_all(&wt, "f");
    pr::push_branch(&wt, "feature/x", Duration::from_secs(30)).unwrap();
    assert_eq!(git(&origin, &["rev-parse", "refs/heads/feature/x"]), c);
    assert_eq!(
        git(&wt, &["rev-parse", "--abbrev-ref", "@{u}"]),
        "origin/feature/x"
    );

    git(
        &wt,
        &[
            "remote",
            "set-url",
            "origin",
            sb.path("missing.git").to_str().unwrap(),
        ],
    );
    let err = pr::push_branch(&wt, "feature/x", Duration::from_secs(30)).unwrap_err();
    assert_eq!(err.reason(), ErrorReason::GitFailed);
}

#[test]
fn create_pr_passes_arguments_and_returns_the_url() {
    let sb = Sandbox::new();
    let (_o, _r, wt) = setup(&sb);
    let gh = fake_gh(
        &sb.root,
        "echo 'Creating pull request for feature/x into main'\necho 'https://github.com/o/r/pull/7'",
    );
    let created = pr::create_pr(&wt, &request(true), &config(gh)).unwrap();
    assert_eq!(created.url, "https://github.com/o/r/pull/7");
    assert!(!created.existing);
    let args = read(&sb.root, "gh-args.txt");
    assert_eq!(
        args,
        "pr\ncreate\n--title=-Add the thing\n--body-file=-\n--base=main\n--head=feature/x\n--draft\nGH_PROMPT_DISABLED=1\n"
    );
    assert_eq!(read(&sb.root, "gh-body.txt"), "Body line 1\n--not-a-flag\n");

    let gh = fake_gh(
        &sb.root.join("nodraft"),
        "echo https://github.com/o/r/pull/8",
    );
    pr::create_pr(&wt, &request(false), &config(gh)).unwrap();
    assert!(!read(&sb.root.join("nodraft"), "gh-args.txt").contains("--draft"));
}

#[test]
fn create_pr_errors() {
    let sb = Sandbox::new();
    let (_o, _r, wt) = setup(&sb);
    let missing = GhConfig {
        program: Some(sb.path("nope/gh")),
        ..Default::default()
    };
    let err = pr::create_pr(&wt, &request(false), &missing).unwrap_err();
    assert_eq!(err.reason(), ErrorReason::GhMissing);

    let gh = fake_gh(
        &sb.root,
        "echo 'GraphQL: Head sha can not be blank' >&2\nexit 1",
    );
    let err = pr::create_pr(&wt, &request(false), &config(gh)).unwrap_err();
    assert_eq!(err.reason(), ErrorReason::GhFailed);
    assert!(
        err.to_string().contains("Head sha can not be blank"),
        "{err}"
    );

    let gh = fake_gh(&sb.root.join("silent"), "exit 0");
    assert!(matches!(
        pr::create_pr(&wt, &request(false), &config(gh)),
        Err(Error::GhFailed { .. })
    ));

    let gh = fake_gh(&sb.root.join("slow"), "sleep 5");
    let cfg = GhConfig {
        timeout: Duration::from_millis(200),
        ..config(gh)
    };
    assert!(matches!(
        pr::create_pr(&wt, &request(false), &cfg),
        Err(Error::GhFailed { .. })
    ));
}

#[test]
fn existing_pr_is_returned() {
    let sb = Sandbox::new();
    let (_o, _r, wt) = setup(&sb);
    let gh = fake_gh(
        &sb.root,
        "echo 'a pull request for branch \"feature/x\" into branch \"main\" already exists:' >&2\necho 'https://github.com/o/r/pull/3' >&2\nexit 1",
    );
    let created = pr::create_pr(&wt, &request(false), &config(gh)).unwrap();
    assert_eq!(created.url, "https://github.com/o/r/pull/3");
    assert!(created.existing);
}

#[test]
fn publish_commits_pushes_and_creates() {
    let sb = Sandbox::new();
    let (origin, _r, wt) = setup(&sb);
    write(&wt, "work.txt", "w\n");
    let gh = fake_gh(&sb.root, "echo https://github.com/o/r/pull/9");
    let created = pr::publish_pr(&wt, &request(false), None, &config(gh)).unwrap();
    assert_eq!(created.url, "https://github.com/o/r/pull/9");
    assert_eq!(
        git(&origin, &["rev-parse", "refs/heads/feature/x"]),
        head(&wt)
    );
    assert_eq!(git(&wt, &["log", "-1", "--format=%s"]), "-Add the thing");

    // gh missing: nothing is committed or pushed.
    write(&wt, "more.txt", "m\n");
    let before = head(&wt);
    let missing = GhConfig {
        program: Some(sb.path("nope/gh")),
        ..Default::default()
    };
    assert_eq!(
        pr::publish_pr(&wt, &request(false), None, &missing)
            .unwrap_err()
            .reason(),
        ErrorReason::GhMissing
    );
    assert_eq!(head(&wt), before);
}

#[test]
fn find_gh_on_path_or_explicit() {
    let sb = Sandbox::new();
    let gh = fake_gh(&sb.root, "true");
    assert_eq!(pr::find_gh(Some(&gh)).unwrap(), gh);
    let not_exec = sb.path("plain-gh");
    std::fs::write(&not_exec, "x").unwrap();
    assert!(matches!(
        pr::find_gh(Some(&not_exec)),
        Err(Error::GhMissing)
    ));
}

/// A daemon started by launchd has a minimal PATH; gh must be found on the
/// PATH it will run with (the user's login-shell PATH), ahead of the daemon's
/// own PATH and the Homebrew fallbacks.
#[test]
fn locate_prefers_the_path_gh_runs_with() {
    let sb = Sandbox::new();
    let dir = sb.path("userbin");
    std::fs::create_dir_all(&dir).unwrap();
    let gh = fake_gh(&dir, "true");
    let cfg = GhConfig {
        env: vec![(
            "PATH".into(),
            format!("relative/dir:{}:/usr/bin", dir.join("bin").display()),
        )],
        ..Default::default()
    };
    assert_eq!(cfg.locate().unwrap(), gh);
    // An explicit program wins and must exist.
    let explicit = GhConfig {
        program: Some(sb.path("nope/gh")),
        ..cfg.clone()
    };
    assert!(matches!(explicit.locate(), Err(Error::GhMissing)));
    // Without a PATH in env it searches the daemon's PATH, then fallbacks;
    // find_gh_on with an explicit search path ignores the process PATH.
    assert_eq!(
        pr::find_gh_on(None, Some(dir.join("bin").as_os_str())).unwrap(),
        gh
    );
}
