//! Calls to the team routes of the Worker (protocols §6.9) and their error
//! mapping to the local API (protocols §6.4.6 errors).

use std::sync::Arc;

use mx_proto::ErrorReason;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::cloud::RawReply;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// `error.code` values with their own local `data.kind`.
pub fn map_reply_error(r: &RawReply) -> ApiError {
    let code = r.error_code();
    let msg = r.error_message();
    match (r.status, code.as_deref()) {
        (401, _) => ApiError::unauthenticated(msg),
        (404, _) => ApiError::not_found(msg),
        (409, Some("PERSONAL_ORG")) => {
            ApiError::kinded(ErrorReason::InvalidState, "personalOrg", msg)
        }
        (409, c) => ApiError::kinded(
            ErrorReason::InvalidState,
            &c.map(camel).unwrap_or_else(|| "conflict".to_owned()),
            msg,
        ),
        (403, Some("NOT_OWNER")) => ApiError::kinded(ErrorReason::InvalidState, "notOwner", msg),
        (403, _) => ApiError::kinded(ErrorReason::InvalidState, "forbidden", msg),
        (429, _) => ApiError::kinded(ErrorReason::InvalidState, "rateLimited", msg),
        (413, _) => {
            let mut e = ApiError::invalid_params(msg);
            e.0.data = Some(serde_json::json!({"kind": "tooLarge"}));
            e
        }
        (400 | 415 | 422, _) => ApiError::invalid_params(msg),
        // The Worker (or Cloudflare in front of it) is down: like no network.
        (502..=504, _) => ApiError::kinded(
            ErrorReason::Internal,
            "offline",
            format!(
                "the Multiplex cloud is unavailable (HTTP {}): {msg}",
                r.status
            ),
        ),
        (s, _) => ApiError::internal(format!("the Multiplex cloud failed (HTTP {s}): {msg}")),
    }
}

/// `SHARE_NOT_FOUND` → `shareNotFound`.
fn camel(code: &str) -> String {
    let mut out = String::new();
    for (i, part) in code.split('_').filter(|p| !p.is_empty()).enumerate() {
        let lower = part.to_ascii_lowercase();
        if i == 0 {
            out.push_str(&lower);
        } else {
            let mut c = lower.chars();
            if let Some(f) = c.next() {
                out.push(f.to_ascii_uppercase());
                out.extend(c);
            }
        }
    }
    out
}

/// A raw call; non-2xx replies are returned (the caller maps them).
pub async fn raw(
    d: &Arc<Daemon>,
    method: Method,
    path: &str,
    body: Option<(Vec<u8>, &'static str)>,
) -> ApiResult<RawReply> {
    d.cloud.api_raw(method, path, body).await
}

/// A JSON call: 2xx bodies decode as `T`, everything else maps to an error.
pub async fn json<T: DeserializeOwned>(
    d: &Arc<Daemon>,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> ApiResult<T> {
    let body = body.map(|b| (b.to_string().into_bytes(), "application/json"));
    let r = raw(d, method, path, body).await?;
    if !(200..300).contains(&r.status) {
        return Err(map_reply_error(&r));
    }
    let bytes = if r.body.is_empty() {
        b"{}".to_vec()
    } else {
        r.body
    };
    serde_json::from_slice(&bytes)
        .map_err(|e| ApiError::internal(format!("the cloud sent an unexpected reply: {e}")))
}

/// Whether an error means "the cloud can't be reached".
pub fn is_offline(e: &ApiError) -> bool {
    e.kind() == Some("offline")
}

/// Percent-encodes a path segment or query value.
pub fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, code: &str) -> RawReply {
        RawReply {
            status,
            headers: Default::default(),
            body: serde_json::json!({"error": {"code": code, "message": "m"}})
                .to_string()
                .into_bytes(),
        }
    }

    #[test]
    fn maps_errors() {
        assert_eq!(
            map_reply_error(&reply(409, "PERSONAL_ORG")).kind(),
            Some("personalOrg")
        );
        assert_eq!(
            map_reply_error(&reply(429, "RATE_LIMITED")).kind(),
            Some("rateLimited")
        );
        assert_eq!(
            map_reply_error(&reply(403, "NOT_OWNER")).kind(),
            Some("notOwner")
        );
        assert_eq!(
            map_reply_error(&reply(404, "SHARE_NOT_FOUND")).reason(),
            Some(ErrorReason::NotFound)
        );
        assert_eq!(map_reply_error(&reply(400, "X")).0.code, -32602);
        assert_eq!(
            map_reply_error(&reply(413, "PAYLOAD_TOO_LARGE")).kind(),
            Some("tooLarge")
        );
        assert_eq!(camel("SHARE_NOT_FOUND"), "shareNotFound");
        for s in [502, 503, 504] {
            assert!(is_offline(&map_reply_error(&reply(s, "X"))), "{s}");
        }
        assert!(!is_offline(&map_reply_error(&reply(500, "X"))));
    }
}
