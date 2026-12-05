//! Creating log files inside a worktree without following symlinks.
//!
//! Script logs live in `<worktree>/.multiplex/tmp/`, a place agents and repo
//! scripts can write to. A planted symlink (`.multiplex/tmp` → elsewhere, or
//! `setup-<ts>.log` → a user file) must never make the daemon create or
//! truncate files outside the worktree (§2.8 path safety). So:
//!
//! - The PTY's cwd (the worktree) is the trust root. It is opened normally;
//!   symlinks above it (for example `/tmp` → `/private/tmp`) are fine.
//! - Every directory below the root is created with `mkdirat` and opened with
//!   `O_NOFOLLOW | O_DIRECTORY`, one component at a time, relative to the
//!   previous one. A symlink anywhere fails the open: there is no
//!   check-then-use window.
//! - The file is created with `O_CREAT | O_EXCL | O_NOFOLLOW`: an existing
//!   entry (symlink, hard link, regular file) is never opened or truncated.
//! - `..` components are rejected outright.
//!
//! A log path that is not inside the cwd belongs to the daemon (for example
//! its data directory): its parent directories are created as usual, and
//! only the file itself gets `O_EXCL | O_NOFOLLOW`.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use crate::error::{PtyError, Result};

/// Mode for created directories (before the umask), like `create_dir_all`.
const DIR_MODE: libc::mode_t = 0o777;
/// Logs can hold secrets a setup script printed: owner only.
const FILE_MODE: libc::c_uint = 0o600;

fn invalid(path: &Path, reason: impl Into<String>) -> PtyError {
    PtyError::InvalidLogPath {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

fn c_name(path: &Path, name: &std::ffi::OsStr) -> Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| invalid(path, "contains a NUL byte"))
}

/// Opens `dir` as a directory fd, following symlinks (trusted location).
fn open_dir(dir: &Path) -> io::Result<OwnedFd> {
    let c = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    // SAFETY: c is a valid NUL-terminated string; flags are plain open flags.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a freshly opened descriptor we own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Creates (if needed) and opens directory `name` inside `parent`, refusing
/// to follow a symlink.
fn open_subdir(parent: &OwnedFd, name: &CString, full: &Path) -> Result<OwnedFd> {
    // SAFETY: parent is an open directory fd; name is NUL-terminated.
    let made = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), DIR_MODE) };
    if made != 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EEXIST) {
            return Err(PtyError::Io(e));
        }
    }
    // SAFETY: as above; O_NOFOLLOW makes a symlink fail with ELOOP, and
    // O_DIRECTORY makes anything but a directory fail with ENOTDIR.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let e = io::Error::last_os_error();
        return Err(match e.raw_os_error() {
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => invalid(
                full,
                format!("{} is a symlink or not a directory", name.to_string_lossy()),
            ),
            _ => PtyError::Io(e),
        });
    }
    // SAFETY: fd is a freshly opened descriptor we own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Creates file `name` in `dir`; fails if anything already has that name.
fn create_file(dir: &OwnedFd, name: &CString, full: &Path) -> Result<File> {
    // SAFETY: dir is an open directory fd; name is NUL-terminated; the mode
    // argument is required with O_CREAT.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            FILE_MODE,
        )
    };
    if fd < 0 {
        let e = io::Error::last_os_error();
        return Err(match e.raw_os_error() {
            Some(libc::EEXIST) | Some(libc::ELOOP) => invalid(full, "the log file already exists"),
            _ => PtyError::Io(e),
        });
    }
    // SAFETY: fd is a freshly opened descriptor we own.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Splits `path` into (trusted base, relative rest) when it lies inside
/// `root`. Tries the literal prefix first, then the shallowest ancestor of
/// `path` that resolves to the same directory as `root` (so `/tmp/w/x` is
/// recognised as inside `/private/tmp/w`). Ancestors are tried top-down, so
/// a symlink planted below the root can never become the base.
fn split_under_root(path: &Path, root: &Path) -> Option<(PathBuf, PathBuf)> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Some((root.to_path_buf(), rel.to_path_buf()));
    }
    let canon_root = root.canonicalize().ok()?;
    let ancestors: Vec<&Path> = path.ancestors().skip(1).collect();
    for anc in ancestors.into_iter().rev() {
        if anc.as_os_str().is_empty() {
            continue;
        }
        if anc.canonicalize().ok().as_deref() == Some(canon_root.as_path()) {
            let rel = path.strip_prefix(anc).ok()?;
            return Some((anc.to_path_buf(), rel.to_path_buf()));
        }
    }
    None
}

