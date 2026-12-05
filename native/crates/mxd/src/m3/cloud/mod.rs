//! Cloud area (m3-parity §7.8; owner: cloud): organizations and members,
//! device revoke and export, remote workspaces, remote-control pairing,
//! Linear, share links, keep-awake. The account, sync and relay transport
//! stay in `crate::cloud`.

pub mod keepawake;
pub mod linear;
pub mod pairing;
pub mod remote;

use std::sync::Arc;

use mx_proto::local::IdParams;
use mx_proto::m3::cloud::{
    AccountExportResult, AccountRevokeDeviceParams, LinearConnectParams, LinearIssueParams,
    LinearIssuesParams, OrgCreateParams, OrgIdParams, OrgInviteParams, OrgJoinParams,
    OrgRemoveMemberParams, OrgRenameParams, OrgRole, OrgSetRoleParams, RemotePairingCancelParams,
    ShareCreateParams, ShareGetParams,
};
use mx_proto::rpc::Empty;
use mx_proto::{ErrorReason, EventBody, Topic};
use mx_store::Queries;
use reqwest::Method;
use serde_json::{Value, json};

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Shared data of one share link, at most this many bytes of JSON.
pub const MAX_SHARE_BYTES: usize = 32 * 1024;

/// Cloud's M3 daemon-wide state.
#[derive(Default)]
pub struct State {
    pub pairings: pairing::Pairings,
    pub linear: linear::Linear,
    pub keep_awake: keepawake::KeepAwake,
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    if !mx_proto::m3::cloud::METHODS.contains(&method) {
        return None;
    }
    Some(handle(d, method, p).await)
}

