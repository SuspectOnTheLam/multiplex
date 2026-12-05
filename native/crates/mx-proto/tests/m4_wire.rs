//! Strict JSON round trips for every M4 wire type (protocols.md §6), using
//! the fixtures in tests/fixtures/m4 (copied to the Swift kit's tests).
//! Each fixture file maps a type name to cases; re-encoding a case must
//! reproduce it exactly. Every name in a file must be checked here, so the
//! fixtures and this test stay in sync.

use std::collections::BTreeSet;
use std::fmt::Debug;

use mx_proto::chat::ChatItem;
use mx_proto::entities::{PrSummary, Session, Settings, SettingsPatch, Workspace};
use mx_proto::events::{Event, EventBody, NotifyReason, Topic};
use mx_proto::local::{
    IdParams, StateGetResult, WorkspaceCommitParams, WorkspaceCreateParams,
    WorkspaceCreatePrParams, WorkspaceDiffParams, WorkspaceGitStatusParams, WorkspaceIdParams,
    WorkspaceMergePrParams, WorkspacePrStatusParams, WorkspacePushParams,
};
use mx_proto::local::{SessionCreateParams, SessionSetConfigParams};
use mx_proto::m3::Job;
use mx_proto::m3::agent::{McpScope, McpServer, McpSource};
use mx_proto::m3::chat::{SessionForkParams, SessionForkResult, Snippet, SnippetSource};
use mx_proto::m3::lifecycle::{
    FetchOutcome, WorkspaceIntro, WorkspaceSource, WorkspaceSourceInput,
};
use mx_proto::m4::{
    self, AgentKind, CodexSandbox, HarnessSpec, IntroMember, ManagedSettings, ManagedState,
    MemberState, Project, TeamNotificationPrefs, WorkspaceMember, agent, chat, cloud, cloudws, git,
    lifecycle, panel, shell, team,
};
use mx_proto::sidecar::{SessionStartParams, ToolCallResult, ToolContent};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn fixture(name: &str) -> serde_json::Map<String, Value> {
    let path = format!("{}/tests/fixtures/m4/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    match serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}")) {
        Value::Object(o) => o,
        other => panic!("{path}: not an object: {other}"),
    }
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

/// Runs `check` over every type in a fixture file and fails on names the
/// check does not know (so new fixture entries get a test).
fn each(file: &str, mut check: impl FnMut(&str, &Value) -> bool) {
    let f = fixture(file);
    let mut unknown = BTreeSet::new();
    for (name, cases) in &f {
        if !check(name, cases) {
            unknown.insert(name.clone());
        }
    }
    assert!(unknown.is_empty(), "{file}: untested types {unknown:?}");
}

macro_rules! types {
    ($name:expr, $cases:expr, { $($n:literal => $t:ty),* $(,)? }) => {
        match $name {
            $($n => { strict_all::<$t>($cases); true })*
            _ => false,
        }
    };
}

#[test]
fn every_family_has_a_fixture() {
    for f in [
        "projects.json",
        "members.json",
        "stack.json",
        "browser.json",
        "harness.json",
        "cloudws.json",
        "team.json",
        "org.json",
        "artifacts.json",
        "feedback.json",
        "settings.json",
        "notify.json",
    ] {
        assert!(!fixture(f).is_empty(), "{f}");
    }
}

