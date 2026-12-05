//! The data dir layout (§2.1) and path safety helpers.

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// Environment variable that overrides the data dir.
pub const DATA_DIR_ENV: &str = "MULTIPLEX_DATA_DIR";

/// `~/Library/Application Support/Multiplex/` and what lives in it.
#[derive(Debug, Clone)]
pub struct Paths {
    pub data_dir: PathBuf,
}

impl Paths {
    /// `explicit` (from `--data-dir`), else `MULTIPLEX_DATA_DIR`, else the
    /// default under the home directory.
    pub fn resolve(explicit: Option<PathBuf>) -> Paths {
        let data_dir = explicit
            .or_else(|| std::env::var_os(DATA_DIR_ENV).map(PathBuf::from))
            .unwrap_or_else(|| home_dir().join("Library/Application Support/Multiplex"));
        Paths { data_dir }
    }

    pub fn db(&self) -> PathBuf {
        self.data_dir.join("multiplex.db")
    }

    pub fn socket(&self) -> PathBuf {
        self.data_dir.join("multiplexd.sock")
    }

    pub fn pidfile(&self) -> PathBuf {
        self.data_dir.join("multiplexd.pid")
    }

    pub fn logs(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn bin(&self) -> PathBuf {
        self.data_dir.join("bin")
    }

    /// Cloud sync bookkeeping (device id, revisions); never secrets.
    pub fn cloud_state(&self) -> PathBuf {
        self.data_dir.join("cloud-state.json")
    }

    /// Creates the data dir (0700), `logs/` and `bin/`.
    pub fn ensure(&self) -> std::io::Result<()> {
        for dir in [self.data_dir.clone(), self.logs(), self.bin()] {
            if !dir.exists() {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dir)?;
            }
        }
        let _ = fs::set_permissions(&self.data_dir, fs::Permissions::from_mode(0o700));
        Ok(())
    }
}

/// The user's home directory.
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            // getpwuid as a fallback when HOME is unset (LaunchAgents have it).
            unsafe {
                let pw = libc::getpwuid(libc::getuid());
                if !pw.is_null() && !(*pw).pw_dir.is_null() {
                    let c = std::ffi::CStr::from_ptr((*pw).pw_dir);
                    return PathBuf::from(c.to_string_lossy().into_owned());
                }
            }
            PathBuf::from("/")
        })
}

/// Expands a leading `~/`.
pub fn expand_home(p: &str) -> PathBuf {
    if p == "~" {
        home_dir()
    } else if let Some(rest) = p.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(p)
    }
}

/// Lexically normalizes a path (`.` and `..` resolved without touching the
/// file system). `None` when `..` would climb above the root.
pub fn normalize(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    Some(out)
}

/// The workspaces root: created if missing and canonicalized, so derived
/// paths compare equal to git's realpaths.
pub fn workspaces_root(setting: &str) -> std::io::Result<PathBuf> {
    let root = expand_home(setting);
    if !root.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("workspacesRoot must be absolute: {setting}"),
        ));
    }
    fs::create_dir_all(&root)?;
    fs::canonicalize(&root)
}

/// Whether `path` is strictly inside `root` (lexically, after normalizing).
pub fn is_inside(root: &Path, path: &Path) -> bool {
    match (normalize(root), normalize(path)) {
        (Some(r), Some(p)) => p != r && p.starts_with(&r),
        _ => false,
    }
}

/// The workspaces root a workspace at `path` lives under. That is the
/// current root when it contains `path`. Otherwise the `workspacesRoot`
/// setting changed after the workspace was made, and its root is `<root>` of
/// `<root>/<repo>/<dir>` (the layout every workspace path is created with).
/// `None` for a path that cannot be a workspace path (relative, climbing
/// with `..`, or whose derived root would be `/` or the home directory).
pub fn root_of_workspace(current: Option<&Path>, path: &Path) -> Option<PathBuf> {
    if let Some(c) = current
        && is_inside(c, path)
    {
        return Some(c.to_path_buf());
    }
    let p = normalize(path)?;
    if !p.is_absolute() {
        return None;
    }
    let root = p.parent()?.parent()?.to_path_buf();
    let home = normalize(&home_dir());
    if root.parent().is_none() || Some(&root) == home.as_ref() {
        return None;
    }
    Some(root)
}