async fn handle(d: &Arc<Daemon>, method: &str, p: &Params) -> ApiResult<Value> {
    match method {
        // ---- account
        "account.revokeDevice" => {
            let p: AccountRevokeDeviceParams = params(p)?;
            if d.cloud.device_id().as_deref() == Some(p.device_id.as_str()) {
                return Err(ApiError::kinded(
                    ErrorReason::InvalidState,
                    "current",
                    "this is the Mac you're using; sign out instead",
                ));
            }
            d.cloud
                .api(
                    Method::DELETE,
                    &format!("/v1/devices/{}", seg(&p.device_id)),
                    None,
                )
                .await?;
            // The device list changed.
            let _ = d.cloud.me().await;
            to_value(Empty {})
        }
        "account.export" => {
            let json = d.cloud.api(Method::GET, "/v1/export", None).await?;
            to_value(AccountExportResult { json })
        }

        // ---- org
        "org.create" => {
            let p: OrgCreateParams = params(p)?;
            let name = org_name(&p.name)?;
            org(d
                .cloud
                .api(Method::POST, "/v1/orgs", Some(json!({"name": name})))
                .await?)
        }
        "org.rename" => {
            let p: OrgRenameParams = params(p)?;
            let name = org_name(&p.name)?;
            org(d
                .cloud
                .api(
                    Method::PATCH,
                    &format!("/v1/orgs/{}", seg(&p.org_id)),
                    Some(json!({"name": name})),
                )
                .await?)
        }
        "org.delete" => {
            let p: OrgIdParams = params(p)?;
            d.cloud
                .api(
                    Method::DELETE,
                    &format!("/v1/orgs/{}", seg(&p.org_id)),
                    None,
                )
                .await?;
            forget_active_org(d, &p.org_id).await?;
            to_value(Empty {})
        }
        "org.members" => {
            let p: OrgIdParams = params(p)?;
            let v = d
                .cloud
                .api(
                    Method::GET,
                    &format!("/v1/orgs/{}/members", seg(&p.org_id)),
                    None,
                )
                .await?;
            to_value(
                serde_json::from_value::<mx_proto::m3::cloud::OrgMembersResult>(v)
                    .map_err(|e| ApiError::internal(format!("unexpected members list: {e}")))?,
            )
        }
        "org.invite" => {
            let p: OrgInviteParams = params(p)?;
            if p.role == OrgRole::Owner {
                return Err(ApiError::invalid_params(
                    "invites are for admins or members; make an owner from the members list",
                ));
            }
            let v = d
                .cloud
                .api(
                    Method::POST,
                    &format!("/v1/orgs/{}/invites", seg(&p.org_id)),
                    Some(json!({"role": p.role})),
                )
                .await?;
            to_value(
                serde_json::from_value::<mx_proto::m3::cloud::OrgInviteResult>(v)
                    .map_err(|e| ApiError::internal(format!("unexpected invite: {e}")))?,
            )
        }
        "org.join" => {
            let p: OrgJoinParams = params(p)?;
            let token = invite_token(&p.token)
                .ok_or_else(|| ApiError::invalid_params("that isn't a Multiplex invite link"))?;
            org(d
                .cloud
                .api(
                    Method::POST,
                    &format!("/v1/invites/{}/accept", seg(&token)),
                    Some(json!({})),
                )
                .await?)
        }
        "org.setRole" => {
            let p: OrgSetRoleParams = params(p)?;
            let v = d
                .cloud
                .api(
                    Method::PATCH,
                    &format!("/v1/orgs/{}/members/{}", seg(&p.org_id), seg(&p.user_id)),
                    Some(json!({"role": p.role})),
                )
                .await?;
            to_value(
                serde_json::from_value::<mx_proto::m3::cloud::OrgMember>(v)
                    .map_err(|e| ApiError::internal(format!("unexpected member: {e}")))?,
            )
        }
        "org.removeMember" => {
            let p: OrgRemoveMemberParams = params(p)?;
            d.cloud
                .api(
                    Method::DELETE,
                    &format!("/v1/orgs/{}/members/{}", seg(&p.org_id), seg(&p.user_id)),
                    None,
                )
                .await?;
            if Some(p.user_id.as_str()) == own_user_id(d).await.as_deref() {
                forget_active_org(d, &p.org_id).await?;
            }
            to_value(Empty {})
        }
        "org.leave" => {
            let p: OrgIdParams = params(p)?;
            let me = own_user_id(d)
                .await
                .ok_or_else(|| ApiError::unauthenticated("not signed in to Multiplex"))?;
            d.cloud
                .api(
                    Method::DELETE,
                    &format!("/v1/orgs/{}/members/{}", seg(&p.org_id), seg(&me)),
                    None,
                )
                .await?;
            forget_active_org(d, &p.org_id).await?;
            to_value(Empty {})
        }

        // ---- remote
        "remote.workspaces" => to_value(remote::workspaces(d).await?),
        "remote.pairingStart" => to_value(pairing::start(d).await?),
        "remote.pairingCancel" => {
            let p: RemotePairingCancelParams = params(p)?;
            pairing::cancel(d, &p.pairing_id)?;
            to_value(Empty {})
        }
        "remote.devices" => to_value(pairing::devices(d).await?),
        "remote.revoke" => {
            let p: IdParams = params(p)?;
            pairing::revoke(d, &p.id).await?;
            to_value(Empty {})
        }

        // ---- linear
        "linear.status" => to_value(d.m3.cloud.linear.status().await?),
        "linear.connect" => {
            let p: LinearConnectParams = params(p)?;
            to_value(d.m3.cloud.linear.connect(&p.api_key).await?)
        }
        "linear.disconnect" => {
            d.m3.cloud.linear.disconnect();
            to_value(Empty {})
        }
        "linear.issues" => {
            let p: LinearIssuesParams = params(p)?;
            to_value(d.m3.cloud.linear.issues(&p).await?)
        }
        "linear.issue" => {
            let p: LinearIssueParams = params(p)?;
            to_value(d.m3.cloud.linear.issue(&p.id).await?)
        }

        // ---- share
        "share.create" => {
            let p: ShareCreateParams = params(p)?;
            if !p.data.is_object() {
                return Err(ApiError::invalid_params("share data must be a JSON object"));
            }
            if serde_json::to_vec(&p.data)?.len() > MAX_SHARE_BYTES {
                let mut e = ApiError::invalid_params(format!(
                    "shared data is larger than {} KiB",
                    MAX_SHARE_BYTES / 1024
                ));
                e.0.data = Some(json!({"kind": "tooLarge"}));
                return Err(e);
            }
            let v = d
                .cloud
                .api(
                    Method::POST,
                    "/v1/shares",
                    Some(json!({"kind": p.kind, "data": p.data})),
                )
                .await?;
            to_value(
                serde_json::from_value::<mx_proto::m3::cloud::ShareCreateResult>(v)
                    .map_err(|e| ApiError::internal(format!("unexpected share: {e}")))?,
            )
        }
        "share.get" => {
            let p: ShareGetParams = params(p)?;
            let id = share_id(&p.id).ok_or_else(|| ApiError::invalid_params("bad share id"))?;
            let v = d
                .cloud
                .public_get(&format!("/v1/shares/{}", seg(&id)))
                .await?;
            to_value(
                serde_json::from_value::<mx_proto::m3::cloud::ShareGetResult>(v)
                    .map_err(|e| ApiError::internal(format!("unexpected share: {e}")))?,
            )
        }
        _ => Err(ApiError(mx_proto::ErrorObject::method_not_found(method))),
    }
}

/// A path segment, percent-encoded.
fn seg(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

fn org(v: Value) -> ApiResult<Value> {
    let o: mx_proto::m3::cloud::Org = serde_json::from_value(v)
        .map_err(|e| ApiError::internal(format!("unexpected organization: {e}")))?;
    to_value(o)
}

/// A trimmed organization name (1–80 characters, no control characters).
pub fn org_name(name: &str) -> ApiResult<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(ApiError::invalid_params("the name is empty"));
    }
    if n.chars().count() > 80 || n.chars().any(char::is_control) {
        return Err(ApiError::invalid_params(
            "names are at most 80 characters, without control characters",
        ));
    }
    Ok(n.to_owned())
}