#[test]
fn projects_round_trip() {
    each("projects.json", |name, cases| match name {
        "WorkspaceCreateParams" => {
            let ps: Vec<WorkspaceCreateParams> = strict_all(cases);
            assert_eq!(ps[0].project_id.as_deref(), Some("p1"));
            assert_eq!(ps[0].agent, Some(AgentKind::Codex));
            assert!(ps[0].repo_id.is_empty());
            true
        }
        "StateGetResult" => {
            let s: Vec<StateGetResult> = strict_all(cases);
            assert_eq!(s[0].projects[0].repo_ids, vec!["r1", "r2"]);
            true
        }
        "Event" => {
            let evs: Vec<Event> = strict_all(cases);
            assert!(
                matches!(&evs[0].body, EventBody::Upsert { projects: Some(p), .. } if p.len() == 1)
            );
            assert!(
                matches!(&evs[1].body, EventBody::Delete { project_ids: Some(p), .. } if p == &["p1"])
            );
            true
        }
        n => types!(n, cases, {
            "Project" => Project,
            "ProjectListResult" => lifecycle::ProjectListResult,
            "ProjectCreateParams" => lifecycle::ProjectCreateParams,
            "ProjectUpdateParams" => lifecycle::ProjectUpdateParams,
            "ProjectEffectiveSettings" => lifecycle::ProjectEffectiveSettings,
            "IdParams" => IdParams,
        }),
    });
}

#[test]
fn members_round_trip() {
    each("members.json", |name, cases| match name {
        "WorkspaceMember" => {
            let ms: Vec<WorkspaceMember> = strict_all(cases);
            assert_eq!(ms[1].state, MemberState::Failed);
            assert_eq!(ms[0].persisted().pr, None);
            true
        }
        "Workspace" => {
            let ws: Vec<Workspace> = strict_all(cases);
            assert_eq!(ws[0].members.as_ref().map(Vec::len), Some(2));
            assert_eq!(ws[0].intro.as_ref().unwrap().fetch, FetchOutcome::Pending);
            assert_eq!(ws[1].stack_parent_id.as_deref(), Some("w8"));
            assert!(ws[1].pr.as_ref().unwrap().merge_queue.is_some());
            true
        }
        n => types!(n, cases, {
            "IntroMember" => IntroMember,
            "WorkspaceIntro" => WorkspaceIntro,
            "PrSummary" => PrSummary,
            "WorkspaceGitStatusParams" => WorkspaceGitStatusParams,
            "WorkspaceDiffParams" => WorkspaceDiffParams,
            "WorkspaceCommitParams" => WorkspaceCommitParams,
            "WorkspacePushParams" => WorkspacePushParams,
            "WorkspaceCreatePrParams" => WorkspaceCreatePrParams,
            "WorkspacePrStatusParams" => WorkspacePrStatusParams,
            "WorkspaceMergePrParams" => WorkspaceMergePrParams,
            "MemberIdParams" => git::MemberIdParams,
        }),
    });
    // M3 workspaces decode without M4 fields; unknown member states fall
    // back.
    let m: WorkspaceMember = serde_json::from_value(json!({
        "repoId": "r", "path": "/p", "dir": "d", "branch": "b", "baseBranch": "main",
        "state": "teleporting"
    }))
    .unwrap();
    assert_eq!(m.state, MemberState::Unknown);
}

#[test]
fn stack_round_trip() {
    each("stack.json", |name, cases| match name {
        "Job" => {
            let jobs: Vec<Job> = strict_all(cases);
            let kinds: Vec<&str> = jobs.iter().map(|j| j.kind.as_str()).collect();
            assert_eq!(kinds, m4::shared::job_kinds::ALL);
            true
        }
        n => types!(n, cases, {
            "StackEntry" => git::StackEntry,
            "StackGetResult" => git::StackGetResult,
            "StackWorkspaceParams" => git::StackWorkspaceParams,
            "StackSubmitParams" => git::StackSubmitParams,
            "StackRestackResult" => git::StackRestackResult,
            "StackSubmitResult" => git::StackSubmitResult,
            "WorkspaceSourceInput" => WorkspaceSourceInput,
            "WorkspaceSource" => WorkspaceSource,
        }),
    });
}

