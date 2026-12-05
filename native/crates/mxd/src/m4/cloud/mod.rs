//! Cloud, M4 (protocols §6.4.7; owner: cloud): org settings, managed
//! settings, org MCP servers, snippets, prompts and templates, and HTML
//! artifact publishing.
//!
//! - [`org`]: the `org.*` methods and the per-org caches
//!   (`cache.org.<orgId>.{settings,snippets,mcp,templates,name}`), refreshed
//!   on sign-in, on an org switch, on an uplink `org.*` event and every 10
//!   minutes. Reads answer from the cache with `stale: true` while offline.
//! - Managed settings: the active **team** org's `ManagedSettings` are read
//!   from its cache and applied by [`apply_managed`] (forced values and
//!   `Settings.managed`), [`check_managed`] (refuses changes to controlled
//!   keys) and [`clamp_permission_mode`].
//! - [`artifacts`]: the `artifact.*` methods (publishing workspace files
//!   from `.multiplex/`, versions, visibility, comments).

pub mod artifacts;
pub mod markdown;
pub mod org;

use std::sync::{Arc, Mutex};

use mx_proto::m3::chat::{Snippet, SnippetSource};
use mx_proto::m3::shared::Prompts;
use mx_proto::m4::ManagedSettings;
use mx_proto::m4::cloud::{ArtifactTemplate, OrgMcpServer, OrgSettingsResult};
use mx_proto::m4::shared::{ManagedState, internal_keys, permission_rank};
use mx_proto::{ErrorReason, EventBody, PermissionMode, Settings, SettingsPatch, Topic};
use mx_store::Queries;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::Params;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Cloud's M4 daemon-wide state.
#[derive(Default)]
pub struct State {
    /// The cache refresh loop (see [`org::refresh_loop`]).
    task: Mutex<Option<JoinHandle<()>>>,
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    if method.starts_with("org.") {
        return org::dispatch(d, method, p).await;
    }
    if method.starts_with("artifact.") {
        return artifacts::dispatch(d, method, p).await;
    }
    None
}

/// `orgSettings`, `managedSettings`, `orgContent`, `artifactPublishing`.
pub fn features(_d: &Daemon) -> Vec<&'static str> {
    mx_proto::features::m4::CLOUD.to_vec()
}

pub fn start(d: &Arc<Daemon>) {
    let weak = Arc::downgrade(d);
    let task = tokio::spawn(org::refresh_loop(weak));
    *d.m4.cloud.task.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
}

pub async fn shutdown(d: &Arc<Daemon>) {
    if let Some(t) =
        d.m4.cloud
            .task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    {
        t.abort();
    }
}

/// An uplink `team` event whose `data.kind` starts with `org.` (the
/// router in `crate::cloud`): refetch that org's settings or content.
/// Returns at once; the fetch runs on its own task.
pub fn on_uplink_event(d: &Arc<Daemon>, data: Value) {
    let Some(kind) = data.get("kind").and_then(Value::as_str) else {
        return;
    };
    let Some(what) = org::Content::from_kind(kind) else {
        return;
    };
    let Some(org_id) = data
        .get("orgId")
        .and_then(Value::as_str)
        .filter(|o| !o.is_empty())
    else {
        return;
    };
    let (d, org_id) = (d.clone(), org_id.to_owned());
    tokio::spawn(async move {
        if let Err(e) = org::refresh(&d, &org_id, &[what]).await {
            tracing::debug!(org = %org_id, "org refresh after {kind:?}: {}", e.message(), kind = what);
        }
    });
}

// ---- the active org -----------------------------------------------------------------

/// The active **team** org of these settings: the stored `activeOrgId`
/// unless it is the personal org (whose id is the user's). Its caches are
/// cleared on sign-out ([`org::refresh_loop`]), so a signed-out daemon has
/// no managed settings.
pub(crate) fn active_team_org(s: &Settings) -> Option<String> {
    let personal = s.account.as_ref().map(|a| a.user_id.as_str());
    s.m3.active_org_id
        .clone()
        .filter(|o| !o.is_empty() && Some(o.as_str()) != personal)
}

/// The active org's id (team or personal), if any.
fn active_org(d: &Daemon) -> Option<String> {
    d.store
        .read(|r| r.get_settings())
        .ok()?
        .m3
        .active_org_id
        .filter(|o| !o.is_empty())
}

fn settings_now(d: &Daemon) -> Option<Settings> {
    d.store.read(|r| r.get_settings()).ok()
}

