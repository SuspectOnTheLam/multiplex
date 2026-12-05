//! Git reads (hot path H3).
//!
//! Target seam: the `bb--git` host entry RPC outputs (`plugins/git/
//! rpc-contract.ts`) and `@bb/host-workspace` reads. Ref/rev/HEAD reads go
//! in-process through gix (no `git` process); everything else keeps the git
//! CLI through mx-git (Unix) or bb's runner, with bb's admission
//! priorities. Third-party plugins keep `experimental_runVcsProcess`.
//!
//! JS API:
//! - `gitHeadInfo(path): GitHeadInfo` (gix discover from any path inside
//!   the work tree)
//! - `gitRevParse(path, rev): string | null` (gix `rev_parse_single`)
//! - `gitToplevel(path): string` (mx-git; Unix only)
//! - `gitRead(cwd, args, input?): Promise<{ stdout, exitCode } | null>`: the
//!   exact stdout and exit code of `git <args>` for the read-only shapes
//!   listed in [`read`], or `null` to run the git CLI instead (the JS wrapper
//!   `readGitNative` in `@multiplex/native` and bb's runners do that).
//!
//! Not served in-process (they stay on the git CLI, byte-identical by
//! construction): `status`, `diff`/`show` numstat and patches, `hash-object`
//! of work-tree files (clean filters), `log`, writes.

use std::path::{Path, PathBuf};

pub mod read;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadInfo {
    /// Full object id of HEAD, or `None` on an unborn branch.
    pub head_oid: Option<String>,
    /// Short branch name (`main`), or `None` when detached.
    pub branch: Option<String>,
    pub detached: bool,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub work_dir: Option<PathBuf>,
}

fn open(path: &Path) -> Result<gix::Repository, String> {
    gix::discover(path).map_err(|e| e.to_string())
}

pub fn head_info(path: &Path) -> Result<HeadInfo, String> {
    let repo = open(path)?;
    let head = repo.head().map_err(|e| e.to_string())?;
    let detached = head.is_detached();
    let branch = head.referent_name().map(|name| name.shorten().to_string());
    let head_oid = repo.head_id().ok().map(|id| id.to_string());
    Ok(HeadInfo {
        head_oid,
        branch,
        detached,
        git_dir: repo.git_dir().to_path_buf(),
        common_dir: repo.common_dir().to_path_buf(),
        work_dir: repo.workdir().map(Path::to_path_buf),
    })
}

/// Object id `rev` resolves to, or `None` when it does not resolve.
pub fn rev_parse(path: &Path, rev: &str) -> Result<Option<String>, String> {
    let repo = open(path)?;
    Ok(repo.rev_parse_single(rev).ok().map(|id| id.to_string()))
}

#[cfg(unix)]
pub fn toplevel(path: &Path) -> Result<PathBuf, String> {
    mx_git::repo::toplevel(path).map_err(|e| e.to_string())
}

#[cfg(feature = "napi-bindings")]
mod bindings {
    use napi::bindgen_prelude::*;
    use napi_derive::napi;
    use std::path::Path;

    #[napi(object)]
    pub struct GitHeadInfo {
        pub head_oid: Option<String>,
        pub branch: Option<String>,
        pub detached: bool,
        pub git_dir: String,
        pub common_dir: String,
        pub work_dir: Option<String>,
    }

    #[napi]
    pub fn git_head_info(path: String) -> Result<GitHeadInfo> {
        let info = super::head_info(Path::new(&path)).map_err(Error::from_reason)?;
        Ok(GitHeadInfo {
            head_oid: info.head_oid,
            branch: info.branch,
            detached: info.detached,
            git_dir: info.git_dir.to_string_lossy().into_owned(),
            common_dir: info.common_dir.to_string_lossy().into_owned(),
            work_dir: info.work_dir.map(|p| p.to_string_lossy().into_owned()),
        })
    }

    #[napi]
    pub fn git_rev_parse(path: String, rev: String) -> Result<Option<String>> {
        super::rev_parse(Path::new(&path), &rev).map_err(Error::from_reason)
    }

    #[napi(object)]
    pub struct GitReadOutput {
        pub stdout: String,
        pub exit_code: i32,
    }

    pub struct GitReadTask {
        cwd: String,
        args: Vec<String>,
        input: Option<String>,
    }

    impl Task for GitReadTask {
        type Output = Option<super::read::ReadOutput>;
        type JsValue = Option<GitReadOutput>;

        fn compute(&mut self) -> Result<Self::Output> {
            let args: Vec<&str> = self.args.iter().map(String::as_str).collect();
            Ok(super::read::read(
                Path::new(&self.cwd),
                &args,
                self.input.as_deref(),
            ))
        }

        fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
            Ok(output.map(|out| GitReadOutput {
                stdout: out.stdout,
                exit_code: out.exit_code,
            }))
        }
    }

    #[napi(ts_return_type = "Promise<GitReadOutput | null>")]
    pub fn git_read(
        cwd: String,
        args: Vec<String>,
        input: Option<String>,
    ) -> AsyncTask<GitReadTask> {
        AsyncTask::new(GitReadTask { cwd, args, input })
    }

    #[napi]
    pub fn git_read_sync(
        cwd: String,
        args: Vec<String>,
        input: Option<String>,
    ) -> Option<GitReadOutput> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        super::read::read(Path::new(&cwd), &args, input.as_deref()).map(|out| GitReadOutput {
            stdout: out.stdout,
            exit_code: out.exit_code,
        })
    }

    #[cfg(unix)]
    #[napi]
    pub fn git_toplevel(path: String) -> Result<String> {
        super::toplevel(Path::new(&path))
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(Error::from_reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn reads_head_and_revs_like_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        let unborn = head_info(root).unwrap();
        assert_eq!(unborn.head_oid, None);
        assert_eq!(unborn.branch.as_deref(), Some("main"));

        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(root, &["add", "a.txt"]);
        git(root, &["commit", "-q", "-m", "one"]);
        let expected = git(root, &["rev-parse", "HEAD"]);
        std::fs::create_dir_all(root.join("sub")).unwrap();

        let info = head_info(&root.join("sub")).unwrap();
        assert_eq!(info.head_oid.as_deref(), Some(expected.as_str()));
        assert_eq!(info.branch.as_deref(), Some("main"));
        assert!(!info.detached);
        assert_eq!(
            rev_parse(root, "HEAD").unwrap().as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            rev_parse(root, "main").unwrap().as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(rev_parse(root, "no-such-branch").unwrap(), None);

        git(root, &["checkout", "-q", "--detach"]);
        let detached = head_info(root).unwrap();
        assert!(detached.detached);
        assert_eq!(detached.branch, None);

        #[cfg(unix)]
        assert_eq!(
            std::fs::canonicalize(toplevel(&root.join("sub")).unwrap()).unwrap(),
            std::fs::canonicalize(root).unwrap()
        );
        assert!(head_info(&std::env::temp_dir().join("mx-bb-native-no-repo-here")).is_err());
    }
}
