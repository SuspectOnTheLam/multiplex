//! JSON round-trip tests for every wire type, using the exact examples from
//! docs/protocols.md plus the fixtures in tests/fixtures (which other
//! components may reuse).

use std::fmt::Debug;

use mx_proto::chat::{ChatItem, Interaction, InteractionResolution};
use mx_proto::entities::*;
use mx_proto::events::{Event, EventBody, Topic};
use mx_proto::local::{self, methods as lm};
use mx_proto::rpc::{
    self, CancelRequestParams, Empty, ErrorObject, Id, Message, Notification, Request, Response,
    RpcMethod, RpcNotification,
};
use mx_proto::session_events::SessionEvent;
use mx_proto::sidecar::{self, SidecarBoot, SidecarReady, methods as sm};
use mx_proto::{ErrorReason, PROTOCOL_LOCAL, PROTOCOL_SIDECAR, decode_frame, encode_frame};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Exact examples from docs/protocols.md

const DOC_HELLO_REQUEST: &str = r#"{"jsonrpc":"2.0","id":1,"method":"hello","params":{"protocol":"mx-local-v1","client":{"kind":"app","version":"0.1.0","name":"Wilson's MacBook Air"}}}"#;
const DOC_HELLO_RESPONSE: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocol":"mx-local-v1","daemonVersion":"0.1.0","dataDir":"/Users/…/Multiplex","sidecar":{"ok":true,"sdkVersion":"0.3.334"}}}"#;
const DOC_SIDECAR_BOOT: &str =
    r#"{"protocol":"mx-sidecar-v1","logLevel":"info","claudePath":null}"#;
const DOC_SIDECAR_READY: &str =
    r#"{"ready":true,"protocol":"mx-sidecar-v1","version":"0.1.0","sdkVersion":"0.3.334"}"#;

fn protocols_md() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/protocols.md");
    std::fs::read_to_string(path).expect("docs/protocols.md")
}

fn as_value(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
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

/// True when `sup` holds everything in `sub`: equal scalars, arrays of equal
/// length whose elements are supersets, and objects with every key of `sub`.
/// Extra keys in `sup` are the M3 additions an M3 daemon adds with defaults.
fn is_superset(sup: &Value, sub: &Value) -> bool {
    match (sup, sub) {
        (Value::Object(a), Value::Object(b)) => b
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|av| is_superset(av, v))),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| is_superset(x, y))
        }
        (a, b) => a == b,
    }
}

/// Decodes `v` (an M1/M2 fixture) as `T`, re-encodes it, and checks that
/// the JSON keeps everything it had (M3 may add defaulted keys) and that
/// decoding the re-encoded JSON gives an equal value.
fn roundtrip<T>(v: &Value) -> T
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let t: T = serde_json::from_value(v.clone())
        .unwrap_or_else(|e| panic!("decode {} as {}: {e}", v, std::any::type_name::<T>()));
    let back = serde_json::to_value(&t).unwrap();
    assert!(
        is_superset(&norm(&back), &norm(v)),
        "re-encoded {} lost data:\n  got  {back}\n  from {v}",
        std::any::type_name::<T>()
    );
    let text = serde_json::to_string(&t).unwrap();
    let t2: T = serde_json::from_str(&text).unwrap();
    assert_eq!(t, t2);
    t
}

fn roundtrip_all<T>(v: &Value) -> Vec<T>
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let arr = v.as_array().expect("fixture array");
    assert!(!arr.is_empty());
    arr.iter().map(roundtrip::<T>).collect()
}

// ---------------------------------------------------------------------------
// Doc examples

#[test]
fn doc_examples_are_still_in_protocols_md() {
    let doc = protocols_md();
    for ex in [
        DOC_HELLO_REQUEST,
        DOC_HELLO_RESPONSE,
        DOC_SIDECAR_BOOT,
        DOC_SIDECAR_READY,
    ] {
        assert!(doc.contains(ex), "protocols.md no longer contains {ex}");
    }
}