#[test]
fn browser_round_trip() {
    each("browser.json", |name, cases| match name {
        "BrowserCall" => {
            let calls: Vec<panel::BrowserCall> = strict_all(cases);
            assert_eq!(calls[0].action, panel::BrowserAction::Click);
            assert_eq!(calls[2].action, panel::BrowserAction::Other("drag".into()));
            true
        }
        "Event" => {
            let evs: Vec<Event> = strict_all(cases);
            assert_eq!(evs[0].topic, Topic::Browser);
            assert_eq!(evs[0].kind(), "call");
            true
        }
        "ToolCallResult" => {
            let r: Vec<ToolCallResult> = strict_all(cases);
            assert!(
                matches!(&r[0].content[1], ToolContent::Image { mime_type, .. } if mime_type == "image/png")
            );
            assert_eq!(
                r[1].content[0].as_text(),
                Some("No app can drive previews.")
            );
            true
        }
        n => types!(n, cases, {
            "BrowserRespondParams" => panel::BrowserRespondParams,
        }),
    });
}

#[test]
fn harness_round_trip() {
    each("harness.json", |name, cases| match name {
        "Session" => {
            let s: Vec<Session> = strict_all(cases);
            assert_eq!(s[0].agent, AgentKind::Codex);
            assert_eq!(s[0].compacting, Some(true));
            assert_eq!(s[1].agent, AgentKind::Other("cursor".into()));
            true
        }
        "AgentSyncConfigsResult" => {
            let r: Vec<agent::AgentSyncConfigsResult> = strict_all(cases);
            assert!(matches!(r[0], agent::AgentSyncConfigsResult::Changes(_)));
            assert!(matches!(r[1], agent::AgentSyncConfigsResult::Job(_)));
            true
        }
        n => types!(n, cases, {
            "Harness" => agent::Harness,
            "AgentHarnessesResult" => agent::AgentHarnessesResult,
            "AgentSyncConfigsParams" => agent::AgentSyncConfigsParams,
            "SessionStartParams" => SessionStartParams,
            "SessionCreateParams" => SessionCreateParams,
            "SessionSetConfigParams" => SessionSetConfigParams,
            "SessionForkParams" => SessionForkParams,
            "SessionForkResult" => SessionForkResult,
            "HarnessSpec" => HarnessSpec,
            "ForkedItemData" => chat::ForkedItemData,
        }),
    });
}

#[test]
fn cloudws_round_trip() {
    each("cloudws.json", |name, cases| {
        types!(name, cases, {
            "CloudWorkspace" => cloudws::CloudWorkspace,
            "CloudwsListParams" => cloudws::CloudwsListParams,
            "CloudwsListResult" => cloudws::CloudwsListResult,
            "CloudwsCreateParams" => cloudws::CloudwsCreateParams,
            "CloudwsItemsParams" => cloudws::CloudwsItemsParams,
            "CloudwsItemsResult" => cloudws::CloudwsItemsResult,
            "CloudwsSendParams" => cloudws::CloudwsSendParams,
            "CloudwsSendResult" => cloudws::CloudwsSendResult,
        })
    });
    let s: cloudws::CloudWorkspaceState = serde_json::from_value(json!("hibernating")).unwrap();
    assert_eq!(s, cloudws::CloudWorkspaceState::Unknown);
}

#[test]
fn team_round_trip() {
    each("team.json", |name, cases| match name {
        "Event" => {
            let evs: Vec<Event> = strict_all(cases);
            let kinds: Vec<&str> = evs.iter().map(Event::kind).collect();
            assert_eq!(kinds, ["presence", "notification", "shared", "comments"]);
            assert!(evs.iter().all(|e| e.topic == Topic::Team));
            true
        }
        n => types!(n, cases, {
            "PresenceEntry" => team::PresenceEntry,
            "SharedWorkspace" => team::SharedWorkspace,
            "ShareComment" => team::ShareComment,
            "TeamNotification" => team::TeamNotification,
            "TeamOrgParams" => team::TeamOrgParams,
            "TeamPresenceResult" => team::TeamPresenceResult,
            "TeamPokeParams" => team::TeamPokeParams,
            "TeamShareParams" => team::TeamShareParams,
            "WorkspaceIdParams" => WorkspaceIdParams,
            "TeamSharedResult" => team::TeamSharedResult,
            "ShareIdParams" => team::ShareIdParams,
            "TeamSharedItemsResult" => team::TeamSharedItemsResult,
            "TeamWatchParams" => team::TeamWatchParams,
            "TeamCommentsResult" => team::TeamCommentsResult,
            "TeamCommentParams" => team::TeamCommentParams,
            "TeamNotificationsParams" => team::TeamNotificationsParams,
            "TeamNotificationsResult" => team::TeamNotificationsResult,
            "TeamMarkReadParams" => team::TeamMarkReadParams,
            "TeamMarkReadResult" => team::TeamMarkReadResult,
        }),
    });
    // Unknown kinds and states fall back.
    let k: team::TeamNotificationKind = serde_json::from_value(json!("reaction")).unwrap();
    assert_eq!(k, team::TeamNotificationKind::Unknown);
    let p: team::PresenceState = serde_json::from_value(json!("away")).unwrap();
    assert_eq!(p, team::PresenceState::Offline);
}

