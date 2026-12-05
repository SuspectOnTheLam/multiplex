//! "Files to copy" into a new worktree (protocols.md §2.3 `filesToCopy`, §2.8 step 4).
//!
//! Which patterns: `.worktreeinclude` in the main checkout if it has any,
//! else the repo's `filesToCopy` globs, else `[".env*"]`. Patterns use
//! gitignore syntax.
//!
//! Which files: only untracked, ignored files of the main checkout, as listed
//! by `git ls-files --others --ignored --exclude-standard --directory`.
//! Directories ignored as a whole (like `node_modules/`) are copied entirely
//! when a pattern names the directory, and searched only when an anchored
//! pattern (one containing a `/`) could match inside them.
//!
//! Copies keep the file mode and modification time, recreate symlinks as
//! symlinks, and never overwrite anything that exists at the destination.

use std::collections::BTreeSet;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path};

use crate::cmd::{Cmd, split_nul};
use crate::error::{Error, IoContext, Result};
use crate::pattern::PatternSet;

/// The file in the main checkout that overrides the `filesToCopy` setting.
pub const WORKTREE_INCLUDE: &str = ".worktreeinclude";

/// Used when neither `.worktreeinclude` nor the setting has patterns.
pub const DEFAULT_FILES_TO_COPY: &[&str] = &[".env*"];

/// Where the patterns came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternSource {
    WorktreeInclude,
    Settings,
    Default,
}

/// What [`copy_files`] did. Paths are relative to the checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyReport {
    pub source: PatternSource,
    pub copied: Vec<String>,
    /// Already present at the destination (never overwritten), or unsafe to
    /// write (a parent is a symlink leading out of the worktree).
    pub skipped: Vec<String>,
}

/// The effective patterns for a main checkout and the repo's globs.
pub fn effective_patterns(main: &Path, globs: &[String]) -> Result<(PatternSource, PatternSet)> {
    let include = main.join(WORKTREE_INCLUDE);
    match fs::read_to_string(&include) {
        Ok(text) => {
            let set = PatternSet::parse(&text);
            if !set.is_empty() {
                return Ok((PatternSource::WorktreeInclude, set));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::io(format!("reading {}", include.display()), e)),
    }
    let set = PatternSet::from_globs(globs);
    if !set.is_empty() {
        return Ok((PatternSource::Settings, set));
    }
    Ok((
        PatternSource::Default,
        PatternSet::from_globs(DEFAULT_FILES_TO_COPY),
    ))
}

/// The files that would be copied, relative to `main`, sorted.
pub fn list_files_to_copy(main: &Path, globs: &[String]) -> Result<(PatternSource, Vec<String>)> {
    let (source, set) = effective_patterns(main, globs)?;
    let out = Cmd::git(main)
        .args([
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ])
        .run()?;
    let mut files = BTreeSet::new();
    for entry in split_nul(&out) {
        if !is_safe_relative(&entry) {
            continue;
        }
        match entry.strip_suffix('/') {
            Some(dir) => collect_dir(main, dir, &set, &mut files)?,
            None => {
                if set.matches(&entry, false) {
                    files.insert(entry);
                }
            }
        }
    }
    Ok((source, files.into_iter().collect()))
}

/// Visit an ignored directory: take everything when it matches, search it
/// when an anchored pattern could match inside, else skip it.
fn collect_dir(main: &Path, dir: &str, set: &PatternSet, out: &mut BTreeSet<String>) -> Result<()> {
    if Path::new(dir).file_name().is_some_and(|n| n == ".git") {
        return Ok(());
    }
    if set.matches(dir, true) {
        return walk(main, dir, out);
    }
    if set.could_match_inside(dir) {
        let abs = main.join(dir);
        let entries = match fs::read_dir(&abs) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Error::io(format!("reading {}", abs.display()), e)),
        };
        for entry in entries {
            let entry = entry.ctx(|| format!("reading {}", abs.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = format!("{dir}/{name}");
            let kind = entry.file_type().ctx(|| format!("inspecting {rel}"))?;
            if kind.is_dir() {
                collect_dir(main, &rel, set, out)?;
            } else if set.matches(&rel, false) {
                out.insert(rel);
            }
        }
    }
    Ok(())
}

/// Add every file under `dir` (symlinks included, not followed; nested `.git` skipped).
fn walk(main: &Path, dir: &str, out: &mut BTreeSet<String>) -> Result<()> {
    let abs = main.join(dir);
    let entries = match fs::read_dir(&abs) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io(format!("reading {}", abs.display()), e)),
    };
    for entry in entries {
        let entry = entry.ctx(|| format!("reading {}", abs.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let rel = format!("{dir}/{name}");
        let kind = entry.file_type().ctx(|| format!("inspecting {rel}"))?;
        if kind.is_dir() {
            walk(main, &rel, out)?;
        } else {
            out.insert(rel);
        }
    }
    Ok(())
}

fn is_safe_relative(rel: &str) -> bool {
    !rel.is_empty()
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Copy the files to copy from the main checkout into a new worktree.
/// Existing destination files are never overwritten.
pub fn copy_files(main: &Path, dest: &Path, globs: &[String]) -> Result<CopyReport> {
    let (source, files) = list_files_to_copy(main, globs)?;
    let dest_root = fs::canonicalize(dest).ctx(|| format!("resolving {}", dest.display()))?;
    let mut report = CopyReport {
        source,
        copied: Vec::new(),
        skipped: Vec::new(),
    };
    for rel in files {
        let src = main.join(&rel);
        let dst = dest_root.join(&rel);
        if fs::symlink_metadata(&dst).is_ok() {
            report.skipped.push(rel);
            continue;
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).ctx(|| format!("creating {}", parent.display()))?;
            // A tracked symlink in the worktree must not lead the copy elsewhere.
            let real_parent =
                fs::canonicalize(parent).ctx(|| format!("resolving {}", parent.display()))?;
            if !real_parent.starts_with(&dest_root) {
                report.skipped.push(rel);
                continue;
            }
        }
        if copy_one(&src, &dst)? {
            report.copied.push(rel);
        } else {
            report.skipped.push(rel);
        }
    }
    Ok(report)
}

/// Copy one file or symlink, keeping mode and times. Returns false when the
/// destination appeared meanwhile or the source vanished or is not a regular
/// file or symlink.
fn copy_one(src: &Path, dst: &Path) -> Result<bool> {
    let meta = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(Error::io(format!("inspecting {}", src.display()), e)),
    };
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = fs::read_link(src).ctx(|| format!("reading link {}", src.display()))?;
        return match std::os::unix::fs::symlink(&target, dst) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(Error::io(format!("creating link {}", dst.display()), e)),
        };
    }
    if !ft.is_file() {
        return Ok(false);
    }
    let mode = meta.permissions().mode() & 0o7777;
    let mut input = File::open(src).ctx(|| format!("opening {}", src.display()))?;
    let mut output = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(dst)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(Error::io(format!("creating {}", dst.display()), e)),
    };
    io::copy(&mut input, &mut output)
        .ctx(|| format!("copying {} to {}", src.display(), dst.display()))?;
    // The umask may have narrowed the mode at creation.
    output
        .set_permissions(fs::Permissions::from_mode(mode))
        .ctx(|| format!("setting mode on {}", dst.display()))?;
    let mut times = FileTimes::new();
    if let Ok(m) = meta.modified() {
        times = times.set_modified(m);
    }
    if let Ok(a) = meta.accessed() {
        times = times.set_accessed(a);
    }
    output
        .set_times(times)
        .ctx(|| format!("setting times on {}", dst.display()))?;
    Ok(true)
}