#[test]
fn doc_hello_exchange() {
    let Message::Request(req) = decode_frame(DOC_HELLO_REQUEST.as_bytes()).unwrap() else {
        panic!("hello is a request")
    };
    assert_eq!(req.method, lm::Hello::NAME);
    assert_eq!(req.id, Id::Number(1));
    let params: local::HelloParams = req.parse_params().unwrap();
    assert_eq!(params.protocol, PROTOCOL_LOCAL);
    assert_eq!(params.client.kind, local::ClientKind::App);
    assert_eq!(params.client.name, "Wilson's MacBook Air");
    // Re-encoding gives the documented message (key order is not significant:
    // envelopes hold params/results as `serde_json::Value`, whose maps are sorted).
    let rebuilt = Request::of::<lm::Hello>(1i64, &params).unwrap();
    assert_eq!(
        as_value(&serde_json::to_string(&rebuilt).unwrap()),
        as_value(DOC_HELLO_REQUEST)
    );

    let Message::Response(resp) = decode_frame(DOC_HELLO_RESPONSE.as_bytes()).unwrap() else {
        panic!("hello answer is a response")
    };
    assert_eq!(resp.id, Some(Id::Number(1)));
    let result: local::HelloResult = resp.into_result().unwrap();
    assert_eq!(result.protocol, PROTOCOL_LOCAL);
    assert_eq!(result.daemon_version, "0.1.0");
    assert_eq!(result.data_dir, "/Users/…/Multiplex");
    assert!(result.sidecar.ok);
    assert_eq!(result.sidecar.sdk_version.as_deref(), Some("0.3.334"));
    let rebuilt = Response::ok(Id::Number(1), &result).unwrap();
    assert_eq!(
        as_value(&serde_json::to_string(&rebuilt).unwrap()),
        as_value(DOC_HELLO_RESPONSE)
    );
}

#[test]
fn typed_encoders_reproduce_doc_lines_byte_for_byte() {
    let Message::Request(req) = decode_frame(DOC_HELLO_REQUEST.as_bytes()).unwrap() else {
        panic!()
    };
    let params: local::HelloParams = req.parse_params().unwrap();
    let bytes = rpc::encode_typed_request::<lm::Hello>(&Id::Number(1), &params).unwrap();
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        format!("{DOC_HELLO_REQUEST}\n")
    );

    let Message::Response(resp) = decode_frame(DOC_HELLO_RESPONSE.as_bytes()).unwrap() else {
        panic!()
    };
    let result: local::HelloResult = resp.into_result().unwrap();
    let bytes = rpc::encode_result(&Id::Number(1), &result).unwrap();
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        format!("{DOC_HELLO_RESPONSE}\n")
    );

    let ev = Event::new(Topic::session("s1"), EventBody::Reset);
    let bytes = rpc::encode_typed_notification::<lm::EventNotification>(&ev).unwrap();
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        "{\"jsonrpc\":\"2.0\",\"method\":\"event\",\"params\":{\"topic\":\"session:s1\",\"type\":\"reset\"}}\n"
    );

    let e = ErrorObject::app(ErrorReason::NotFound, "Workspace not found");
    let bytes = rpc::encode_error(Some(&Id::Number(4)), &e).unwrap();
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"error\":{\"code\":-32000,\"message\":\"Workspace not found\",\"data\":{\"reason\":\"NOT_FOUND\"}}}\n"
    );
}

#[test]
fn doc_sidecar_bootstrap() {
    let boot: SidecarBoot = rpc::decode_line(DOC_SIDECAR_BOOT.as_bytes()).unwrap();
    assert_eq!(boot, SidecarBoot::new(sidecar::LogLevel::Info, None));
    assert_eq!(boot.protocol, PROTOCOL_SIDECAR);
    // claudePath is written as an explicit null.
    assert_eq!(serde_json::to_string(&boot).unwrap(), DOC_SIDECAR_BOOT);

    let ready: SidecarReady =
        rpc::decode_line(format!("{DOC_SIDECAR_READY}\n").as_bytes()).unwrap();
    assert!(ready.ready);
    assert_eq!(ready.protocol, PROTOCOL_SIDECAR);
    assert_eq!(ready.sdk_version, "0.3.334");
    assert_eq!(serde_json::to_string(&ready).unwrap(), DOC_SIDECAR_READY);
}

