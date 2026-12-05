//! Multiplex's git layer, over the git CLI.
//!
//! Everything protocols.md §2.3 and §2.8 need from git:
//! - [`repo`]: toplevel, commits, default branch, origin URL and `repoKey`,
//!   branches, revisions, merge-base;
//! - [`worktree`]: add/remove/list linked worktrees, branch-checked-out
//!   checks, the shared `info/exclude` for `.multiplex/`;
//! - [`copy`]: "files to copy" into a new worktree;
//! - [`checkpoint`]: save/restore/delete/diff checkpoints;
//! - [`diff`]: branch and uncommitted diffs including untracked files, parsed
//!   into [`mx_proto::DiffFile`];
//! - [`pr`]: commit, push, `gh pr create`;
//! - [`status`] (M2): status with ahead/behind, commit, push, sync, fetch;
//! - [`files`] (M2): the worktree's file list and changed paths;
//! - [`gh`] (M2): `gh pr view`, repo merge settings, `gh pr merge`.
//!
//! Every call is synchronous and spawns git with a safe environment (see
//! [`cmd`]); from async code, call through `tokio::task::spawn_blocking`.
//! Errors carry protocols.md reason codes ([`Error::reason`]).

pub mod checkpoint;
pub mod cmd;
pub mod copy;
pub mod diff;
pub mod error;
pub mod files;
pub mod gh;
pub mod parse;
pub mod pattern;
pub mod pr;
pub mod repo;
mod snapshot;
// M3 panel: spotlight (mirror a worktree into the repository root).
pub mod spotlight;
pub mod status;
pub mod worktree;
// M3 git: PR checks/extras and GitHub review threads.
pub mod checks;
pub mod review;
// M4 git: stacked branches (restack, ancestry).
pub mod stack;

pub use checkpoint::{Checkpoint, MovedAside, Restored};
pub use copy::{CopyReport, PatternSource};
pub use diff::DiffResult;
pub use error::{Error, Result};
pub use parse::parse_unified_diff;
pub use pr::{GhConfig, PrCreated, PrRequest};
pub use repo::{BranchPresence, Branches, RepoInfo};
pub use snapshot::worktree_tree;
pub use worktree::{AddedWorktree, WorktreeInfo};
