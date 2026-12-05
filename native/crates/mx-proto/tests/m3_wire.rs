//! Strict JSON round trips for every M3 wire type (protocols.md §5), using
//! the fixtures in tests/fixtures/m3 (copied to the Swift kit's tests).
//! Unlike `wire.rs`, these fixtures are complete M3 payloads: re-encoding
//! must reproduce them exactly.

use std::collections::BTreeSet;
use std::fmt::Debug;

use mx_proto::chat::ChatItem;
use mx_proto::entities::{Repo, RepoSettingsPatch, Session, Settings, SettingsPatch, Workspace};
use mx_proto::events::{Event, EventBody};
use mx_proto::local::methods as lm;
use mx_proto::m3::{
    self, Job, Prompts, Section, Toast, TokenUsage, agent, chat, cloud, git, lifecycle, panel,
    shared, shell,
};
use mx_proto::rpc::{ErrorObject, Id, Message, Request, Response, RpcMethod};
use mx_proto::session_events::SessionEvent;
use mx_proto::sidecar::methods as sm;
use mx_proto::{decode_frame, encode_frame, features};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/m3/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Numbers compare by value (`0` == `0.0`), everything else structurally.
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64().unwrap()),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        other => other.clone(),
    }
}

/// Decodes, re-encodes (must be identical), decodes again (must be equal).
fn strict<T>(v: &Value) -> T
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let t: T = serde_json::from_value(v.clone())
        .unwrap_or_else(|e| panic!("decode {v} as {}: {e}", std::any::type_name::<T>()));
    let back = serde_json::to_value(&t).unwrap();
    assert_eq!(
        norm(&back),
        norm(v),
        "re-encoded {} differs",
        std::any::type_name::<T>()
    );
    let t2: T = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
    assert_eq!(t, t2);
    t
}

fn strict_all<T>(v: &Value) -> Vec<T>
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let arr = v.as_array().expect("fixture array");
    assert!(!arr.is_empty());
    arr.iter().map(strict::<T>).collect()
}

// ---------------------------------------------------------------------------
// Entities

#[test]
fn m3_entities_round_trip() {
    let f = fixture("entities.json");
    let mut seen = BTreeSet::new();
    for (name, cases) in f.as_object().unwrap() {
        seen.insert(name.as_str());
        match name.as_str() {
            "Repo" => {
                let repos: Vec<Repo> = strict_all(cases);
                assert_eq!(repos[0].remote, "upstream");
                assert_eq!(repos[0].settings.actions.len(), 2);
                assert!(repos[1].hidden);
            }
            "RepoSettingsPatch" => {
                let p: Vec<RepoSettingsPatch> = strict_all(cases);
                assert_eq!(p[1].archive_on_merge, Some(Some(false)));
                assert_eq!(p[0].archive_on_merge, Some(None));
            }
            "Workspace" => {
                let ws: Vec<Workspace> = strict_all(cases);
                assert_eq!(ws[0].short_label(), "W-12");
                assert!(!ws[1].branch_named);
            }
            "Session" => drop(strict_all::<Session>(cases)),
            "Settings" => {
                let s: Vec<Settings> = strict_all(cases);
                assert!(s[0].m3.experiment("voice"));
                assert_eq!(s[1].m3, Default::default());
            }
            "SettingsPatch" => {
                let p: Vec<SettingsPatch> = strict_all(cases);
                assert_eq!(p[0].m3.review_model, Some(None));
            }
            "Section" => drop(strict_all::<Section>(cases)),
            "Job" => drop(strict_all::<Job>(cases)),
            "Toast" => drop(strict_all::<Toast>(cases)),
            "TokenUsage" => drop(strict_all::<TokenUsage>(cases)),
            "Prompts" => drop(strict_all::<Prompts>(cases)),
            other => panic!("unhandled fixture type {other}"),
        }
    }
    assert!(seen.contains("Workspace") && seen.contains("Settings"));
}