#[test]
fn doc_lists_every_error_reason_and_method() {
    let doc = protocols_md();
    for r in ErrorReason::ALL {
        assert!(
            doc.contains(&format!("`{}`", r.as_str())),
            "reason {r} missing from doc"
        );
    }
    for m in lm::ALL {
        assert!(
            doc.contains(&format!("| `{m}` |")),
            "method {m} missing from doc"
        );
    }
    for m in [
        sm::SessionStart::NAME,
        sm::SessionSend::NAME,
        sm::SessionInterrupt::NAME,
        sm::SessionSetPermissionMode::NAME,
        sm::SessionSetModel::NAME,
        sm::SessionStop::NAME,
        sm::Complete::NAME,
        sm::Shutdown::NAME,
        sm::SessionMessage::NAME,
        sm::SessionEnded::NAME,
        sm::SessionSteerReceipt::NAME,
        sm::SessionSteerUnconsumed::NAME,
        sm::SessionPermission::NAME,
        sm::SessionToolGate::NAME,
    ] {
        assert!(
            doc.contains(&format!("| `{m}` |")),
            "sidecar method {m} missing from doc"
        );
    }
    // M2 sidecar methods are marked in their table rows.
    for m in [
        sm::SessionSetEffort::NAME,
        sm::SessionCommands::NAME,
        sm::SessionContextUsage::NAME,
        sm::CatalogModels::NAME,
        sm::AgentStatusGet::NAME,
    ] {
        assert!(
            doc.contains(&format!("| `{m}` **(M2)** |")),
            "M2 sidecar method {m} missing from doc"
        );
    }
    for f in mx_proto::features::ALL {
        assert!(
            doc.contains(&format!("| `{f}` |")),
            "feature {f} missing from doc"
        );
    }
    for t in [
        "user_message",
        "sdk",
        "turn_started",
        "turn_ended",
        "interaction",
        "interaction_resolved",
        "notice",
        "rollback",
    ] {
        assert!(
            doc.contains(&format!("- `{t} {{")),
            "session event {t} missing from doc"
        );
    }
}

// ---------------------------------------------------------------------------
// Entities

#[test]
fn entities_round_trip() {
    let f = fixture("entities.json");
    let repos: Vec<Repo> = roundtrip_all(&f["Repo"]);
    assert_eq!(
        repos[0].remote_url.as_deref(),
        Some("git@github.com:wilson/multiplex.git")
    );
    assert_eq!(repos[1].remote_url, None);
    assert!(repos[1].settings.delete_branch_on_archive);
    assert_eq!(
        repos[0].settings.effective_files_to_copy(),
        vec![".env*".to_string()]
    );
    assert_eq!(repos[1].settings.effective_files_to_copy().len(), 2);

    roundtrip_all::<RepoSettings>(&f["RepoSettings"]);
    let patches: Vec<RepoSettingsPatch> = roundtrip_all(&f["RepoSettingsPatch"]);
    let mut s = RepoSettings::default();
    s.apply(&patches[1]);
    assert_eq!(s.setup_script, "make setup");
    assert!(s.delete_branch_on_archive);
    s.apply(&patches[0]);
    assert_eq!(s.setup_script, "make setup");

    let ws: Vec<Workspace> = roundtrip_all(&f["Workspace"]);
    assert_eq!(ws[0].state, WorkspaceState::Ready);
    assert_eq!(ws[1].failure.as_ref().unwrap().code, "SETUP_SCRIPT_FAILED");
    assert_eq!(ws[2].state, WorkspaceState::SettingUp);

    let sessions: Vec<Session> = roundtrip_all(&f["Session"]);
    assert_eq!(sessions[0].status, SessionStatus::Working);
    assert_eq!(sessions[0].permission_mode, PermissionMode::AcceptEdits);
    assert_eq!(sessions[1].status, SessionStatus::NeedsPlanReview);
    assert_eq!(
        sessions[2].permission_mode,
        PermissionMode::BypassPermissions
    );

    let settings: Vec<Settings> = roundtrip_all(&f["Settings"]);
    assert_eq!(settings[1].follow_up_behavior, FollowUpBehavior::Queue);
    assert_eq!(settings[1].account.as_ref().unwrap().login, "wilson");
    let patches: Vec<SettingsPatch> = roundtrip_all(&f["SettingsPatch"]);
    let mut s0 = settings[1].clone();
    s0.apply(&patches[1]);
    assert_eq!(s0.follow_up_behavior, FollowUpBehavior::Queue);
    assert!(!s0.notify_on_finish);
    assert!(s0.account.is_some(), "account is never patched");
    // `account` in a patch is ignored, not applied.
    let p: SettingsPatch =
        serde_json::from_value(json!({"account": {"userId": "x", "login": "y"}})).unwrap();
    assert_eq!(p, SettingsPatch::default());

    // M2 settings.
    assert_eq!(settings[2].default_effort, Some(Effort::Xhigh));
    assert!(!settings[2].notify_on_needs_input);
    assert_eq!(settings[2].notification_sound, "Glass");
    assert_eq!(patches[3].default_effort, Some(Some(Effort::High)));
    assert_eq!(patches[4].default_effort, Some(None));
    let mut s2 = settings[2].clone();
    s2.apply(&patches[3]);
    assert_eq!(s2.default_effort, Some(Effort::High));
    assert!(!s2.notify_on_error);
    assert_eq!(s2.notification_sound, "none");
    s2.apply(&patches[4]);
    assert_eq!(s2.default_effort, None, "null clears the default effort");
    s2.apply(&patches[0]);
    assert!(!s2.notify_on_error, "absent keys change nothing");
    // An M1 daemon's settings decode with the M2 defaults.
    let m1: Settings = serde_json::from_value(json!({"workspacesRoot":"/w","defaultPermissionMode":"default","defaultModel":"m","followUpBehavior":"steer","notifyOnFinish":true,"remoteControlEnabled":false})).unwrap();
    assert!(m1.notify_on_needs_input && m1.notify_on_error);
    assert_eq!(m1.notification_sound, "default");
    assert_eq!(m1.default_effort, None);

    // M2 workspace and session fields.
    assert_eq!(ws[3].pinned_at, Some(1764700000000));
    let pr = ws[3].pr.as_ref().unwrap();
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(pr.checks, ChecksSummary::Failing);
    assert_eq!(pr.review_decision, Some(ReviewDecision::ChangesRequested));
    assert_eq!(pr.mergeable, Mergeable::Conflicting);
    assert!(pr.same_as(&PrSummary {
        updated_at: 1,
        ..pr.clone()
    }));
    assert_eq!(ws[4].pr.as_ref().unwrap().state, PrState::Merged);
    assert!(ws[0].pinned_at.is_none() && ws[0].pr.is_none());
    assert_eq!(sessions[4].effort, Some(Effort::Xhigh));
    assert_eq!(sessions[0].effort, None);

    roundtrip_all::<DiffStats>(&f["DiffStats"]);
    let files: Vec<DiffFile> = roundtrip_all(&f["DiffFile"]);
    assert_eq!(files[1].status, DiffFileStatus::Renamed);
    assert_eq!(files[1].old_path.as_deref(), Some("old/name.txt"));
    assert!(files[2].binary);
    assert_eq!(files[0].hunks[0].lines[1].kind, DiffLineKind::Del);
    assert_eq!(files[0].hunks[0].lines[1].new_no, None);
    assert_eq!(
        DiffStats::from_files(&files),
        DiffStats {
            files: 4,
            additions: 1,
            deletions: 3
        }
    );
}

