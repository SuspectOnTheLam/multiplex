//! PTY manager for `multiplexd` (protocols.md §2.5 `pty.*`, §2.8 scripts).
//!
//! - [`PtyManager::spawn`] starts `/bin/zsh -l` (or `zsh -l -c <command>`)
//!   in a new session and process group, with a cwd and an environment.
//! - Output reaches subscribers as [`PtyEvent::Data`] chunks with a
//!   sequence number, coalesced about every 16 ms.
//! - Flow control: bytes delivered to at least one subscriber count as
//!   unacked until [`PtyManager::ack`]. At 1 MiB unacked the manager stops
//!   reading from the master (the program blocks on its tty) and resumes
//!   once acks bring the count below the limit. When the last subscriber
//!   drops its receiver, the count is forgotten and reading resumes, so a
//!   vanished viewer never stalls a PTY.
//! - A headless vt100 mirror follows every chunk: [`PtyManager::attach`]
//!   returns a rehydrate snapshot and a stream continuing right after it;
//!   [`PtyManager::screen_text`] / [`PtyManager::tail_text`] give plain
//!   text for agents.
//! - [`PtyManager::close`] sends SIGHUP + SIGTERM to the process groups and
//!   SIGKILL after 3 s. Exit codes are reported as the status, or 128 +
//!   signal number.
//! - [`PtyManager::set_observer`] installs one [`PtyObserver`] that sees
//!   every PTY's spawn, output, title, exit and removal without counting
//!   as a subscriber (the daemon's metadata and URL scanning).
//! - [`PtyManager::run_script`] runs a script in a PTY with its output
//!   logged to a new file, and reports the exit status. Log files are
//!   created without following symlinks below the worktree.
//!
//! The manager is `Clone + Send + Sync`. It runs on plain threads (four per
//! PTY) and uses tokio only for its channels, so it works inside or outside
//! a runtime.
//!
//! [`raw::RawPty`] is a lower-level PTY with node-pty semantics (explicit
//! argv and environment, node-pty termios and exit codes, pull-based output,
//! no mirror and no flow control of its own), for hosts that keep their own
//! terminal bookkeeping: the bb runtime's `TerminalPtyAdapter` through the
//! `mx-bb-native` addon. [`utf8::Utf8Sanitizer`] reproduces Node's
//! `StringDecoder` output on raw bytes.

mod error;
mod logfile;
mod manager;
pub mod mirror;
mod observer;
mod pty;
pub mod raw;
mod script;
mod sys;
mod types;
pub mod utf8;

pub use error::{PtyError, Result};
pub use manager::PtyManager;
pub use mirror::{MAX_COLS, MAX_ROWS, Mirror};
pub use observer::PtyObserver;
pub use script::{ScriptOptions, ScriptOutcome, ScriptRun, script_log_path};
pub use types::{Attachment, MAX_SNAPSHOT_HISTORY, PtyConfig, PtyEvent, PtyInfo, SpawnOptions};

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn manager_is_send_sync() {
        assert_send_sync::<PtyManager>();
        assert_send_sync::<PtyEvent>();
        assert_send_sync::<PtyError>();
        fn assert_send<T: Send>() {}
        assert_send::<Attachment>();
        assert_send::<ScriptRun>();
    }

    #[test]
    fn errors_map_to_reasons() {
        use mx_proto::ErrorReason;
        assert_eq!(
            PtyError::NotFound("x".into()).reason(),
            Some(ErrorReason::NotFound)
        );
        assert_eq!(
            PtyError::NotRunning("x".into()).reason(),
            Some(ErrorReason::InvalidState)
        );
        let e = PtyError::InvalidSize { cols: 0, rows: 1 }.to_error_object();
        assert_eq!(e.code, mx_proto::rpc::codes::INVALID_PARAMS);
        let e = PtyError::NotFound("abc".into()).to_error_object();
        assert_eq!(e.code, mx_proto::rpc::codes::APPLICATION);
        assert!(e.is_reason(ErrorReason::NotFound));
    }
}
