//! `mx-bb-native`: the Multiplex native addon for the bb runtime.
//!
//! One napi-rs (v3) `cdylib` that the TypeScript loader in
//! `packages/native` (`@multiplex/native`) opens with a pure-JS fallback.
//! Every module mirrors one bb seam from `docs/multiplex/compat-contract.md`
//! §17 and keeps that seam's shapes; bb's JS code path stays the fallback
//! whenever the addon, or a module in it, is missing.
//!
//! Modules (exported JS names are camelCase of the Rust names):
//! - [`cwd`]: process cwd scan (libproc `proc_pidinfo` on macOS, `/proc` on
//!   Linux) for `experimental_killProcessesWithCwdUnder`.
//! - [`watcher`]: `notify` + `ignore` (gitignore checks without spawning
//!   `git check-ignore`).
//! - [`files`]: file index walk, nucleo fuzzy match, grep-searcher content
//!   search.
//! - [`pty`]: mx-pty: `ptySpawn` behind `TerminalPtyAdapter`, vt100 mirror. Unix only.
//! - [`git`]: gix in-process ref/rev reads, mx-git CLI helpers (Unix).
//! - [`db`]: rusqlite writer + reader pool over bb's existing schema.
//! - [`timeline`]: incremental timeline row fold.
//!
//! The Rust core of each module is plain Rust and unit-tested with
//! `cargo test -p mx-bb-native`; the napi bindings sit behind the default
//! `napi-bindings` feature.

#![cfg_attr(test, allow(dead_code))]

pub mod cwd;
pub mod db;
pub mod files;
pub mod git;
pub mod pty;
pub mod timeline;
pub mod watcher;

/// Which modules this build of the addon implements on this platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub cwd: bool,
    pub watcher: bool,
    pub files: bool,
    pub pty: bool,
    pub git: bool,
    pub db: bool,
    pub timeline: bool,
}

pub const CAPABILITIES: Capabilities = Capabilities {
    cwd: cwd::SUPPORTED,
    watcher: true,
    files: true,
    pty: pty::SUPPORTED,
    git: cfg!(unix),
    db: true,
    timeline: true,
};

/// Version of the addon (the crate version).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Version of the addon's exported API. The TypeScript loader refuses an
/// addon whose major API version differs from the one it was written for.
pub const API_VERSION: u32 = 1;

#[cfg(feature = "napi-bindings")]
mod bindings {
    use napi_derive::napi;

    #[napi(object)]
    pub struct NativeCapabilities {
        pub cwd: bool,
        pub watcher: bool,
        pub files: bool,
        pub pty: bool,
        pub git: bool,
        pub db: bool,
        pub timeline: bool,
    }

    #[napi(object)]
    pub struct NativeInfo {
        pub version: String,
        pub api_version: u32,
        pub platform: String,
        pub arch: String,
    }

    #[napi]
    pub fn native_info() -> NativeInfo {
        NativeInfo {
            version: super::VERSION.to_string(),
            api_version: super::API_VERSION,
            platform: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
        }
    }

    #[napi]
    pub fn native_capabilities() -> NativeCapabilities {
        let c = super::CAPABILITIES;
        NativeCapabilities {
            cwd: c.cwd,
            watcher: c.watcher,
            files: c.files,
            pty: c.pty,
            git: c.git,
            db: c.db,
            timeline: c.timeline,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_match_platform() {
        const { assert!(CAPABILITIES.files && CAPABILITIES.db && CAPABILITIES.timeline) };
        assert_eq!(CAPABILITIES.pty, cfg!(unix));
        assert_eq!(CAPABILITIES.git, cfg!(unix));
        assert_eq!(
            CAPABILITIES.cwd,
            cfg!(any(target_os = "macos", target_os = "linux"))
        );
        assert!(!VERSION.is_empty());
        assert_eq!(API_VERSION, 1);
    }
}
