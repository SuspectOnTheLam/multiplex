//! Sets `MXD_BUILD_ID` (protocols.md §5.1, m3-parity F8):
//! `"<pkg version>+<git short sha>[.dirty]-<unix build seconds>"`, or
//! `$MULTIPLEX_BUILD_ID` when set. The app compares it with the running
//! daemon's `hello.buildId` to replace an older daemon.
//!
//! The script reruns whenever the daemon's or its crates' sources change, so
//! every build of different code gets a new id.

use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
    println!("cargo:rerun-if-env-changed=MULTIPLEX_BUILD_ID");
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    let manifest = Path::new(&manifest);
    let crates = manifest.parent().unwrap_or(manifest);
    let root = crates.parent().unwrap_or(crates);
    for dir in ["mxd", "mx-proto", "mx-store", "mx-git", "mx-pty"] {
        let src = crates.join(dir).join("src");
        if src.is_dir() {
            println!("cargo:rerun-if-changed={}", src.display());
        }
        let manifest = crates.join(dir).join("Cargo.toml");
        if manifest.is_file() {
            println!("cargo:rerun-if-changed={}", manifest.display());
        }
    }
    let migrations = crates.join("mx-store").join("migrations");
    if migrations.is_dir() {
        println!("cargo:rerun-if-changed={}", migrations.display());
    }
    for f in [".git/HEAD", ".git/index"] {
        let p = root.join(f);
        if p.exists() {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }

    let id = match std::env::var("MULTIPLEX_BUILD_ID") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_owned(),
        _ => {
            let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
            let sha =
                git(root, &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "nogit".into());
            let dirty = git(
                root,
                &[
                    "status",
                    "--porcelain",
                    "--untracked-files=no",
                    "--",
                    "crates",
                    "sidecar",
                ],
            )
            .is_some_and(|s| !s.is_empty());
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!(
                "{version}+{sha}{}-{secs}",
                if dirty { ".dirty" } else { "" }
            )
        }
    };
    println!("cargo:rustc-env=MXD_BUILD_ID={id}");
}