/// A cached org value (internal settings key), if present and decodable.
pub(crate) fn cached<T: DeserializeOwned>(d: &Daemon, key: &str) -> Option<T> {
    let raw = d.store.read(|r| r.get_internal(key)).ok()??;
    serde_json::from_str(&raw).ok()
}

/// The managed settings of `org_id` from its cache (`None`: none set).
fn managed_of(d: &Daemon, org_id: &str) -> Option<ManagedSettings> {
    cached::<OrgSettingsResult>(d, &internal_keys::org_settings(org_id))
        .map(|s| s.managed)
        .filter(|m| *m != ManagedSettings::default())
}

// ---- managed settings (m4-plan §4.5; callers: foundation, chat, agent) -------------

/// The active org's managed settings (`None`: personal org, signed out, or
/// none set).
pub fn managed(d: &Daemon) -> Option<ManagedSettings> {
    let s = settings_now(d)?;
    managed_of(d, &active_team_org(&s)?)
}

/// What `apply` does to settings under `m` (pure; tested below).
pub fn apply_to(settings: &mut Settings, org_id: &str, org_name: &str, m: &ManagedSettings) {
    if let Some(mode) = m.default_permission_mode {
        settings.default_permission_mode = mode;
    }
    if let Some(max) = m.max_permission_mode
        && permission_rank(settings.default_permission_mode) > permission_rank(max)
    {
        settings.default_permission_mode = max;
    }
    if m.enterprise_privacy == Some(true) {
        settings.m3.enterprise_privacy = true;
    }
    if m.allow_agents_edit_workspaces == Some(false) {
        settings.m3.allow_agents_edit_workspaces = false;
    }
    if m.allow_agents_use_previews == Some(false) {
        settings.m4.allow_agents_use_previews = false;
    }
    if let Some(model) = m.default_model.as_ref().filter(|x| !x.is_empty()) {
        settings.default_model = model.clone();
    }
    settings.m4.managed = Some(ManagedState {
        org_id: org_id.to_owned(),
        org_name: org_name.to_owned(),
        keys: m.controlled_keys(),
        max_permission_mode: m.max_permission_mode,
    });
}

/// The display name of an org from its cache (refreshed with `/v1/me`).
pub(crate) fn org_name(d: &Daemon, org_id: &str) -> String {
    cached::<String>(d, &org::name_key(org_id))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "your organization".to_owned())
}

/// Fills `Settings.managed` and the forced values (state.get, settings
/// deltas, settings.update results).
pub fn apply_managed(d: &Daemon, settings: &mut Settings) {
    settings.m4.managed = None;
    let Some(org_id) = active_team_org(settings) else {
        return;
    };
    let Some(m) = managed_of(d, &org_id) else {
        return;
    };
    apply_to(settings, &org_id, &org_name(d, &org_id), &m);
}

/// The stored settings with the active org's managed values applied: what
/// the daemon itself must obey (privacy, agent gates, default model and
/// permission mode). Same as `Daemon::settings`.
pub async fn effective_settings(d: &Daemon) -> ApiResult<Settings> {
    d.settings().await
}

/// [`effective_settings`] for code that already read the raw settings
/// inside a store transaction.
pub fn effective(d: &Daemon, mut settings: Settings) -> Settings {
    apply_managed(d, &mut settings);
    settings
}

/// Which keys of `patch` the managed settings refuse (pure; tested below).
/// A patch that writes the forced value itself is allowed.
pub fn refused_keys(m: &ManagedSettings, patch: &SettingsPatch) -> Vec<&'static str> {
    let mut out = Vec::new();
    if let Some(mode) = patch.default_permission_mode {
        let fixed = m.default_permission_mode.is_some_and(|f| f != mode);
        let above = m
            .max_permission_mode
            .is_some_and(|max| permission_rank(mode) > permission_rank(max));
        if fixed || above {
            out.push("defaultPermissionMode");
        }
    }
    if m.enterprise_privacy == Some(true) && patch.m3.enterprise_privacy == Some(false) {
        out.push("enterprisePrivacy");
    }
    if m.allow_agents_edit_workspaces == Some(false)
        && patch.m3.allow_agents_edit_workspaces == Some(true)
    {
        out.push("allowAgentsEditWorkspaces");
    }
    if m.allow_agents_use_previews == Some(false)
        && patch.m4.allow_agents_use_previews == Some(true)
    {
        out.push("allowAgentsUsePreviews");
    }
    if let (Some(forced), Some(model)) = (&m.default_model, &patch.default_model)
        && forced != model
    {
        out.push("defaultModel");
    }
    out
}