/// A single safe path segment: no separators, no `.`/`..`, no control
/// characters, not empty.
pub fn safe_segment(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() || c == ':' {
                '-'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        "repo".to_owned()
    } else {
        trimmed
    }
}

/// Deletion safety (§2.8): refuses a path outside the workspaces root, a
/// symlink, the main checkout or one of its ancestors.
pub fn check_deletable(root: &Path, main_checkout: &Path, path: &Path) -> Result<(), String> {
    if !is_inside(root, path) {
        return Err(format!(
            "{} is outside the workspaces root {}",
            path.display(),
            root.display()
        ));
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(format!("{} is a symlink", path.display()));
    }
    let main = normalize(main_checkout).unwrap_or_else(|| main_checkout.to_path_buf());
    let p = normalize(path).unwrap_or_else(|| path.to_path_buf());
    if main == p || main.starts_with(&p) {
        return Err(format!(
            "{} is the main checkout or one of its ancestors",
            path.display()
        ));
    }
    // A canonical spelling could still alias the main checkout.
    if let (Ok(cm), Ok(cp)) = (fs::canonicalize(&main), fs::canonicalize(&p))
        && (cm == cp || cm.starts_with(&cp))
    {
        return Err(format!(
            "{} resolves to the main checkout or one of its ancestors",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_and_containment() {
        assert_eq!(
            normalize(Path::new("/a/b/../c/./d")).unwrap(),
            PathBuf::from("/a/c/d")
        );
        assert!(normalize(Path::new("/..")).is_none());
        assert!(is_inside(Path::new("/w"), Path::new("/w/r/x")));
        assert!(!is_inside(Path::new("/w"), Path::new("/w")));
        assert!(!is_inside(Path::new("/w"), Path::new("/w/../etc")));
        assert!(!is_inside(Path::new("/w"), Path::new("/wx/a")));
    }

    #[test]
    fn workspace_roots() {
        let cur = Path::new("/new/root");
        // Under the current root: that root.
        assert_eq!(
            root_of_workspace(Some(cur), Path::new("/new/root/app/lisbon")),
            Some(PathBuf::from("/new/root"))
        );
        // Made under an older root: derived from the path's layout.
        assert_eq!(
            root_of_workspace(Some(cur), Path::new("/old/ws/app/lisbon")),
            Some(PathBuf::from("/old/ws"))
        );
        assert_eq!(
            root_of_workspace(None, Path::new("/old/ws/app/x/../lisbon")),
            Some(PathBuf::from("/old/ws"))
        );
        assert_eq!(root_of_workspace(Some(cur), Path::new("/app/lisbon")), None);
        assert_eq!(root_of_workspace(None, Path::new("rel/app/lisbon")), None);
        assert_eq!(root_of_workspace(None, Path::new("/..")), None);
        let home = home_dir();
        assert_eq!(root_of_workspace(None, &home.join("app/lisbon")), None);
    }

    #[test]
    fn segments() {
        assert_eq!(safe_segment("my/repo"), "my-repo");
        assert_eq!(safe_segment(".."), "repo");
        assert_eq!(safe_segment(" app "), "app");
    }

    #[test]
    fn deletion_safety() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let main = tmp.path().join("main");
        fs::create_dir_all(root.join("r/ws")).unwrap();
        fs::create_dir_all(&main).unwrap();
        assert!(check_deletable(&root, &main, &root.join("r/ws")).is_ok());
        assert!(check_deletable(&root, &main, &main).is_err());
        assert!(check_deletable(&root, &main, &root).is_err());
        assert!(check_deletable(&root, &main, Path::new("/etc")).is_err());
        std::os::unix::fs::symlink(&main, root.join("r/link")).unwrap();
        assert!(check_deletable(&root, &main, &root.join("r/link")).is_err());
        // The main checkout living inside the root is protected, as are its ancestors.
        let inner_main = root.join("r/main");
        fs::create_dir_all(&inner_main).unwrap();
        assert!(check_deletable(&root, &inner_main, &root.join("r")).is_err());
    }
}
