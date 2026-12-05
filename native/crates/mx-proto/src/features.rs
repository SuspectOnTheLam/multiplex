//! Capability names listed in `hello.features` (§2.2 for M2, §5.1 for M3).
//! A daemon lists exactly the ones it implements end to end.

pub const MODELS: &str = "models";
pub const FILES: &str = "files";
pub const ATTACHMENTS: &str = "attachments";
pub const COMMANDS: &str = "commands";
pub const WORKSPACE_UPDATE: &str = "workspaceUpdate";
pub const GIT: &str = "git";
pub const PR: &str = "pr";
pub const CONTEXT_USAGE: &str = "contextUsage";
pub const TOOL_OUTPUT: &str = "toolOutput";
pub const QUEUE_EDIT: &str = "queueEdit";
pub const SESSION_NEW: &str = "sessionNew";
pub const AGENT_STATUS: &str = "agentStatus";
pub const ACCOUNT_ME: &str = "accountMe";
pub const DAEMON_CONTROL: &str = "daemonControl";
pub const REMOTE_CONTROL: &str = "remoteControl";

/// Every feature name, in the order of the §2.2 table.
pub const ALL: &[&str] = &[
    MODELS,
    FILES,
    ATTACHMENTS,
    COMMANDS,
    WORKSPACE_UPDATE,
    GIT,
    PR,
    CONTEXT_USAGE,
    TOOL_OUTPUT,
    QUEUE_EDIT,
    SESSION_NEW,
    AGENT_STATUS,
    ACCOUNT_ME,
    DAEMON_CONTROL,
    REMOTE_CONTROL,
];

/// M3 capability names (protocols.md §5.1), grouped by owner. Each appears in
/// `hello.features` only once it works end to end.
pub mod m3 {
    // foundation
    pub const JOBS: &str = "jobs";
    pub const TOASTS: &str = "toasts";
    // lifecycle
    pub const REPO_META: &str = "repoMeta";
    pub const CLONE: &str = "clone";
    pub const QUICK_START: &str = "quickStart";
    pub const GITHUB: &str = "github";
    pub const CREATE_FROM: &str = "createFrom";
    pub const DRAFT_ATTACHMENTS: &str = "draftAttachments";
    pub const ENV: &str = "env";
    pub const SETUP_CONTROL: &str = "setupControl";
    pub const WORKSPACE_DELETE: &str = "workspaceDelete";
    pub const RESTORE_NEW_BRANCH: &str = "restoreNewBranch";
    pub const BULK_ARCHIVE: &str = "bulkArchive";
    pub const TARGET_BRANCH: &str = "targetBranch";
    pub const BRANCH_RENAME: &str = "branchRename";
    pub const DISK: &str = "disk";
    pub const ROOT_MOVE: &str = "rootMove";
    pub const CITIES: &str = "cities";
    // panel
    pub const ACTIONS: &str = "actions";
    pub const PTY_META: &str = "ptyMeta";
    pub const PORTS: &str = "ports";
    pub const FILE_TREE: &str = "fileTree";
    pub const FILE_SEARCH: &str = "fileSearch";
    pub const FILE_WRITE: &str = "fileWrite";
    pub const ARTIFACTS: &str = "artifacts";
    pub const SPOTLIGHT: &str = "spotlight";
    pub const RESOURCES: &str = "resources";
    pub const REPO_TERMINAL: &str = "repoTerminal";
    pub const PTY_RESTORE: &str = "ptyRestore";
    // chat
    pub const SESSION_TABS: &str = "sessionTabs";
    pub const SESSION_TITLES: &str = "sessionTitles";
    pub const SESSION_FORK: &str = "sessionFork";
    pub const CLIENT_FOCUS: &str = "clientFocus";
    pub const FAST_MODE: &str = "fastMode";
    pub const AUTO_MODE: &str = "autoMode";
    pub const USAGE_LIMITS: &str = "usageLimits";
    pub const USAGE_STATS: &str = "usageStats";
    pub const BACKGROUND_TASKS: &str = "backgroundTasks";
    pub const PLAN_HAND_OFF: &str = "planHandOff";
    pub const RETRY_IN_NEW_CHAT: &str = "retryInNewChat";
    pub const SNIPPETS: &str = "snippets";
    pub const QUEUE_REORDER: &str = "queueReorder";
    pub const LINK_WORKSPACES: &str = "linkWorkspaces";
    pub const CAFFEINATE: &str = "caffeinate";
    pub const PROMPTS: &str = "prompts";
    pub const SESSION_RESTART: &str = "sessionRestart";
    // transcript
    pub const TURN_DETAILS: &str = "turnDetails";
    pub const SYSTEM_ITEMS: &str = "systemItems";
    // git
    pub const PR_ACTIONS: &str = "prActions";
    pub const CHECK_LOGS: &str = "checkLogs";
    pub const RERUN_CHECKS: &str = "rerunChecks";
    pub const REVIEW_THREADS: &str = "reviewThreads";
    pub const REVIEW_COMMENTS: &str = "reviewComments";
    pub const DISCARD: &str = "discard";
    pub const DIFF_OPTIONS: &str = "diffOptions";
    pub const MERGE_CHECK: &str = "mergeCheck";
    pub const AGENT_REVIEW: &str = "agentReview";
    pub const ARCHIVE_ON_MERGE: &str = "archiveOnMerge";
    pub const GITHUB_AUTH: &str = "githubAuth";
    // agent
    pub const MCP_TOOLS: &str = "mcpTools";
    pub const MCP_SERVERS: &str = "mcpServers";
    pub const MCP_STATUS: &str = "mcpStatus";
    pub const PROVIDERS: &str = "providers";
    pub const AGENT_LOGIN: &str = "agentLogin";
    pub const SKILLS: &str = "skills";
    pub const OUTPUT_STYLES: &str = "outputStyles";
    // shell
    pub const SECTIONS: &str = "sections";
    pub const ORGANIZE: &str = "organize";
    pub const DIAGNOSTICS: &str = "diagnostics";
    // cloud
    pub const ORGS: &str = "orgs";
    pub const REMOTE_WORKSPACES: &str = "remoteWorkspaces";
    pub const PAIRING: &str = "pairing";
    pub const LINEAR: &str = "linear";
    pub const ACCOUNT_EXPORT: &str = "accountExport";
    pub const DEVICE_REVOKE: &str = "deviceRevoke";
    pub const SHARES: &str = "shares";