/// Refuses a `settings.update` of a managed key (`INVALID_STATE`
/// `kind: "managed"`, `data.keys` lists them).
pub fn check_managed(d: &Daemon, patch: &SettingsPatch) -> ApiResult<()> {
    let Some(s) = settings_now(d) else {
        return Ok(());
    };
    let Some(org_id) = active_team_org(&s) else {
        return Ok(());
    };
    let Some(m) = managed_of(d, &org_id) else {
        return Ok(());
    };
    let keys = refused_keys(&m, patch);
    if keys.is_empty() {
        return Ok(());
    }
    let name = org_name(d, &org_id);
    let mut e = ApiError::kinded(
        ErrorReason::InvalidState,
        "managed",
        format!("{name} manages this setting ({})", keys.join(", ")),
    );
    if let Some(Value::Object(data)) = e.0.data.as_mut() {
        data.insert("keys".into(), json!(keys));
        data.insert("orgId".into(), json!(org_id));
    }
    Err(e)
}

/// `mode` under `max` (pure).
pub fn clamp_mode(mode: PermissionMode, max: Option<PermissionMode>) -> PermissionMode {
    match max {
        Some(max) if permission_rank(mode) > permission_rank(max) => max,
        _ => mode,
    }
}

/// Clamps a permission mode to the org's `maxPermissionMode`.
pub fn clamp_permission_mode(d: &Daemon, mode: PermissionMode) -> PermissionMode {
    clamp_mode(mode, managed(d).and_then(|m| m.max_permission_mode))
}

/// Publishes the current settings (with the managed values applied) on
/// `state` at the current revision, after the managed settings changed
/// without a stored settings change.
pub(crate) fn publish_settings(d: &Daemon) {
    let Ok((revision, mut settings)) = d
        .store
        .read(|r| Ok((r.current_revision()?, r.get_settings()?)))
    else {
        return;
    };
    apply_managed(d, &mut settings);
    d.hub.publish(
        Topic::State,
        EventBody::Upsert {
            revision,
            repos: None,
            workspaces: None,
            sessions: None,
            settings: Some(settings),
            sections: None,
            projects: None,
        },
    );
}

// ---- org content (callers: chat, git, agent) ---------------------------------------

/// The active org's prompts (layered under user and repo prompts).
pub fn org_prompts(d: &Daemon) -> Prompts {
    settings_now(d)
        .as_ref()
        .and_then(active_team_org)
        .and_then(|o| cached::<OrgSettingsResult>(d, &internal_keys::org_settings(&o)))
        .map(|s| s.prompts)
        .unwrap_or_default()
}

/// The active org's snippets, marked `source: "org"`.
pub fn org_snippets(d: &Daemon) -> Vec<Snippet> {
    let Some(org) = active_org(d) else {
        return Vec::new();
    };
    cached::<Vec<Snippet>>(d, &internal_keys::org_snippets(&org))
        .unwrap_or_default()
        .into_iter()
        .map(|mut s| {
            s.source = Some(SnippetSource::Org);
            s.org_id = Some(org.clone());
            s
        })
        .collect()
}

/// The active org's MCP servers.
pub fn org_mcp_servers(d: &Daemon) -> Vec<OrgMcpServer> {
    active_org(d)
        .and_then(|o| cached(d, &internal_keys::org_mcp(&o)))
        .unwrap_or_default()
}

/// The active org's artifact templates.
pub fn org_templates(d: &Daemon) -> Vec<ArtifactTemplate> {
    active_org(d)
        .and_then(|o| cached(d, &internal_keys::org_templates(&o)))
        .unwrap_or_default()
}