/// An M2 payload decodes with the M3 defaults.
#[test]
fn m2_payloads_get_m3_defaults() {
    let ws: Workspace = serde_json::from_value(json!({"id":"w1","repoId":"r1","number":3,
        "dirName":"lisbon","title":"t","branch":"b","targetBranch":"main","baseCommit":"c",
        "path":"/p","state":"ready","portBase":55000,"createdAt":1,"updatedAt":2,"revision":4}))
    .unwrap();
    assert_eq!(ws.short_id, 0);
    assert!(ws.branch_named);
    assert!(ws.open_session_ids.is_empty());
    assert_eq!(ws.short_label(), "");
    let s: Session = serde_json::from_value(json!({"id":"s1","workspaceId":"w1","title":"t",
        "status":"idle","permissionMode":"default","createdAt":1,"updatedAt":2}))
    .unwrap();
    assert_eq!(s.agent, "claude");
    assert_eq!(s.title_source, chat::TitleSource::Workspace);
    let r: Repo = serde_json::from_value(json!({"id":"r1","name":"n","path":"/p",
        "defaultBranch":"main","createdAt":1,"updatedAt":2,
        "settings":{"runScript":"bun dev","branchPrefix":"me/"}}))
    .unwrap();
    assert_eq!(r.remote, "origin");
    assert!(r.settings.push_auto_setup_remote);
    let mut settings = r.settings.clone();
    settings.apply_m3_defaults(false, false);
    assert_eq!(
        settings.branch_prefix_type,
        lifecycle::BranchPrefixType::Custom
    );
    assert_eq!(
        settings.actions,
        vec![panel::RepoAction::migrated_run("bun dev")]
    );
    assert_eq!(
        settings.default_action().map(|a| a.id.as_str()),
        Some(panel::RepoAction::MIGRATED_RUN_ID)
    );
    // Stored keys win over the read-time defaults.
    let mut kept = r.settings;
    kept.apply_m3_defaults(true, true);
    assert!(kept.actions.is_empty());
    assert_eq!(kept.branch_prefix_type, lifecycle::BranchPrefixType::None);
}

// ---------------------------------------------------------------------------
// Chat items, session events, events

#[test]
fn m3_chat_items_round_trip() {
    let items: Vec<ChatItem> = strict_all(&fixture("chat_items.json"));
    let kinds: BTreeSet<_> = items.iter().map(|i| i.kind()).collect();
    assert!(kinds.contains("compaction") && kinds.contains("system"));
    for (item, raw) in items
        .iter()
        .zip(fixture("chat_items.json").as_array().unwrap())
    {
        assert_eq!(item.kind(), raw["kind"].as_str().unwrap());
        assert_eq!(item.id(), raw["id"].as_str().unwrap());
    }
}

#[test]
fn m3_session_events_round_trip() {
    let fx = fixture("session_events.json");
    let events: Vec<SessionEvent> = strict_all(&fx);
    for ev in &events {
        let (kind, payload) = ev.to_parts();
        assert_eq!(&SessionEvent::from_parts(kind, payload).unwrap(), ev);
    }
}

#[test]
fn m3_events_round_trip() {
    let fx = fixture("events.json");
    let events: Vec<Event> = strict_all(&fx);
    for (ev, raw) in events.iter().zip(fx.as_array().unwrap()) {
        assert_eq!(ev.kind(), raw["type"].as_str().unwrap());
        assert_eq!(ev.topic.to_string(), raw["topic"].as_str().unwrap());
    }
    assert!(matches!(events[7].body, EventBody::Changed));
    assert!(matches!(events[12].body, EventBody::Artifacts));
}

// ---------------------------------------------------------------------------
// Methods

fn check_method<M>(case: &Value)
where
    M: RpcMethod,
    M::Params: PartialEq + Debug,
    M::Result: PartialEq + Debug,
{
    let params: M::Params = strict(&case["params"]);
    let req = Request::of::<M>(Id::from("r"), &params).unwrap();
    let Message::Request(back) = decode_frame(&encode_frame(&req).unwrap()).unwrap() else {
        panic!()
    };
    assert_eq!(back.method, M::NAME);
    assert_eq!(back.parse_params::<M::Params>().unwrap(), params);
    if let Some(result) = case.get("result") {
        let r: M::Result = strict(result);
        let resp = Response::ok(Id::from("r"), &r).unwrap();
        let Message::Response(back) = decode_frame(&encode_frame(&resp).unwrap()).unwrap() else {
            panic!()
        };
        assert_eq!(back.into_result::<M::Result>().unwrap(), r);
    }
    if let Some(error) = case.get("error") {
        let e: ErrorObject = strict(error);
        if e.code == -32000 {
            assert!(e.reason().is_some(), "{}: unknown reason", M::NAME);
        }
    }
}