/// The token of an invite: the token itself, or an invite URL
/// (`https://…/i/<token>`, or any URL with `?token=`).
pub fn invite_token(input: &str) -> Option<String> {
    let s = input.trim();
    let ok = |t: &str| {
        (16..=200).contains(&t.len())
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if ok(s) {
        return Some(s.to_owned());
    }
    let url = url::Url::parse(s).ok()?;
    if let Some((_, t)) = url.query_pairs().find(|(k, _)| k == "token") {
        return ok(&t).then(|| t.into_owned());
    }
    let segs: Vec<&str> = url.path_segments()?.filter(|p| !p.is_empty()).collect();
    match segs.as_slice() {
        [.., "i", t] if ok(t) => Some((*t).to_owned()),
        _ => None,
    }
}

/// A share id: the id itself, or a share URL (`…/s/<id>`, `?share=<id>`).
pub fn share_id(input: &str) -> Option<String> {
    let s = input.trim();
    let ok = |t: &str| {
        (8..=64).contains(&t.len())
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if ok(s) {
        return Some(s.to_owned());
    }
    let url = url::Url::parse(s).ok()?;
    if let Some((_, t)) = url.query_pairs().find(|(k, _)| k == "share") {
        return ok(&t).then(|| t.into_owned());
    }
    let segs: Vec<&str> = url.path_segments()?.filter(|p| !p.is_empty()).collect();
    match segs.as_slice() {
        [.., "s", t] if ok(t) => Some((*t).to_owned()),
        _ => None,
    }
}

async fn own_user_id(d: &Daemon) -> Option<String> {
    d.store
        .read_async(|r| r.get_settings())
        .await
        .ok()
        .and_then(|s| s.account)
        .map(|a| a.user_id)
}

/// The active org went away: fall back to the personal org.
async fn forget_active_org(d: &Arc<Daemon>, org_id: &str) -> ApiResult<()> {
    let active = d.settings().await?.m3.active_org_id;
    if active.as_deref() == Some(org_id) {
        let patch = mx_proto::SettingsPatch {
            m3: mx_proto::SettingsPatchM3 {
                active_org_id: Some(None),
                ..Default::default()
            },
            ..Default::default()
        };
        d.store
            .write_async(move |w| w.update_settings(&patch))
            .await?;
        d.state_changed();
    }
    Ok(())
}

/// The markdown of a Linear issue (§4.6; lifecycle's issue source).
/// `id` is a Linear id or an identifier such as `ENG-123`.
pub async fn linear_issue_markdown(d: &Arc<Daemon>, id: &str) -> ApiResult<String> {
    Ok(d.m3.cloud.linear.issue(id).await?.markdown)
}

pub fn features(_d: &Daemon) -> Vec<&'static str> {
    mx_proto::features::m3::CLOUD.to_vec()
}

pub fn start(d: &Arc<Daemon>) {
    // Pulled entities changed: clients re-read remote.workspaces.
    let weak = Arc::downgrade(d);
    d.cloud.set_remote_changed_handler(Arc::new(move || {
        if let Some(d) = weak.upgrade() {
            d.hub.publish(Topic::Remote, EventBody::Changed);
        }
    }));
    // Before the relay can connect: no remote connection is open yet.
    pairing::close_stale_connections(d);
    d.cloud
        .set_relay_auth(Arc::new(pairing::DaemonRelayAuth::new(d)));
    keepawake::start(d);
}

pub async fn shutdown(d: &Arc<Daemon>) {
    d.m3.cloud.keep_awake.release().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_tokens() {
        let t = "mxi_abcdefghijklmnopqrstuvwxyz012345";
        assert_eq!(invite_token(t).as_deref(), Some(t));
        assert_eq!(
            invite_token(&format!("https://api.multiplex.build/i/{t}")).as_deref(),
            Some(t)
        );
        assert_eq!(
            invite_token(&format!("  https://x.y/join?token={t} ")).as_deref(),
            Some(t)
        );
        assert_eq!(invite_token("short"), None);
        assert_eq!(invite_token("https://x.y/other/path"), None);
        assert_eq!(invite_token("not a token at all!"), None);
    }

    #[test]
    fn share_ids() {
        assert_eq!(share_id("abcDEF12_-").as_deref(), Some("abcDEF12_-"));
        assert_eq!(
            share_id("https://api.multiplex.build/s/abcDEF12345").as_deref(),
            Some("abcDEF12345")
        );
        assert_eq!(
            share_id("multiplex://use-theme?share=abcDEF12345").as_deref(),
            Some("abcDEF12345")
        );
        assert_eq!(share_id("x"), None);
    }

    #[test]
    fn names_and_segments() {
        assert_eq!(org_name("  Acme ").unwrap(), "Acme");
        assert!(org_name(" ").is_err());
        assert!(org_name(&"x".repeat(81)).is_err());
        assert!(org_name("a\nb").is_err());
        assert_eq!(seg("a b/c"), "a%20b%2Fc");
    }
}