/// One template's HTML of the active org (fetched from the cloud).
pub async fn org_template_html(d: &Arc<Daemon>, id: &str) -> ApiResult<String> {
    let org =
        active_org(d).ok_or_else(|| ApiError::not_found(format!("template {id} not found")))?;
    if !org_templates(d).iter().any(|t| t.id == id) {
        return Err(ApiError::not_found(format!("template {id} not found")));
    }
    org::template_html(d, &org, id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use mx_proto::Account;

    fn settings(active: Option<&str>) -> Settings {
        let mut s: Settings = serde_json::from_value(json!({
            "workspacesRoot": "/tmp", "defaultPermissionMode": "bypassPermissions",
            "defaultModel": "sonnet", "followUpBehavior": "queue", "notifyOnFinish": true,
            "remoteControlEnabled": false
        }))
        .unwrap();
        s.account = Some(Account {
            user_id: "u1".into(),
            login: "octo".into(),
            avatar_url: None,
        });
        s.m3.active_org_id = active.map(str::to_owned);
        s
    }

    #[test]
    fn team_org_only() {
        assert_eq!(
            active_team_org(&settings(Some("org-1"))).as_deref(),
            Some("org-1")
        );
        assert_eq!(active_team_org(&settings(Some("u1"))), None);
        assert_eq!(active_team_org(&settings(None)), None);
        let mut no_account = settings(Some("org-1"));
        no_account.account = None;
        assert_eq!(active_team_org(&no_account).as_deref(), Some("org-1"));
    }

    #[test]
    fn forced_values_and_state() {
        let mut s = settings(Some("org-1"));
        s.m3.enterprise_privacy = false;
        s.m3.allow_agents_edit_workspaces = true;
        s.m4.allow_agents_use_previews = true;
        let m = ManagedSettings {
            max_permission_mode: Some(PermissionMode::AcceptEdits),
            enterprise_privacy: Some(true),
            allow_agents_edit_workspaces: Some(false),
            allow_agents_use_previews: Some(false),
            default_model: Some("opus".into()),
            ..Default::default()
        };
        apply_to(&mut s, "org-1", "Acme", &m);
        assert_eq!(s.default_permission_mode, PermissionMode::AcceptEdits);
        assert!(s.m3.enterprise_privacy);
        assert!(!s.m3.allow_agents_edit_workspaces);
        assert!(!s.m4.allow_agents_use_previews);
        assert_eq!(s.default_model, "opus");
        let st = s.m4.managed.unwrap();
        assert_eq!(st.org_name, "Acme");
        assert_eq!(st.max_permission_mode, Some(PermissionMode::AcceptEdits));
        assert_eq!(
            st.keys,
            vec![
                "defaultPermissionMode",
                "enterprisePrivacy",
                "allowAgentsEditWorkspaces",
                "allowAgentsUsePreviews",
                "defaultModel"
            ]
        );
        // A fixed default wins over the stored one.
        let mut s = settings(Some("org-1"));
        s.default_permission_mode = PermissionMode::Plan;
        apply_to(
            &mut s,
            "org-1",
            "Acme",
            &ManagedSettings {
                default_permission_mode: Some(PermissionMode::Default),
                ..Default::default()
            },
        );
        assert_eq!(s.default_permission_mode, PermissionMode::Default);
    }

    #[test]
    fn refusals() {
        let m = ManagedSettings {
            max_permission_mode: Some(PermissionMode::AcceptEdits),
            enterprise_privacy: Some(true),
            default_model: Some("opus".into()),
            ..Default::default()
        };
        let patch = |v: Value| -> SettingsPatch { serde_json::from_value(v).unwrap() };
        assert!(refused_keys(&m, &patch(json!({"defaultPermissionMode": "plan"}))).is_empty());
        assert!(
            refused_keys(&m, &patch(json!({"defaultPermissionMode": "acceptEdits"}))).is_empty()
        );
        assert_eq!(
            refused_keys(
                &m,
                &patch(json!({"defaultPermissionMode": "bypassPermissions"}))
            ),
            vec!["defaultPermissionMode"]
        );
        assert_eq!(
            refused_keys(&m, &patch(json!({"enterprisePrivacy": false}))),
            vec!["enterprisePrivacy"]
        );
        assert!(refused_keys(&m, &patch(json!({"enterprisePrivacy": true}))).is_empty());
        assert_eq!(
            refused_keys(&m, &patch(json!({"defaultModel": "haiku"}))),
            vec!["defaultModel"]
        );
        assert!(
            refused_keys(
                &m,
                &patch(json!({"defaultModel": "opus", "notifyOnFinish": false}))
            )
            .is_empty()
        );
        // Unmanaged keys pass.
        assert!(refused_keys(&m, &patch(json!({"allowAgentsEditWorkspaces": true}))).is_empty());
    }

    #[test]
    fn clamps() {
        use PermissionMode::*;
        assert_eq!(
            clamp_mode(BypassPermissions, Some(AcceptEdits)),
            AcceptEdits
        );
        assert_eq!(clamp_mode(Auto, Some(AcceptEdits)), AcceptEdits);
        assert_eq!(clamp_mode(Plan, Some(AcceptEdits)), Plan);
        assert_eq!(clamp_mode(Default, Some(Plan)), Plan);
        assert_eq!(clamp_mode(BypassPermissions, None), BypassPermissions);
    }
}
