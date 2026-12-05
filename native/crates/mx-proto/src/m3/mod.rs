//! M3 wire types (protocols.md §5). Foundation wrote every module; after
//! the foundation phase each area owns its file (`shared` and this module
//! stay frozen).
//!
//! - [`shared`]: jobs, toasts, sections, status labels, prompts, token usage.
//! - [`lifecycle`], [`panel`], [`chat`], [`transcript`], [`git`], [`agent`],
//!   [`shell`], [`cloud`]: each area's entity parts, params, results and
//!   method markers (`<area>::methods`), plus `<area>::METHODS`.

pub mod agent;
pub mod chat;
pub mod cloud;
pub mod git;
pub mod lifecycle;
pub mod panel;
pub mod shared;
pub mod shell;
pub mod transcript;

pub use shared::{
    IdsParams, Job, JobProgress, JobState, Prompts, ResultError, Section, Toast, ToastAction,
    ToastLevel, TokenUsage, WorkspaceStatusLabel,
};

/// Every M3 method name, by area (foundation's `job.*` first).
pub fn all_methods() -> Vec<&'static str> {
    [
        shared::METHODS,
        lifecycle::METHODS,
        panel::METHODS,
        chat::METHODS,
        transcript::METHODS,
        git::METHODS,
        agent::METHODS,
        shell::METHODS,
        cloud::METHODS,
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    #[test]
    fn method_names_are_unique_and_new() {
        let all = super::all_methods();
        let set: BTreeSet<_> = all.iter().copied().collect();
        assert_eq!(set.len(), all.len(), "duplicate M3 method names");
        for m in crate::local::methods::ALL {
            assert!(!set.contains(m), "{m} is an M1/M2 method");
        }
    }
}
