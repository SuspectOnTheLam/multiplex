//! `multiplexd`: the Multiplex daemon (docs/protocols.md §2, §3, §4).
//!
//! One binary, two modes:
//! - `multiplexd serve [--detach] [--data-dir DIR]` runs the per-user daemon:
//!   a JSON-RPC server on a 0600 Unix socket ([`server`]), the SQLite store
//!   (mx-store), workspaces and their lifecycle ([`workspace`]), agent
//!   sessions ([`session`]) driven through the supervised `mx-agent` sidecar
//!   ([`sidecar`]), PTYs (mx-pty), checkpoints and diffs (mx-git), and the
//!   cloud account, sync and uplink ([`cloud`]).
//! - `multiplexd cli ...` (also when invoked as `multiplex`) talks to the
//!   daemon's socket ([`cli`], [`client`]).
//! - `multiplexd build-id` prints [`BUILD_ID`].
//!
//! M3 additions live in [`m3`], one module per workstream.

pub mod cities;
pub mod cli;
pub mod client;
pub mod cloud;
pub mod daemon;
pub mod error;
pub mod hub;
pub mod logging;
pub mod m2;
pub mod m3;
pub mod m4;
pub mod naming;
pub mod paths;
pub mod pty;
pub mod scriptenv;
pub mod serve;
pub mod server;
pub mod session;
pub mod shellenv;
pub mod sidecar;
pub mod workspace;

/// The daemon's version (`hello.daemonVersion`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// This build's id (`hello.buildId`, `multiplexd build-id`; set by build.rs):
/// `"<version>+<git short sha>[.dirty]-<unix build secs>"` or
/// `$MULTIPLEX_BUILD_ID` at build time.
pub const BUILD_ID: &str = env!("MXD_BUILD_ID");

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    mx_store::now_ms()
}

/// A new UUIDv7 string.
pub fn new_id() -> String {
    mx_store::new_id()
}