#[test]
fn org_round_trip() {
    each("org.json", |name, cases| match name {
        "McpServer" => {
            let s: Vec<McpServer> = strict_all(cases);
            assert_eq!(s[0].scope, McpScope::Org);
            assert_eq!(s[0].source, McpSource::Org);
            assert_eq!(s[0].shadowed, Some(true));
            true
        }
        "Snippet" => {
            let s: Vec<Snippet> = strict_all(cases);
            assert_eq!(s[0].source, Some(SnippetSource::Org));
            true
        }
        n => types!(n, cases, {
            "ManagedSettings" => ManagedSettings,
            "OrgSettingsResult" => cloud::OrgSettingsResult,
            "OrgUpdateSettingsParams" => cloud::OrgUpdateSettingsParams,
            "OrgIdParams" => cloud::OrgIdParams,
            "OrgItemParams" => cloud::OrgItemParams,
            "OrgMcpServer" => cloud::OrgMcpServer,
            "OrgMcpServersResult" => cloud::OrgMcpServersResult,
            "OrgSaveMcpServerParams" => cloud::OrgSaveMcpServerParams,
            "OrgSnippetsResult" => cloud::OrgSnippetsResult,
            "OrgSaveSnippetParams" => cloud::OrgSaveSnippetParams,
            "ArtifactTemplate" => cloud::ArtifactTemplate,
            "OrgTemplatesResult" => cloud::OrgTemplatesResult,
            "OrgSaveTemplateParams" => cloud::OrgSaveTemplateParams,
        }),
    });
}

#[test]
fn artifacts_round_trip() {
    each("artifacts.json", |name, cases| {
        types!(name, cases, {
            "PublishedArtifact" => cloud::PublishedArtifact,
            "ArtifactPublishParams" => cloud::ArtifactPublishParams,
            "ArtifactPublishedParams" => cloud::ArtifactPublishedParams,
            "ArtifactPublishedResult" => cloud::ArtifactPublishedResult,
            "ArtifactVersionsResult" => cloud::ArtifactVersionsResult,
            "ArtifactVersionParams" => cloud::ArtifactVersionParams,
            "ArtifactContentResult" => cloud::ArtifactContentResult,
            "ArtifactSetVisibilityParams" => cloud::ArtifactSetVisibilityParams,
            "ArtifactComment" => cloud::ArtifactComment,
            "ArtifactCommentsResult" => cloud::ArtifactCommentsResult,
            "ArtifactCommentParams" => cloud::ArtifactCommentParams,
            "ArtifactResolveCommentParams" => cloud::ArtifactResolveCommentParams,
        })
    });
}

#[test]
fn feedback_round_trip() {
    each("feedback.json", |name, cases| {
        types!(name, cases, {
            "FeedbackSendParams" => shell::FeedbackSendParams,
            "FeedbackSendResult" => shell::FeedbackSendResult,
            "FeedbackPreviewParams" => shell::FeedbackPreviewParams,
            "FeedbackPreviewResult" => shell::FeedbackPreviewResult,
        })
    });
}

