mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, SystemTime};

use common::*;
use mx_git::copy::{self, PatternSource};
use mx_git::worktree;

fn setup() -> (Sandbox, std::path::PathBuf, std::path::PathBuf) {
    let sb = Sandbox::new();
    let r = sb.repo("r");
    write(&r, ".env.example", "TEMPLATE=1\n");
    write(&r, "packages/api/.gitkeep", "");
    commit_all(&r, "tracked env example");
    let wt = sb.path("wt");
    worktree::add_worktree(&r, &wt, "w", "HEAD").unwrap();
    (sb, r, wt)
}

#[test]
fn default_copies_ignored_env_files_only() {
    let (_sb, r, wt) = setup();
    write(&r, ".env", "SECRET=1\n");
    write(&r, ".env.local", "LOCAL=1\n");
    write(&r, "packages/api/.env.development", "API=1\n");
    write(&r, "node_modules/pkg/.env", "inside ignored dir\n");
    write(&r, "debug.log", "ignored but not matching\n");
    write(&r, ".envrc", "untracked, ignored by .env*\n");

    let (source, list) = copy::list_files_to_copy(&r, &[]).unwrap();
    assert_eq!(source, PatternSource::Default);
    assert_eq!(
        list,
        [
            ".env",
            ".env.local",
            ".envrc",
            "packages/api/.env.development"
        ]
    );

    let report = copy::copy_files(&r, &wt, &[]).unwrap();
    assert_eq!(report.copied, list);
    assert!(report.skipped.is_empty());
    assert_eq!(read(&wt, ".env"), "SECRET=1\n");
    assert_eq!(read(&wt, "packages/api/.env.development"), "API=1\n");
    assert!(!exists(&wt, "node_modules"));
    assert!(!exists(&wt, "debug.log"));
    assert_eq!(
        read(&wt, ".env.example"),
        "TEMPLATE=1\n",
        "tracked file comes from git, untouched"
    );
}

#[test]
fn untracked_but_not_ignored_matches_are_not_copied() {
    let (_sb, r, wt) = setup();
    write(&r, "settings.local.json", "{}\n");
    let report = copy::copy_files(&r, &wt, &["*.local.json".to_string()]).unwrap();
    assert_eq!(report.source, PatternSource::Settings);
    assert!(report.copied.is_empty());
    assert!(!exists(&wt, "settings.local.json"));
}

#[test]
fn never_overwrites_and_keeps_mode_and_mtime() {
    let (_sb, r, wt) = setup();
    write(&r, ".env", "FROM_MAIN=1\n");
    write(&r, ".env.tool", "#!/bin/sh\n");
    fs::set_permissions(r.join(".env.tool"), fs::Permissions::from_mode(0o750)).unwrap();
    let old = SystemTime::now() - Duration::from_secs(86_400 * 3);
    fs::File::options()
        .write(true)
        .open(r.join(".env.tool"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    write(&wt, ".env", "ALREADY_HERE=1\n");

    let report = copy::copy_files(&r, &wt, &[]).unwrap();
    assert_eq!(report.skipped, [".env"]);
    assert_eq!(report.copied, [".env.tool"]);
    assert_eq!(read(&wt, ".env"), "ALREADY_HERE=1\n");
    let meta = fs::metadata(wt.join(".env.tool")).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o750);
    let mtime = meta.modified().unwrap();
    let delta = mtime.duration_since(old).unwrap_or_else(|e| e.duration());
    assert!(delta < Duration::from_secs(1), "mtime kept");

    // Running again copies nothing new.
    let again = copy::copy_files(&r, &wt, &[]).unwrap();
    assert!(again.copied.is_empty());
    assert_eq!(again.skipped, [".env", ".env.tool"]);
}

#[test]
fn settings_globs_and_ignored_directories() {
    let (_sb, r, wt) = setup();
    write(
        &r,
        ".gitignore",
        "*.log\nnode_modules/\n.env*\n!.env.example\nbuild/\nconfig/\n.cache/\n",
    );
    commit_all(&r, "ignore more");
    write(&r, "config/local.json", "{\"a\":1}\n");
    write(&r, "config/other.json", "{}\n");
    write(&r, ".cache/a/b.bin", "bin");
    write(&r, "build/out.js", "x");
    write(&r, ".env", "not selected by these globs\n");
    std::os::unix::fs::symlink("config/local.json", r.join("config/link.json")).unwrap();

    let globs = vec![
        "/config/local.json".to_string(),
        "config/link.json".to_string(),
        ".cache/".to_string(),
    ];
    let (source, list) = copy::list_files_to_copy(&r, &globs).unwrap();
    assert_eq!(source, PatternSource::Settings);
    assert_eq!(
        list,
        [".cache/a/b.bin", "config/link.json", "config/local.json"]
    );
    copy::copy_files(&r, &wt, &globs).unwrap();
    assert_eq!(read(&wt, "config/local.json"), "{\"a\":1}\n");
    assert_eq!(
        fs::read_link(wt.join("config/link.json")).unwrap().to_str(),
        Some("config/local.json")
    );
    assert!(!exists(&wt, "config/other.json"));
    assert!(!exists(&wt, "build"));
    assert!(!exists(&wt, ".env"));
}

#[test]
fn worktreeinclude_wins() {
    let (_sb, r, wt) = setup();
    write(&r, ".worktreeinclude", "# copy these\n.env.local\n");
    write(&r, ".env", "no\n");
    write(&r, ".env.local", "yes\n");
    let report = copy::copy_files(&r, &wt, &[".env".to_string()]).unwrap();
    assert_eq!(report.source, PatternSource::WorktreeInclude);
    assert_eq!(report.copied, [".env.local"]);

    // An include file with only comments falls back to the settings.
    write(&r, ".worktreeinclude", "# nothing\n\n");
    let (source, list) = copy::list_files_to_copy(&r, &[".env".to_string()]).unwrap();
    assert_eq!(source, PatternSource::Settings);
    assert_eq!(list, [".env"]);
}

#[test]
fn does_not_write_through_a_symlinked_directory() {
    let (sb, r, wt) = setup();
    write(&r, "linked/.env", "secret\n");
    // In the worktree, "linked" is a symlink leading outside it.
    fs::create_dir_all(sb.path("outside")).unwrap();
    std::os::unix::fs::symlink(sb.path("outside"), wt.join("linked")).unwrap();
    let report = copy::copy_files(&r, &wt, &[]).unwrap();
    assert_eq!(report.skipped, ["linked/.env"]);
    assert!(!sb.path("outside/.env").exists());
}
