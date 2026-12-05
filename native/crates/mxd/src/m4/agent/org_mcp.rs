//! Org MCP servers in `mcp.*` and sessions (protocols.md §6.4.5).
//!
//! The active org's servers (`m4::cloud::org_mcp_servers`, from the org
//! cache) are listed after the local ones as `scope: "org"`,
//! `source: "org"`, `id: "org:<serverId>"`. They are read-only except
//! `enabled`, a per-user override kept in the internal settings key
//! `mcp.orgDisabled` (a JSON array of org server ids). A local server with
//! the same name (case-insensitive) wins: the org one is listed with
//! `shadowed: true` and never reaches a session. OAuth runs through the M3
//! flow per user (tokens in the Keychain under the `org:<id>` server id);
//! the status of each org server lives in memory.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use mx_proto::ErrorReason;
use mx_proto::m3::agent::{McpAuth, McpScope, McpServer, McpServerStatus, McpSource, McpTransport};
use mx_proto::m4::cloud::{OrgMcpAuth, OrgMcpServer, OrgMcpTransport};
use mx_proto::m4::shared::internal_keys::MCP_ORG_DISABLED;
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

pub const ORG_PREFIX: &str = "org:";
/// `data.kind` of an edit an org server doesn't allow.
pub const ORG_SERVER: &str = "orgServer";

/// The live status of an org server (it has no row of its own).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrgStatus {
    pub status: McpServerStatus,
    pub error: Option<String>,
    pub tool_count: Option<u32>,
    pub updated_at: i64,
}

/// Org server statuses by `org:<id>`.
#[derive(Default)]
pub struct OrgMcpState {
    statuses: Mutex<HashMap<String, OrgStatus>>,
}

pub fn is_org_id(id: &str) -> bool {
    id.starts_with(ORG_PREFIX)
}

pub fn org_id_of(server_id: &str) -> String {
    format!("{ORG_PREFIX}{server_id}")
}

pub fn refused(what: &str) -> ApiError {
    ApiError::kinded(
        ErrorReason::InvalidState,
        ORG_SERVER,
        format!("Your organization manages this server; you can only turn it on or off ({what})."),
    )
}