#[test]
fn enums_use_documented_spellings() {
    let pairs: &[(Value, Value)] = &[
        (
            serde_json::to_value(PermissionMode::Default).unwrap(),
            json!("default"),
        ),
        (
            serde_json::to_value(PermissionMode::AcceptEdits).unwrap(),
            json!("acceptEdits"),
        ),
        (
            serde_json::to_value(PermissionMode::Plan).unwrap(),
            json!("plan"),
        ),
        (
            serde_json::to_value(PermissionMode::BypassPermissions).unwrap(),
            json!("bypassPermissions"),
        ),
        (
            serde_json::to_value(WorkspaceState::Initializing).unwrap(),
            json!("initializing"),
        ),
        (
            serde_json::to_value(WorkspaceState::SettingUp).unwrap(),
            json!("settingUp"),
        ),
        (
            serde_json::to_value(WorkspaceState::Ready).unwrap(),
            json!("ready"),
        ),
        (
            serde_json::to_value(WorkspaceState::Failed).unwrap(),
            json!("failed"),
        ),
        (
            serde_json::to_value(WorkspaceState::Archiving).unwrap(),
            json!("archiving"),
        ),
        (
            serde_json::to_value(WorkspaceState::Archived).unwrap(),
            json!("archived"),
        ),
        (
            serde_json::to_value(SessionStatus::Idle).unwrap(),
            json!("idle"),
        ),
        (
            serde_json::to_value(SessionStatus::Working).unwrap(),
            json!("working"),
        ),
        (
            serde_json::to_value(SessionStatus::NeedsPermission).unwrap(),
            json!("needsPermission"),
        ),
        (
            serde_json::to_value(SessionStatus::NeedsAnswer).unwrap(),
            json!("needsAnswer"),
        ),
        (
            serde_json::to_value(SessionStatus::NeedsPlanReview).unwrap(),
            json!("needsPlanReview"),
        ),
        (
            serde_json::to_value(SessionStatus::Cancelling).unwrap(),
            json!("cancelling"),
        ),
        (
            serde_json::to_value(SessionStatus::Error).unwrap(),
            json!("error"),
        ),
        (
            serde_json::to_value(FollowUpBehavior::Steer).unwrap(),
            json!("steer"),
        ),
        (
            serde_json::to_value(FollowUpBehavior::Queue).unwrap(),
            json!("queue"),
        ),
        (
            serde_json::to_value(mx_proto::Decision::AllowSession).unwrap(),
            json!("allowSession"),
        ),
        (
            serde_json::to_value(mx_proto::Decision::ApprovePlan).unwrap(),
            json!("approvePlan"),
        ),
        (
            serde_json::to_value(mx_proto::Decision::RejectPlan).unwrap(),
            json!("rejectPlan"),
        ),
        (
            serde_json::to_value(local::SendDelivery::Started).unwrap(),
            json!("started"),
        ),
        (
            serde_json::to_value(local::SendMode::Auto).unwrap(),
            json!("auto"),
        ),
        (
            serde_json::to_value(mx_proto::NotifyReason::NeedsInput).unwrap(),
            json!("needsInput"),
        ),
        (
            serde_json::to_value(sidecar::EndReason::Closed).unwrap(),
            json!("closed"),
        ),
        (
            serde_json::to_value(mx_proto::ErrorReason::NotAGitRepo).unwrap(),
            json!("NOT_A_GIT_REPO"),
        ),
    ];
    for (got, want) in pairs {
        assert_eq!(got, want);
    }
    // SDK modes we do not expose are rejected.
    assert!(serde_json::from_value::<PermissionMode>(json!("dontAsk")).is_err());
}