/// Creates a new log file at `path` (relative paths are taken relative to
/// `root`). See the module docs for the rules.
pub(crate) fn create_log_file(path: &Path, root: &Path) -> Result<File> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(invalid(&path, "must not contain `..`"));
    }
    let Some(file_name) = path.file_name() else {
        return Err(invalid(&path, "has no file name"));
    };
    let file_name = c_name(&path, file_name)?;

    let (base, dirs): (PathBuf, Vec<CString>) = match split_under_root(&path, root) {
        Some((base, rel)) => {
            let parent = rel.parent().unwrap_or(Path::new(""));
            let mut dirs = Vec::new();
            for c in parent.components() {
                match c {
                    Component::Normal(name) => dirs.push(c_name(&path, name)?),
                    Component::CurDir => {}
                    _ => return Err(invalid(&path, "unexpected path component")),
                }
            }
            (base, dirs)
        }
        None => {
            // Outside the worktree: a daemon-owned location.
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .ok_or_else(|| invalid(&path, "has no parent directory"))?;
            std::fs::create_dir_all(parent)?;
            (parent.to_path_buf(), Vec::new())
        }
    };

    let mut dir = open_dir(&base)?;
    for name in &dirs {
        dir = open_subdir(&dir, name, &path)?;
    }
    create_file(&dir, &file_name, &path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tmp(tag: &str) -> Tmp {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mx-pty-log-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Tmp(dir)
    }

    #[test]
    fn creates_missing_dirs_below_root() {
        let t = tmp("ok");
        let wt = t.0.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let log = wt.join(".multiplex/tmp/setup-1.log");
        let mut f = create_log_file(&log, &wt).unwrap();
        f.write_all(b"hi").unwrap();
        drop(f);
        assert_eq!(std::fs::read(&log).unwrap(), b"hi");
        let mode = std::fs::metadata(&log).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Existing dirs are fine; an existing file is not.
        assert!(create_log_file(&wt.join(".multiplex/tmp/setup-2.log"), &wt).is_ok());
        assert!(matches!(
            create_log_file(&log, &wt),
            Err(PtyError::InvalidLogPath { .. })
        ));
        assert_eq!(std::fs::read(&log).unwrap(), b"hi");
    }

    #[test]
    fn refuses_symlinked_file() {
        let t = tmp("file");
        let wt = t.0.join("wt");
        std::fs::create_dir_all(wt.join(".multiplex/tmp")).unwrap();
        let victim = t.0.join("victim.txt");
        std::fs::write(&victim, "IMPORTANT").unwrap();
        let log = wt.join(".multiplex/tmp/setup-42.log");
        symlink(&victim, &log).unwrap();
        assert!(matches!(
            create_log_file(&log, &wt),
            Err(PtyError::InvalidLogPath { .. })
        ));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "IMPORTANT");
        // A dangling symlink is refused too (nothing gets created through it).
        let dangling = wt.join(".multiplex/tmp/setup-43.log");
        let target = t.0.join("created-through-link");
        symlink(&target, &dangling).unwrap();
        assert!(create_log_file(&dangling, &wt).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn refuses_hard_linked_file() {
        let t = tmp("hard");
        let wt = t.0.join("wt");
        std::fs::create_dir_all(wt.join(".multiplex/tmp")).unwrap();
        let victim = t.0.join("victim.txt");
        std::fs::write(&victim, "IMPORTANT").unwrap();
        let log = wt.join(".multiplex/tmp/setup-1.log");
        std::fs::hard_link(&victim, &log).unwrap();
        assert!(create_log_file(&log, &wt).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "IMPORTANT");
    }

    #[test]
    fn refuses_symlinked_directories() {
        let t = tmp("dir");
        let wt = t.0.join("wt");
        let outside = t.0.join("outside");
        std::fs::create_dir_all(wt.join(".multiplex")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        // `.multiplex/tmp` → outside
        symlink(&outside, wt.join(".multiplex/tmp")).unwrap();
        let log = wt.join(".multiplex/tmp/setup-1.log");
        assert!(matches!(
            create_log_file(&log, &wt),
            Err(PtyError::InvalidLogPath { .. })
        ));
        assert!(!outside.join("setup-1.log").exists());

        // `.multiplex` → outside
        let wt2 = t.0.join("wt2");
        std::fs::create_dir_all(&wt2).unwrap();
        symlink(&outside, wt2.join(".multiplex")).unwrap();
        let log = wt2.join(".multiplex/tmp/setup-1.log");
        assert!(create_log_file(&log, &wt2).is_err());
        assert!(!outside.join("tmp").exists());

        // A regular file in place of a directory.
        let wt3 = t.0.join("wt3");
        std::fs::create_dir_all(&wt3).unwrap();
        std::fs::write(wt3.join(".multiplex"), "").unwrap();
        assert!(create_log_file(&wt3.join(".multiplex/tmp/x.log"), &wt3).is_err());
    }

    #[test]
    fn refuses_parent_components() {
        let t = tmp("dotdot");
        let wt = t.0.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let log = wt.join(".multiplex/tmp/../../../x.log");
        assert!(matches!(
            create_log_file(&log, &wt),
            Err(PtyError::InvalidLogPath { .. })
        ));
        assert!(!t.0.join("x.log").exists());
    }

    #[test]
    fn root_given_through_a_symlink() {
        // The root itself may be reached through a symlink (like /tmp on
        // macOS); the log path may use the other spelling.
        let t = tmp("alias");
        let real = t.0.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let alias = t.0.join("alias");
        symlink(&real, &alias).unwrap();
        let log = alias.join(".multiplex/tmp/a.log");
        create_log_file(&log, &real).unwrap();
        assert!(real.join(".multiplex/tmp/a.log").is_file());
        // ...and below the aliased root, symlinks are still refused.
        std::fs::create_dir_all(t.0.join("outside")).unwrap();
        symlink(t.0.join("outside"), real.join("evil")).unwrap();
        assert!(create_log_file(&alias.join("evil/b.log"), &real).is_err());
        assert!(!t.0.join("outside/b.log").exists());
    }

    #[test]
    fn relative_paths_and_outside_paths() {
        let t = tmp("rel");
        let wt = t.0.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        create_log_file(Path::new("logs/r.log"), &wt).unwrap();
        assert!(wt.join("logs/r.log").is_file());
        // Outside the root (daemon-owned): parents are created as usual.
        let out = t.0.join("daemon/logs/o.log");
        create_log_file(&out, &wt).unwrap();
        assert!(out.is_file());
        // The file itself still never follows a symlink.
        let victim = t.0.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let link = t.0.join("daemon/logs/l.log");
        symlink(&victim, &link).unwrap();
        assert!(create_log_file(&link, &wt).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    }
}
