//! M4 wire types (protocols.md §6). Foundation wrote every module; after
//! the foundation phase each area owns its file (`shared` and this module
//! stay frozen).
//!
//! - [`shared`]: projects and members, `AgentKind`, the M4 settings keys
//!   and managed settings, `HarnessSpec`, job kinds, internal keys.
//! - [`lifecycle`], [`git`], [`chat`], [`panel`], [`agent`], [`cloudws`],
//!   [`team`], [`cloud`], [`shell`]: each area's params, results and method
//!   markers (`<area>::methods`), plus `<area>::METHODS`.

pub mod agent;
pub mod chat;
pub mod cloud;
pub mod cloudws;
pub mod git;
pub mod lifecycle;
pub mod panel;
pub mod shared;
pub mod shell;
pub mod team;

pub use shared::{
    AgentKind, CodexSandbox, HarnessSpec, IntroMember, ManagedSettings, ManagedState, MemberState,
    Project, SettingsM4, SettingsPatchM4, TeamNotificationPrefs, WorkspaceMember,
};

/// Every M4 method name, by area.
pub fn all_methods() -> Vec<&'static str> {
    [
        shared::METHODS,
        lifecycle::METHODS,
        git::METHODS,
        chat::METHODS,
        panel::METHODS,
        agent::METHODS,
        cloudws::METHODS,
        team::METHODS,
        cloud::METHODS,
        shell::METHODS,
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
        assert_eq!(set.len(), all.len(), "duplicate M4 method names");
        for m in crate::local::methods::ALL {
            assert!(!set.contains(m), "{m} is an M1/M2 method");
        }
        for m in crate::m3::all_methods() {
            assert!(!set.contains(m), "{m} is an M3 method");
        }
    }
}