// ---------------------------------------------------------------------------
// Chat items

#[test]
fn chat_items_round_trip() {
    let items: Vec<ChatItem> = roundtrip_all(&fixture("chat_items.json"));
    let kinds: std::collections::BTreeSet<_> = items.iter().map(|i| i.kind()).collect();
    assert_eq!(
        kinds.into_iter().collect::<Vec<_>>(),
        [
            "assistant",
            "interaction",
            "notice",
            "thinking",
            "tool",
            "turn",
            "user"
        ]
    );
    for (item, raw) in items
        .iter()
        .zip(fixture("chat_items.json").as_array().unwrap())
    {
        assert_eq!(item.id(), raw["id"].as_str().unwrap());
        assert_eq!(item.ts(), raw["ts"].as_i64().unwrap());
        assert_eq!(item.kind(), raw["kind"].as_str().unwrap());
    }
    // Interaction variants all present.
    let mut seen = std::collections::BTreeSet::new();
    for it in &items {
        if let ChatItem::Interaction { interaction, .. } = it {
            seen.insert(match interaction {
                Interaction::Permission { .. } => "permission",
                Interaction::Question { .. } => "question",
                Interaction::Plan { .. } => "plan",
            });
        }
    }
    assert_eq!(seen.len(), 3);
}

#[test]
fn chat_item_shapes() {
    let item = ChatItem::Tool {
        id: "toolu_1".into(),
        ts: 5,
        name: "Bash".into(),
        summary: "ls".into(),
        input: json!({"command": "ls"}),
        status: mx_proto::ToolStatus::Done,
        output: None,
        parent_tool_use_id: Some("toolu_0".into()),
        duration_ms: None,
        output_truncated: false,
    };
    assert_eq!(
        serde_json::to_value(&item).unwrap(),
        json!({"kind":"tool","id":"toolu_1","ts":5,"name":"Bash","summary":"ls","input":{"command":"ls"},"status":"done","parentToolUseId":"toolu_0"})
    );
    // Unknown kinds and missing required fields are rejected.
    assert!(
        serde_json::from_value::<ChatItem>(json!({"kind":"approval","id":"x","ts":1})).is_err()
    );
    assert!(
        serde_json::from_value::<ChatItem>(json!({"kind":"user","id":"x","ts":1,"text":"t"}))
            .is_err()
    );
    // Unknown extra fields are tolerated (forward compatibility).
    let it: ChatItem =
        serde_json::from_value(json!({"kind":"thinking","id":"x","ts":1,"text":"t","future":true}))
            .unwrap();
    assert_eq!(it.id(), "x");
}

#[test]
fn interaction_resolutions_round_trip() {
    let rs: Vec<InteractionResolution> = roundtrip_all(&fixture("interaction_resolutions.json"));
    assert_eq!(rs.len(), 7, "one per decision");
    assert_eq!(rs[4].answers.as_ref().unwrap()["Q2"], "B, C");
}

// ---------------------------------------------------------------------------
// Session events

#[test]
fn session_events_round_trip() {
    let fx = fixture("session_events.json");
    let events: Vec<SessionEvent> = roundtrip_all(&fx);
    for (ev, raw) in events.iter().zip(fx.as_array().unwrap()) {
        assert_eq!(ev.kind(), raw["type"].as_str().unwrap());
        let (kind, payload) = ev.to_parts();
        assert!(payload.get("type").is_none());
        assert_eq!(&SessionEvent::from_parts(kind, payload).unwrap(), ev);
    }
    // The raw SDK message is kept unmodified.
    let SessionEvent::Sdk { message } = &events[2] else {
        panic!()
    };
    assert_eq!(message, &fx[2]["message"]);
    // `messageIds` is optional and omitted when empty.
    let SessionEvent::TurnStarted { message_ids, .. } = &events[4] else {
        panic!()
    };
    assert!(message_ids.is_empty());
    assert!(events[4].to_parts().1.get("messageIds").is_none());
    let SessionEvent::TurnStarted { message_ids, .. } = &events[5] else {
        panic!()
    };
    assert_eq!(message_ids, &["m7".to_owned(), "m8".to_owned()]);
}