    pub const FOUNDATION: &[&str] = &[JOBS, TOASTS];
    pub const LIFECYCLE: &[&str] = &[
        REPO_META,
        CLONE,
        QUICK_START,
        GITHUB,
        CREATE_FROM,
        DRAFT_ATTACHMENTS,
        ENV,
        SETUP_CONTROL,
        WORKSPACE_DELETE,
        RESTORE_NEW_BRANCH,
        BULK_ARCHIVE,
        TARGET_BRANCH,
        BRANCH_RENAME,
        DISK,
        ROOT_MOVE,
        CITIES,
    ];
    pub const PANEL: &[&str] = &[
        ACTIONS,
        PTY_META,
        PORTS,
        FILE_TREE,
        FILE_SEARCH,
        FILE_WRITE,
        ARTIFACTS,
        SPOTLIGHT,
        RESOURCES,
        REPO_TERMINAL,
        PTY_RESTORE,
    ];
    pub const CHAT: &[&str] = &[
        SESSION_TABS,
        SESSION_TITLES,
        SESSION_FORK,
        CLIENT_FOCUS,
        FAST_MODE,
        AUTO_MODE,
        USAGE_LIMITS,
        USAGE_STATS,
        BACKGROUND_TASKS,
        PLAN_HAND_OFF,
        RETRY_IN_NEW_CHAT,
        SNIPPETS,
        QUEUE_REORDER,
        LINK_WORKSPACES,
        CAFFEINATE,
        PROMPTS,
        SESSION_RESTART,
    ];
    pub const TRANSCRIPT: &[&str] = &[TURN_DETAILS, SYSTEM_ITEMS];
    pub const GIT: &[&str] = &[
        PR_ACTIONS,
        CHECK_LOGS,
        RERUN_CHECKS,
        REVIEW_THREADS,
        REVIEW_COMMENTS,
        DISCARD,
        DIFF_OPTIONS,
        MERGE_CHECK,
        AGENT_REVIEW,
        ARCHIVE_ON_MERGE,
        GITHUB_AUTH,
    ];
    pub const AGENT: &[&str] = &[
        MCP_TOOLS,
        MCP_SERVERS,
        MCP_STATUS,
        PROVIDERS,
        AGENT_LOGIN,
        SKILLS,
        OUTPUT_STYLES,
    ];
    pub const SHELL: &[&str] = &[SECTIONS, ORGANIZE, DIAGNOSTICS];
    pub const CLOUD: &[&str] = &[
        ORGS,
        REMOTE_WORKSPACES,
        PAIRING,
        LINEAR,
        ACCOUNT_EXPORT,
        DEVICE_REVOKE,
        SHARES,
    ];