#[test]
fn settings_round_trip() {
    each("settings.json", |name, cases| match name {
        "Settings" => {
            let s: Vec<Settings> = strict_all(cases);
            assert_eq!(s[0].m4.codex_sandbox, CodexSandbox::ReadOnly);
            assert_eq!(
                s[0].m4.managed.as_ref().map(|m| m.org_name.as_str()),
                Some("Acme")
            );
            assert_eq!(s[1].m4, m4::SettingsM4::default());
            for f in mx_proto::entities::experimental::M4 {
                assert!(s[0].m3.experiment(f), "{f}");
            }
            true
        }
        "SettingsPatch" => {
            let p: Vec<SettingsPatch> = strict_all(cases);
            assert_eq!(p[0].m4.codex_executable_path, Some(None));
            let mut s = mx_proto::entities::Settings {
                m4: m4::SettingsM4 {
                    codex_executable_path: Some("/x".into()),
                    ..Default::default()
                },
                ..serde_json::from_value(cases_settings()).unwrap()
            };
            s.apply(&p[0]);
            assert_eq!(s.m4.codex_executable_path, None);
            assert_eq!(s.m4.codex_sandbox, CodexSandbox::FullAccess);
            assert!(!s.m4.team_notifications.pokes);
            true
        }
        n => types!(n, cases, {
            "ManagedState" => ManagedState,
            "TeamNotificationPrefs" => TeamNotificationPrefs,
            "CodexSandbox" => CodexSandbox,
        }),
    });
    // An M3 settings payload decodes with the M4 defaults.
    let s: Settings = serde_json::from_value(cases_settings()).unwrap();
    assert_eq!(s.m4, m4::SettingsM4::default());
    assert!(s.m4.presence_sharing && s.m4.team_notifications.mentions);
}

/// The first M3 `Settings` fixture without its M4 keys.
fn cases_settings() -> Value {
    let mut v = fixture("settings.json")["Settings"][1].clone();
    let o = v.as_object_mut().unwrap();
    for k in [
        "allowAgentsUsePreviews",
        "codexSandbox",
        "presenceSharing",
        "teamNotifications",
    ] {
        o.remove(k);
    }
    v
}

#[test]
fn notify_round_trip() {
    each("notify.json", |name, cases| match name {
        "NotifyReason" => {
            let r: Vec<NotifyReason> = strict_all(cases);
            assert_eq!(r[0], NotifyReason::TeamPoke);
            true
        }
        "Event" => {
            let evs: Vec<Event> = strict_all(cases);
            assert!(evs.iter().all(|e| e.topic == Topic::Notifications));
            true
        }
        _ => false,
    });
}

#[test]
fn m4_method_markers_match_the_tables() {
    use mx_proto::rpc::RpcMethod;
    // A sample of markers per area: their names are in the area's METHODS.
    let names = [
        lifecycle::methods::ProjectCreate::NAME,
        git::methods::StackSubmit::NAME,
        panel::methods::BrowserRespond::NAME,
        agent::methods::AgentSyncConfigs::NAME,
        cloudws::methods::CloudwsItems::NAME,
        team::methods::TeamMarkRead::NAME,
        cloud::methods::ArtifactResolveComment::NAME,
        shell::methods::FeedbackPreview::NAME,
    ];
    let all: BTreeSet<_> = m4::all_methods().into_iter().collect();
    for n in names {
        assert!(all.contains(n), "{n}");
    }
    assert_eq!(all.len(), m4::all_methods().len());
    // Every feature name is camelCase and documented once.
    for f in mx_proto::features::m4::all() {
        assert!(f.chars().next().unwrap().is_ascii_lowercase(), "{f}");
    }
}

#[test]
fn chat_items_still_decode_in_shared_snapshots() {
    // `team.sharedItems` and `cloudws.items` carry ordinary chat items.
    let items: Vec<ChatItem> =
        serde_json::from_value(fixture("team.json")["TeamSharedItemsResult"][0]["items"].clone())
            .unwrap();
    assert_eq!(items.len(), 1);
}