// ---------------------------------------------------------------------------
// Notifications (§2.6)

#[test]
fn events_round_trip() {
    let fx = fixture("events.json");
    let events: Vec<Event> = roundtrip_all(&fx);
    for (ev, raw) in events.iter().zip(fx.as_array().unwrap()) {
        assert_eq!(ev.kind(), raw["type"].as_str().unwrap());
        assert_eq!(ev.topic.to_string(), raw["topic"].as_str().unwrap());
        // Through a full `event` notification frame.
        let n = Notification::of::<lm::EventNotification>(ev).unwrap();
        let frame = encode_frame(&n).unwrap();
        let Message::Notification(back) = decode_frame(&frame).unwrap() else {
            panic!()
        };
        assert_eq!(back.method, "event");
        assert_eq!(&back.parse_params::<Event>().unwrap(), ev);
    }
    assert_eq!(
        events[5],
        Event::new(Topic::session("s1"), EventBody::Reset)
    );
    assert_eq!(
        serde_json::to_value(Event::new(Topic::pty("p1"), EventBody::Exit { code: 1 })).unwrap(),
        json!({"topic":"pty:p1","type":"exit","code":1})
    );
    assert!(serde_json::from_value::<Event>(json!({"topic":"state","type":"bogus"})).is_err());
    assert!(serde_json::from_value::<Event>(json!({"topic":"nope","type":"reset"})).is_err());
}

// ---------------------------------------------------------------------------
// Local API methods