    /// Every M3 feature name, in the order of the §5.1 table.
    pub fn all() -> Vec<&'static str> {
        [
            FOUNDATION, LIFECYCLE, PANEL, CHAT, TRANSCRIPT, GIT, AGENT, SHELL, CLOUD,
        ]
        .concat()
    }
}

/// M4 capability names (protocols.md §6.1), grouped by owner. Each appears in
/// `hello.features` only once it works end to end.
pub mod m4 {
    // lifecycle
    pub const PROJECTS: &str = "projects";
    pub const STACK_SOURCE: &str = "stackSource";
    // git
    pub const MEMBER_GIT: &str = "memberGit";
    pub const STACKS: &str = "stacks";
    pub const PR_MERGE_QUEUE: &str = "prMergeQueue";
    // chat
    pub const FORK_CONVERSATION: &str = "forkConversation";
    pub const COMPACTING: &str = "compacting";
    pub const MULTI_REPO_CHECKPOINTS: &str = "multiRepoCheckpoints";
    // panel
    pub const BROWSER_BRIDGE: &str = "browserBridge";
    // agent
    pub const HARNESSES: &str = "harnesses";
    pub const BROWSER_TOOLS: &str = "browserTools";
    pub const ORG_MCP: &str = "orgMcp";
    pub const AGENT_CONFIG_SYNC: &str = "agentConfigSync";
    pub const ARTIFACT_TEMPLATE_TOOL: &str = "artifactTemplateTool";
    // cloudws
    pub const CLOUD_WORKSPACES: &str = "cloudWorkspaces";
    // team
    /// The `team` feature name (the area array is [`TEAM`]).
    pub const TEAM_FEATURE: &str = "team";
    // cloud
    pub const ORG_SETTINGS: &str = "orgSettings";
    pub const MANAGED_SETTINGS: &str = "managedSettings";
    pub const ORG_CONTENT: &str = "orgContent";
    pub const ARTIFACT_PUBLISHING: &str = "artifactPublishing";
    // shell
    pub const FEEDBACK: &str = "feedback";

    pub const LIFECYCLE: &[&str] = &[PROJECTS, STACK_SOURCE];
    pub const GIT: &[&str] = &[MEMBER_GIT, STACKS, PR_MERGE_QUEUE];
    pub const CHAT: &[&str] = &[FORK_CONVERSATION, COMPACTING, MULTI_REPO_CHECKPOINTS];
    pub const PANEL: &[&str] = &[BROWSER_BRIDGE];
    pub const AGENT: &[&str] = &[
        HARNESSES,
        BROWSER_TOOLS,
        ORG_MCP,
        AGENT_CONFIG_SYNC,
        ARTIFACT_TEMPLATE_TOOL,
    ];
    pub const CLOUDWS: &[&str] = &[CLOUD_WORKSPACES];
    pub const TEAM: &[&str] = &[TEAM_FEATURE];
    pub const CLOUD: &[&str] = &[
        ORG_SETTINGS,
        MANAGED_SETTINGS,
        ORG_CONTENT,
        ARTIFACT_PUBLISHING,
    ];
    pub const SHELL: &[&str] = &[FEEDBACK];

    /// Every M4 feature name, in the order of the §6.1 table.
    pub fn all() -> Vec<&'static str> {
        [
            LIFECYCLE, GIT, CHAT, PANEL, AGENT, CLOUDWS, TEAM, CLOUD, SHELL,
        ]
        .concat()
    }

    #[cfg(test)]
    mod tests {
        use std::collections::BTreeSet;

        #[test]
        fn names_are_unique_and_new() {
            let all = super::all();
            let set: BTreeSet<_> = all.iter().copied().collect();
            assert_eq!(set.len(), all.len());
            for f in crate::features::ALL
                .iter()
                .copied()
                .chain(crate::features::m3::all())
            {
                assert!(!set.contains(f), "{f} is an older feature");
            }
        }
    }
}