/// The org server ids the user turned off.
pub fn disabled(d: &Daemon) -> BTreeSet<String> {
    d.store
        .read(|r| r.get_internal(MCP_ORG_DISABLED))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

/// One org server as an `McpServer` (without `shadowed`).
pub fn to_server(
    o: &OrgMcpServer,
    disabled: &BTreeSet<String>,
    status: Option<&OrgStatus>,
    signed_in: bool,
) -> McpServer {
    let auth = match o.auth {
        OrgMcpAuth::None => McpAuth::None,
        OrgMcpAuth::Oauth => McpAuth::Oauth,
    };
    let (status, error, tool_count, updated_at) = match status {
        Some(s) => (
            s.status,
            s.error.clone(),
            s.tool_count,
            s.updated_at.max(o.updated_at),
        ),
        None if auth == McpAuth::Oauth && !signed_in => {
            (McpServerStatus::NeedsAuth, None, None, o.updated_at)
        }
        None => (McpServerStatus::Unknown, None, None, o.updated_at),
    };
    McpServer {
        id: org_id_of(&o.id),
        name: o.name.clone(),
        url: o.url.clone(),
        transport: match o.transport {
            OrgMcpTransport::Http => McpTransport::Http,
            OrgMcpTransport::Sse => McpTransport::Sse,
        },
        auth,
        header_names: Vec::new(),
        client_id: None,
        scope: McpScope::Org,
        repo_id: None,
        enabled: !disabled.contains(&o.id),
        source: McpSource::Org,
        status,
        error,
        tool_count,
        updated_at,
        org_id: Some(o.org_id.clone()),
        shadowed: None,
    }
}

/// The active org's servers as listed by `mcp.list`, marked `shadowed`
/// where a local server has the same name.
pub fn servers(
    d: &Daemon,
    local: &[McpServer],
    signed_in: impl Fn(&str) -> bool,
) -> Vec<McpServer> {
    let org = crate::m4::cloud::org_mcp_servers(d);
    if org.is_empty() {
        return Vec::new();
    }
    let off = disabled(d);
    let statuses =
        d.m4.agent
            .org_mcp
            .statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
    let names: BTreeSet<String> = local.iter().map(|s| s.name.to_lowercase()).collect();
    org.iter()
        .map(|o| {
            let id = org_id_of(&o.id);
            let mut s = to_server(o, &off, statuses.get(&id), signed_in(&id));
            if names.contains(&o.name.to_lowercase()) {
                s.shadowed = Some(true);
            }
            s
        })
        .collect()
}

/// One org server by `org:<id>` (`NOT_FOUND` when the org no longer has it).
pub fn find(d: &Daemon, id: &str, signed_in: bool) -> ApiResult<McpServer> {
    let raw = id.strip_prefix(ORG_PREFIX).unwrap_or(id);
    let o = crate::m4::cloud::org_mcp_servers(d)
        .into_iter()
        .find(|o| o.id == raw)
        .ok_or_else(|| ApiError::not_found(format!("MCP server {id} not found")))?;
    let status =
        d.m4.agent
            .org_mcp
            .statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned();
    Ok(to_server(&o, &disabled(d), status.as_ref(), signed_in))
}

/// Records an org server's status (test, connect, sign-in).
pub fn set_status(
    d: &Daemon,
    id: &str,
    status: McpServerStatus,
    error: Option<String>,
    tool_count: Option<u32>,
) {
    let mut map =
        d.m4.agent
            .org_mcp
            .statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    let prev = map.get(id).and_then(|s| s.tool_count);
    let tool_count = if tool_count.is_some() || status != McpServerStatus::Connected {
        tool_count
    } else {
        prev
    };
    map.insert(
        id.to_owned(),
        OrgStatus {
            status,
            error,
            tool_count,
            updated_at: crate::now_ms(),
        },
    );
}

/// `mcp.update {id: "org:…", enabled}`: the read-modify-write of the
/// override list runs inside one store write, so two quick toggles of
/// different servers both stick.
pub async fn set_enabled(d: &Daemon, id: &str, enabled: bool) -> ApiResult<()> {
    let raw = id.strip_prefix(ORG_PREFIX).unwrap_or(id).to_owned();
    let changed = d
        .store
        .write_async(move |w| {
            let mut off: BTreeSet<String> = w
                .get_internal(MCP_ORG_DISABLED)?
                .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
                .map(|v| v.into_iter().collect())
                .unwrap_or_default();
            let changed = if enabled {
                off.remove(&raw)
            } else {
                off.insert(raw)
            };
            if changed {
                let json = serde_json::to_string(&off.into_iter().collect::<Vec<_>>())
                    .unwrap_or_else(|_| "[]".to_owned());
                w.put_internal(MCP_ORG_DISABLED, &json)?;
            }
            Ok::<_, mx_store::StoreError>(changed)
        })
        .await?;
    if changed {
        d.state_changed();
    }
    Ok(())
}

/// Forgets a server's status (it left the org).
pub fn forget(d: &Daemon, id: &str) {
    d.m4.agent
        .org_mcp
        .statuses
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn org(id: &str, name: &str, auth: OrgMcpAuth) -> OrgMcpServer {
        OrgMcpServer {
            id: id.into(),
            org_id: "o1".into(),
            name: name.into(),
            url: format!("https://{name}.example/mcp"),
            transport: OrgMcpTransport::Http,
            auth,
            updated_at: 5,
        }
    }

    #[test]
    fn maps_org_servers() {
        let off: BTreeSet<String> = ["s2".to_owned()].into();
        let s = to_server(&org("s1", "docs", OrgMcpAuth::None), &off, None, false);
        assert_eq!(s.id, "org:s1");
        assert_eq!(s.scope, McpScope::Org);
        assert_eq!(s.source, McpSource::Org);
        assert_eq!(s.org_id.as_deref(), Some("o1"));
        assert!(s.enabled);
        assert_eq!(s.status, McpServerStatus::Unknown);
        let s = to_server(&org("s2", "linear", OrgMcpAuth::Oauth), &off, None, false);
        assert!(!s.enabled);
        assert_eq!(s.auth, McpAuth::Oauth);
        assert_eq!(s.status, McpServerStatus::NeedsAuth);
        let st = OrgStatus {
            status: McpServerStatus::Connected,
            error: None,
            tool_count: Some(4),
            updated_at: 9,
        };
        let s = to_server(
            &org("s2", "linear", OrgMcpAuth::Oauth),
            &off,
            Some(&st),
            true,
        );
        assert_eq!(s.status, McpServerStatus::Connected);
        assert_eq!(s.tool_count, Some(4));
        assert_eq!(s.updated_at, 9);
    }

    #[test]
    fn ids() {
        assert!(is_org_id("org:abc"));
        assert!(!is_org_id("abc"));
        assert_eq!(org_id_of("abc"), "org:abc");
        assert_eq!(refused("name").kind(), Some(ORG_SERVER));
    }
}