fn check_method<M>(case: &Value)
where
    M: RpcMethod,
    M::Params: PartialEq + Debug,
    M::Result: PartialEq + Debug,
{
    let params: M::Params = roundtrip(&case["params"]);
    // Through a request frame.
    let req = Request::of::<M>(Id::from("req-1"), &params).unwrap();
    let frame = encode_frame(&req).unwrap();
    let Message::Request(back) = decode_frame(&frame).unwrap() else {
        panic!()
    };
    assert_eq!(back.method, M::NAME);
    assert_eq!(back.parse_params::<M::Params>().unwrap(), params);

    if let Some(result) = case.get("result") {
        let r: M::Result = roundtrip(result);
        let resp = Response::ok(Id::from("req-1"), &r).unwrap();
        let Message::Response(back) = decode_frame(&encode_frame(&resp).unwrap()).unwrap() else {
            panic!()
        };
        assert_eq!(back.into_result::<M::Result>().unwrap(), r);
    }
    if let Some(error) = case.get("error") {
        let e: ErrorObject = roundtrip(error);
        assert!(e.reason().is_some(), "fixture errors carry a known reason");
        let resp = Response::err(Some(Id::Number(9)), e.clone());
        let Message::Response(back) = decode_frame(&encode_frame(&resp).unwrap()).unwrap() else {
            panic!()
        };
        let err = back.into_result::<M::Result>().unwrap_err();
        assert_eq!(err.reason(), e.reason());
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
fn local_methods_round_trip() {
    let fx = fixture("local_methods.json");
    let mut covered = std::collections::BTreeSet::new();
    for case in fx.as_array().unwrap() {
        let method = case["method"].as_str().unwrap();
        covered.insert(method.to_owned());
        dispatch!(
            method,
            case,
            [
                lm::Hello,
                lm::StateGet,
                lm::SettingsUpdate,
                lm::RepoAdd,
                lm::RepoUpdate,
                lm::RepoRemove,
                lm::RepoBranches,
                lm::WorkspaceCreate,
                lm::WorkspaceRetry,
                lm::WorkspaceArchive,
                lm::WorkspaceRestore,
                lm::WorkspaceDiff,
                lm::WorkspaceDiffTurn,
                lm::WorkspaceCreatePr,
                lm::WorkspaceRunScript,
                lm::SessionCreate,
                lm::SessionItems,
                lm::SessionSend,
                lm::SessionCancelQueued,
                lm::SessionInterrupt,
                lm::SessionSetConfig,
                lm::SessionResolve,
                lm::SessionRollback,
                lm::PtyOpen,
                lm::PtyAttach,
                lm::PtyList,
                lm::PtyWrite,
                lm::PtyResize,
                lm::PtyAck,
                lm::PtyClose,
                lm::Subscribe,
                lm::Unsubscribe,
                lm::AccountSignInStart,
                lm::AccountSignInComplete,
                lm::AccountSignOut,
                lm::ModelsList,
                lm::WorkspaceUpdate,
                lm::WorkspaceFiles,
                lm::WorkspaceReadFile,
                lm::WorkspaceAddAttachment,
                lm::WorkspaceRemoveAttachment,
                lm::WorkspaceCommands,
                lm::WorkspaceGitStatus,
                lm::WorkspaceCommit,
                lm::WorkspacePush,
                lm::WorkspaceSync,
                lm::WorkspacePrStatus,
                lm::WorkspaceMergePr,
                lm::SessionContextUsage,
                lm::SessionToolOutput,
                lm::SessionUpdateQueued,
                lm::SessionPromoteQueued,
                lm::AgentStatusGet,
                lm::AccountMeGet,
                lm::DaemonShutdown,
            ]
        );
    }
    let all: std::collections::BTreeSet<String> = lm::ALL.iter().map(|s| s.to_string()).collect();
    assert_eq!(covered, all, "fixtures cover exactly the methods of §2.5");
}

#[test]
fn parameterless_methods_accept_missing_params() {
    for line in [
        r#"{"jsonrpc":"2.0","id":1,"method":"state.get"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"state.get","params":null}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"account.signOut","params":{}}"#,
    ] {
        let Message::Request(r) = decode_frame(line.as_bytes()).unwrap() else {
            panic!()
        };
        assert_eq!(r.parse_params::<Empty>().unwrap(), Empty {});
    }
}

#[test]
fn invalid_params_are_reported() {
    let req = Request::new(1i64, "session.send", json!({"sessionId": "s1"})).unwrap();
    let err = req.parse_params::<local::SessionSendParams>().unwrap_err();
    assert_eq!(err.code, rpc::codes::INVALID_PARAMS);
    let req = Request::new(1i64, "subscribe", json!({"topics": ["bogus"]})).unwrap();
    assert!(req.parse_params::<local::TopicsParams>().is_err());
}

// ---------------------------------------------------------------------------
// Sidecar protocol

fn check_notification<N>(case: &Value)
where
    N: RpcNotification,
    N::Params: PartialEq + Debug,
{
    let params: N::Params = roundtrip(&case["params"]);
    let n = Notification::of::<N>(&params).unwrap();
    let Message::Notification(back) = decode_frame(&encode_frame(&n).unwrap()).unwrap() else {
        panic!()
    };
    assert_eq!(back.method, N::NAME);
    assert_eq!(back.parse_params::<N::Params>().unwrap(), params);
}

#[test]
fn sidecar_round_trip() {
    let fx = fixture("sidecar.json");
    let boots: Vec<SidecarBoot> = roundtrip_all(&fx["boot"]);
    assert_eq!(
        boots[1].claude_path.as_deref(),
        Some("/opt/claude/bin/claude")
    );
    roundtrip_all::<SidecarReady>(&fx["ready"]);

    for case in fx["requests"].as_array().unwrap() {
        let method = case["method"].as_str().unwrap();
        dispatch!(
            method,
            case,
            [
                sm::SessionStart,
                sm::SessionSend,
                sm::SessionInterrupt,
                sm::SessionSetPermissionMode,
                sm::SessionSetModel,
                sm::SessionStop,
                sm::Complete,
                sm::Shutdown,
                sm::SessionPermission,
                sm::SessionToolGate,
                sm::SessionSetEffort,
                sm::SessionCommands,
                sm::SessionContextUsage,
                sm::CatalogModels,
                sm::AgentStatusGet,
            ]
        );
    }

    for case in fx["notifications"].as_array().unwrap() {
        match case["method"].as_str().unwrap() {
            m if m == sm::SessionMessage::NAME => check_notification::<sm::SessionMessage>(case),
            m if m == sm::SessionEnded::NAME => check_notification::<sm::SessionEnded>(case),
            m if m == sm::SessionSteerReceipt::NAME => {
                check_notification::<sm::SessionSteerReceipt>(case)
            }
            m if m == sm::SessionSteerUnconsumed::NAME => {
                check_notification::<sm::SessionSteerUnconsumed>(case)
            }
            m if m == rpc::CancelRequest::NAME => {
                check_notification::<rpc::CancelRequest>(case);
                let p: CancelRequestParams =
                    serde_json::from_value(case["params"].clone()).unwrap();
                assert!(matches!(p.id, Id::Number(_) | Id::String(_)));
            }
            other => panic!("unexpected notification {other}"),
        }
    }
}

#[test]
fn sidecar_session_start_defaults() {
    // Optional and defaulted fields may be omitted by the daemon.
    let p: sidecar::SessionStartParams =
        serde_json::from_value(json!({"sessionId":"s","cwd":"/w","permissionMode":"default"}))
            .unwrap();
    assert!(p.env.is_empty() && p.allowed_write_roots.is_empty() && p.resume.is_none());
}

#[test]
fn permission_results_match_sdk_shape() {
    use sidecar::PermissionResult;
    let allow: PermissionResult =
        serde_json::from_value(json!({"behavior":"allow","updatedInput":{"a":1}})).unwrap();
    assert!(allow.is_allow());
    let deny: PermissionResult =
        serde_json::from_value(json!({"behavior":"deny","message":"no","interrupt":true})).unwrap();
    assert_eq!(deny, PermissionResult::deny_and_interrupt("no"));
    assert!(serde_json::from_value::<PermissionResult>(json!({"behavior":"deny"})).is_err());
    assert!(serde_json::from_value::<PermissionResult>(json!({"behavior":"ask"})).is_err());
}

// ---------------------------------------------------------------------------
// Raw frames

#[test]
fn rpc_frames_round_trip() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/rpc_frames.jsonl"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let mut decoder = rpc::FrameDecoder::new();
    decoder.push(text.as_bytes());
    let mut n = 0;
    for line in text.lines() {
        let msg = decoder.next_message().unwrap().unwrap();
        assert_eq!(msg, decode_frame(line.as_bytes()).unwrap());
        // Re-encoding reproduces the same JSON as one terminated line.
        let encoded = encode_frame(&msg).unwrap();
        let encoded = std::str::from_utf8(&encoded).unwrap();
        assert!(encoded.ends_with('\n') && encoded.matches('\n').count() == 1);
        assert_eq!(as_value(encoded), as_value(line));
        n += 1;
    }
    assert!(decoder.next_message().is_none());
    assert_eq!(n, 7);
}

#[test]
fn error_object_for_already_resolved() {
    let by = mx_proto::ResolvedBy {
        client_kind: "relay".into(),
        name: "iPhone".into(),
    };
    let e = ErrorObject::app_data(
        mx_proto::ErrorData::new(ErrorReason::AlreadyResolved).with("by", &by),
        "Already resolved",
    );
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({"code":-32000,"message":"Already resolved","data":{"reason":"ALREADY_RESOLVED","by":{"clientKind":"relay","name":"iPhone"}}})
    );
    let data = e.error_data().unwrap();
    let back: mx_proto::ResolvedBy = serde_json::from_value(data.extra["by"].clone()).unwrap();
    assert_eq!(back, by);
}