macro_rules! dispatch {
    ($method:expr, $case:expr, [$($m:ty),* $(,)?]) => {{
        let mut matched = false;
        $(
            if $method == <$m as RpcMethod>::NAME {
                check_method::<$m>($case);
                matched = true;
            }
        )*
        assert!(matched, "no marker for method {}", $method);
    }};
}

#[test]
fn m3_methods_round_trip() {
    use agent::methods as ag;
    use chat::methods as ch;
    use cloud::methods as cl;
    use git::methods as gi;
    use lifecycle::methods as lc;
    use panel::methods as pa;
    use shared::methods as sh;
    use shell::methods as se;

    let fx = fixture("methods.json");
    let mut covered = BTreeSet::new();
    for case in fx.as_array().unwrap() {
        let method = case["method"].as_str().unwrap();
        covered.insert(method.to_owned());
        dispatch!(
            method,
            case,
            [
                // M1/M2 methods with M3 additions.
                lm::Hello,
                lm::StateGet,
                lm::SettingsUpdate,
                lm::RepoUpdate,
                lm::RepoRemove,
                lm::WorkspaceCreate,
                lm::WorkspaceArchive,
                lm::WorkspaceRestore,
                lm::WorkspaceDiff,
                lm::WorkspaceRunScript,
                lm::WorkspaceUpdate,
                lm::WorkspacePrStatus,
                lm::SessionCreate,
                lm::SessionSend,
                lm::SessionSetConfig,
                lm::SessionResolve,
                lm::PtyOpen,
                lm::PtyList,
                lm::AccountMeGet,
                // foundation
                sh::JobList,
                sh::JobCancel,
                // lifecycle
                lc::RepoReorder,
                lc::RepoSetIcon,
                lc::RepoIconDataGet,
                lc::RepoFaviconCandidates,
                lc::RepoRemotes,
                lc::RepoFilesToCopyPreview,
                lc::RepoImportSettings,
                lc::RepoClone,
                lc::RepoQuickStart,
                lc::GithubRepos,
                lc::GithubOwners,
                lc::GithubRepoAvailable,
                lc::GithubPullRequests,
                lc::GithubIssues,
                lc::GithubIssue,
                lc::DraftAddAttachment,
                lc::DraftRemoveAttachment,
                lc::WorkspaceSetupRun,
                lc::WorkspaceSetupStop,
                lc::WorkspaceSetupLog,
                lc::WorkspaceDelete,
                lc::WorkspaceArchiveMany,
                lc::WorkspaceRestoreMany,
                lc::WorkspaceSetTargetBranch,
                lc::WorkspaceRenameBranch,
                lc::WorkspaceMoveRoot,
                lc::EnvGet,
                lc::EnvSet,
                lc::EnvResolve,
                lc::DiskScan,
                lc::DiskCleanup,
                lc::CitiesVisited,
                // panel
                pa::ActionStart,
                pa::ActionStop,
                pa::PtyOutput,
                pa::PtyClearScrollback,
                pa::WorkspacePorts,
                pa::WorkspaceListDir,
                pa::WorkspaceSearch,
                pa::WorkspaceWriteFile,
                pa::WorkspaceArtifacts,
                pa::WorkspaceImportArtifact,
                pa::SpotlightStart,
                pa::SpotlightStop,
                pa::WorkspaceResourcesGet,
                // chat
                ch::SessionList,
                ch::SessionOpen,
                ch::SessionClose,
                ch::SessionActivate,
                ch::SessionReorder,
                ch::SessionRename,
                ch::SessionFork,
                ch::SessionMarkRead,
                ch::SessionMarkUnread,
                ch::ClientFocus,
                ch::SessionRestart,
                ch::SessionResumeNow,
                ch::SessionRetryInNewChat,
                ch::SessionBackgroundTasks,
                ch::SessionStopBackgroundTask,
                ch::SessionReorderQueued,
                ch::SessionPauseQueue,
                ch::UsageGet,
                ch::UsageStatsGet,
                ch::SnippetsList,
                ch::SnippetsSave,
                ch::SnippetsDelete,
                // git
                gi::WorkspacePrReady,
                gi::WorkspacePrEdit,
                gi::WorkspacePrAutoMerge,
                gi::WorkspacePrLink,
                gi::WorkspacePrUnlink,
                gi::WorkspacePrApprove,
                gi::WorkspacePrRequestReview,
                gi::WorkspacePrReviewerCandidates,
                gi::WorkspaceCheckLogs,
                gi::WorkspaceRerunChecks,
                gi::WorkspaceReviewThreads,
                gi::WorkspaceResolveThread,
                gi::ReviewCommentsList,
                gi::ReviewCommentsAdd,
                gi::ReviewCommentsUpdate,
                gi::ReviewCommentsDelete,
                gi::ReviewCommentsMarkSent,
                gi::WorkspaceDiscardFiles,
                gi::WorkspaceMergeCheck,
                gi::WorkspaceReview,
                gi::WorkspaceSuggestCommitMessage,
                gi::GithubAuthStatusGet,
                gi::GithubSetToken,
                // agent
                ag::McpList,
                ag::McpAdd,
                ag::McpUpdate,
                ag::McpRemove,
                ag::McpConnect,
                ag::McpOauthComplete,
                ag::McpTest,
                ag::McpImportCandidates,
                ag::McpImport,
                ag::SessionMcpStatus,
                ag::SessionMcpReconnect,
                ag::AgentProviders,
                ag::AgentSetProvider,
                ag::AgentTestProvider,
                ag::AgentLoginStart,
                ag::AgentLoginComplete,
                ag::AgentLoginCancel,
                ag::AgentOutputStyles,
                // shell
                se::SectionCreate,
                se::SectionUpdate,
                se::SectionReorder,
                se::SectionDelete,
                se::WorkspaceOrganize,
                se::WorkspaceOrganizeMany,
                se::WorkspaceReorder,
                se::DaemonDiagnostics,
                // cloud
                cl::AccountRevokeDevice,
                cl::AccountExport,
                cl::OrgCreate,
                cl::OrgRename,
                cl::OrgDelete,
                cl::OrgMembers,
                cl::OrgInvite,
                cl::OrgJoin,
                cl::OrgSetRole,
                cl::OrgRemoveMember,
                cl::OrgLeave,
                cl::RemoteWorkspacesGet,
                cl::RemotePairingStart,
                cl::RemotePairingCancel,
                cl::RemoteDevices,
                cl::RemoteRevoke,
                cl::LinearStatusGet,
                cl::LinearConnect,
                cl::LinearDisconnect,
                cl::LinearIssues,
                cl::LinearIssueGet,
                cl::ShareCreate,
                cl::ShareGet,
            ]
        );
    }
    // Every M3 method has at least one fixture case.
    for m in m3::all_methods() {
        assert!(covered.contains(m), "no fixture for {m}");
    }
}

#[test]
fn m3_sidecar_round_trip() {
    let fx = fixture("sidecar.json");
    for case in fx.as_array().unwrap() {
        let method = case["method"].as_str().unwrap();
        dispatch!(
            method,
            case,
            [
                sm::SessionStart,
                sm::SessionSetFastMode,
                sm::SessionMcpStatus,
                sm::SessionMcpReconnect,
                sm::SessionStopTask,
                sm::ToolCall,
            ]
        );
    }
}

#[test]
fn m3_feature_names_are_unique_and_documented() {
    let all = features::m3::all();
    let set: BTreeSet<_> = all.iter().collect();
    assert_eq!(set.len(), all.len());
    for f in features::ALL {
        assert!(!set.contains(f), "{f} is an M2 feature");
    }
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/protocols.md"
    ))
    .unwrap();
    for f in &all {
        assert!(doc.contains(&format!("`{f}`")), "protocols.md lacks `{f}`");
    }
    for m in m3::all_methods() {
        assert!(doc.contains(&format!("`{m}`")), "protocols.md lacks `{m}`");
    }
}