// ---------------------------------------------------------------------------
// Ports and summaries

#[test]
fn port_fixtures() {
    for case in fixture("ports.json").as_array().unwrap() {
        let number = case["number"].as_u64().unwrap() as u32;
        let key = case["repoKey"].as_str().unwrap();
        let want = case["portBase"].as_u64().unwrap() as u16;
        assert_eq!(mx_proto::port_base(number, key), want, "{case}");
    }
    let key = mx_proto::repo_key(Some("git@github.com:Wilson/Multiplex.git"), "multiplex");
    assert_eq!(key, "wilson/multiplex");
    assert_eq!(mx_proto::port_base(1, &key), 59820);
}

#[test]
fn tool_summary_fixtures() {
    for case in fixture("tool_summaries.json").as_array().unwrap() {
        let got = mx_proto::summarize_tool(
            case["name"].as_str().unwrap(),
            &case["input"],
            case["root"].as_str().unwrap(),
        );
        assert_eq!(got, case["summary"].as_str().unwrap(), "{case}");
        assert!(!got.contains('\n'), "summaries are one line");
    }
}

#[test]
fn long_json_summaries_are_capped() {
    let input = json!({"payload": "x".repeat(500)});
    let s = mx_proto::summarize_tool("mcp__x__y", &input, "/w");
    assert_eq!(s.chars().count(), 140);
    assert!(s.ends_with('…'));
    assert!(s.starts_with("{\"payload\":\"xxx"));
    let short = mx_proto::summarize_tool("Custom", &json!({"a": 1}), "/w");
    assert_eq!(short, "{\"a\":1}");
    // Multi-byte characters are counted as characters, not bytes.
    let s = mx_proto::summarize_tool("X", &json!({"k": "é".repeat(300)}), "/w");
    assert_eq!(s.chars().count(), 140);
}
