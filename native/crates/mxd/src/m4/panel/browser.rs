//! The browser bridge (protocols §6.4.4; owner: panel): the daemon sends a
//! `browser`/`call` event to the most recently focused app client
//! subscribed to `browser` and waits for `browser.respond`.
//!
//! "Most recently focused" is the client that subscribed to `browser` last:
//! the app subscribes when it starts and subscribes again each time it
//! becomes the active app, so the window the user last used gets the calls.
//! Only `kind: "app"` clients (hello's `ClientInfo.kind`) become targets: a
//! CLI, a paired relay device or a test client subscribing to `browser` is
//! ignored, so it can never take the agent's preview calls away from the
//! Mac app or answer them.
//!
//! Rules (§6.8): a call times out after `timeout` (30 s for agent tools,
//! `kind: "timeout"`); at most [`MAX_CONCURRENT`] calls per workspace run at
//! once (the rest wait, within their timeout); `kind: "noApp"` at once when
//! nobody subscribed; `kind: "disabled"` while `allowAgentsUsePreviews` is
//! off. A client that goes away fails its open calls with `noApp`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use mx_proto::ErrorReason;
use mx_proto::local::ClientKind;
use mx_proto::m4::panel::{BrowserAction, BrowserCall, BrowserRespondParams, error_kinds};
use mx_proto::sidecar::ToolContent;
use mx_proto::{EventBody, Topic};
use serde_json::Value;
use tokio::sync::{Semaphore, oneshot};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Which chat a browser call is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserCtx {
    pub workspace_id: String,
    pub session_id: String,
}

/// How long a call waits for the app (§6.8).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Calls of one workspace that may run at once (§6.8).
pub const MAX_CONCURRENT: usize = 4;

/// The largest image the app may send back (base64 characters).
pub const MAX_IMAGE_B64: usize = 24 * 1024 * 1024;

/// The largest text result handed to the agent (characters).
pub const MAX_TEXT: usize = 200_000;

/// The app's answer, or why there is none.
type Answer = Result<BrowserRespondParams, ApiError>;

struct Pending {
    /// The client the call went to (its departure fails the call).
    client_id: u64,
    tx: oneshot::Sender<Answer>,
}

/// Whether a client said it is the Mac app (`hello` `kind: "app"`).
fn is_app(client: &Client) -> bool {
    client.info().is_some_and(|i| i.kind == ClientKind::App)
}

#[derive(Default)]
struct Inner {
    /// Clients subscribed to `browser`: id → (client, subscribe order).
    subscribers: HashMap<u64, (Weak<Client>, u64)>,
    pending: HashMap<String, Pending>,
    /// Per-workspace concurrency limit.
    limits: HashMap<String, Arc<Semaphore>>,
}

/// The bridge's daemon-wide state (`Daemon.m4.panel.browser`).
#[derive(Default)]
pub struct Bridge {
    inner: Mutex<Inner>,
    order: AtomicU64,
}

impl Bridge {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A client subscribed to `browser` (again): it becomes the target,
    /// when it is the Mac app.
    pub fn subscribe(&self, client: &Arc<Client>) {
        if !is_app(client) {
            return;
        }
        let n = self.order.fetch_add(1, Ordering::Relaxed) + 1;
        self.lock()
            .subscribers
            .insert(client.id, (Arc::downgrade(client), n));
    }

    /// A client unsubscribed or went away: its open calls fail with `noApp`.
    pub fn unsubscribe(&self, client_id: u64) {
        let failed: Vec<Pending> = {
            let mut g = self.lock();
            g.subscribers.remove(&client_id);
            let ids: Vec<String> = g
                .pending
                .iter()
                .filter(|(_, p)| p.client_id == client_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| g.pending.remove(&id))
                .collect()
        };
        for p in failed {
            let _ = p.tx.send(Err(no_app(
                "The Multiplex window that was running this browser action closed.",
            )));
        }
    }

    /// The most recent live app subscriber.
    fn target(&self) -> Option<Arc<Client>> {
        let mut g = self.lock();
        g.subscribers.retain(|_, (c, _)| {
            c.upgrade()
                .is_some_and(|c| is_app(&c) && c.is_subscribed(&Topic::Browser))
        });
        g.subscribers
            .values()
            .max_by_key(|(_, n)| *n)
            .and_then(|(c, _)| c.upgrade())
    }

    fn limit(&self, workspace_id: &str) -> Arc<Semaphore> {
        self.lock()
            .limits
            .entry(workspace_id.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_CONCURRENT)))
            .clone()
    }

    /// Drops a workspace's limit once nobody holds or waits for it, so
    /// the map does not grow with every workspace ever driven.
    fn release_limit(&self, workspace_id: &str, limit: &Arc<Semaphore>) {
        let mut g = self.lock();
        // The map's copy and `limit` itself: nobody else holds a permit
        // (an owned permit keeps a copy) or waits for one.
        if Arc::strong_count(limit) == 2
            && limit.available_permits() == MAX_CONCURRENT
            && g.limits
                .get(workspace_id)
                .is_some_and(|l| Arc::ptr_eq(l, limit))
        {
            g.limits.remove(workspace_id);
        }
    }

    fn forget(&self, call_id: &str) {
        self.lock().pending.remove(call_id);
    }

    /// Workspaces with a live concurrency limit (tests and diagnostics).
    pub fn limit_count(&self) -> usize {
        self.lock().limits.len()
    }

    /// Open calls (tests and diagnostics).
    pub fn pending_count(&self) -> usize {
        self.lock().pending.len()
    }
}

/// Removes a call's pending entry when the awaiting future ends for any
/// reason (answer, timeout, or the tool call being cancelled), so a late
/// `browser.respond` gets `NOT_FOUND`.
struct PendingGuard<'a> {
    bridge: &'a Bridge,
    call_id: String,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.bridge.forget(&self.call_id);
    }
}

/// A workspace slot: releases the permit, then drops the workspace's limit
/// when it is idle.
struct Slot<'a> {
    bridge: &'a Bridge,
    workspace_id: &'a str,
    limit: Arc<Semaphore>,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.permit.take();
        self.bridge.release_limit(self.workspace_id, &self.limit);
    }
}

fn no_app(message: &str) -> ApiError {
    ApiError::kinded(ErrorReason::InvalidState, error_kinds::NO_APP, message)
}

fn timed_out(timeout: Duration) -> ApiError {
    ApiError::kinded(
        ErrorReason::InvalidState,
        error_kinds::TIMEOUT,
        format!(
            "The preview didn't answer within {} s.",
            timeout.as_secs().max(1)
        ),
    )
}

/// Runs `action` in the app's preview and returns the tool content (text,
/// and an image for screenshots). `INVALID_STATE` `kind: "noApp"` when no
/// app can drive previews.
pub async fn call(
    d: &Daemon,
    ctx: &BrowserCtx,
    action: BrowserAction,
    params: Value,
    timeout: Duration,
) -> ApiResult<Vec<ToolContent>> {
    if let BrowserAction::Other(name) = &action {
        return Err(ApiError::invalid_params(format!(
            "unknown browser action {name}"
        )));
    }
    let settings = d.settings().await?;
    if !crate::m4::agent::tools::previews_allowed(d, &settings) {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            error_kinds::DISABLED,
            "Agents may not use previews. Turn on “Allow agents to use previews” in Settings › Agents.",
        ));
    }
    let timeout = timeout_override().unwrap_or(timeout);
    let bridge = &d.m4.panel.browser;
    if bridge.target().is_none() {
        return Err(no_app(
            "No Multiplex window can drive previews right now. Open the Multiplex app and try again.",
        ));
    }
    let started = tokio::time::Instant::now();
    let mut slot = Slot {
        bridge,
        workspace_id: &ctx.workspace_id,
        limit: bridge.limit(&ctx.workspace_id),
        permit: None,
    };
    slot.permit = match tokio::time::timeout(timeout, slot.limit.clone().acquire_owned()).await {
        Ok(Ok(p)) => Some(p),
        Ok(Err(_)) => return Err(ApiError::internal("browser call limit closed")),
        Err(_) => return Err(timed_out(timeout)),
    };
    // The target may have changed while waiting for a slot.
    let Some(client) = bridge.target() else {
        return Err(no_app(
            "No Multiplex window can drive previews right now. Open the Multiplex app and try again.",
        ));
    };
    let left = timeout.saturating_sub(started.elapsed());
    let call_id = crate::new_id();
    let params = if params.is_null() {
        Value::Object(Default::default())
    } else {
        params
    };
    let call = BrowserCall {
        call_id: call_id.clone(),
        workspace_id: ctx.workspace_id.clone(),
        session_id: ctx.session_id.clone(),
        action: action.clone(),
        params,
        deadline: crate::now_ms() + left.as_millis() as i64,
    };
    let (tx, rx) = oneshot::channel();
    bridge.lock().pending.insert(
        call_id.clone(),
        Pending {
            client_id: client.id,
            tx,
        },
    );
    let _pending = PendingGuard {
        bridge,
        call_id: call_id.clone(),
    };
    if !client.send_event(Topic::Browser, EventBody::Call { call }) {
        bridge.forget(&call_id);
        bridge.unsubscribe(client.id);
        return Err(no_app(
            "The Multiplex window that drives previews is gone. Open the Multiplex app and try again.",
        ));
    }
    drop(client);
    let answer = match tokio::time::timeout(left, rx).await {
        Ok(Ok(a)) => a,
        Ok(Err(_)) => Err(no_app("The browser call was dropped.")),
        Err(_) => Err(timed_out(timeout)),
    }?;
    drop(slot);
    content_of(&action, answer)
}

/// Tests only: `MULTIPLEX_INTERNAL_BROWSER_TIMEOUT_MS` shortens every call's
/// timeout so the timeout path runs in a second.
fn timeout_override() -> Option<Duration> {
    std::env::var("MULTIPLEX_INTERNAL_BROWSER_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
}

/// The tool content of an app answer: its text, then its image. A failed
/// answer is an error with the app's `kind`.
pub fn content_of(action: &BrowserAction, r: BrowserRespondParams) -> ApiResult<Vec<ToolContent>> {
    if !r.ok {
        let (kind, message) = match r.error {
            Some(e) => (e.kind, e.message),
            None => ("failed".to_owned(), "The browser action failed.".to_owned()),
        };
        return Err(ApiError::kinded(ErrorReason::InvalidState, &kind, message));
    }
    let mut out = Vec::new();
    if let Some(text) = r.text.filter(|t| !t.is_empty()) {
        out.push(ToolContent::text(truncate(text, MAX_TEXT)));
    }
    if let Some(data) = r.image_b64.filter(|d| !d.is_empty()) {
        out.push(ToolContent::Image {
            data,
            mime_type: r.mime_type.unwrap_or_else(|| "image/png".to_owned()),
        });
    }
    if out.is_empty() {
        out.push(ToolContent::text(format!("{} done.", action.as_str())));
    }
    Ok(out)
}

fn truncate(mut s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s.truncate(cut);
    s.push_str("\n… (truncated)");
    s
}

/// Whether some app client can drive previews.
pub fn available(d: &Daemon) -> bool {
    d.m4.panel.browser.target().is_some()
}

/// Why an answer's payload is refused, if it is.
fn payload_problem(r: &BrowserRespondParams) -> Option<(String, ApiError)> {
    if r.image_b64
        .as_ref()
        .is_some_and(|i| i.len() > MAX_IMAGE_B64)
    {
        return Some((
            "imageB64 is too large".to_owned(),
            ApiError::kinded(
                ErrorReason::InvalidState,
                "screenshot",
                "The screenshot was too large to send.",
            ),
        ));
    }
    if let Some(m) = r.mime_type.as_deref()
        && m != "image/png"
        && m != "image/jpeg"
    {
        return Some((
            format!("mimeType must be image/png or image/jpeg, not {m}"),
            ApiError::kinded(
                ErrorReason::InvalidState,
                "screenshot",
                format!("The preview sent an image of an unsupported type ({m})."),
            ),
        ));
    }
    None
}

/// `browser.respond` (app → daemon). Only the client the call went to may
/// answer it; anyone else gets `NOT_FOUND`, as for an expired call.
pub async fn respond(d: &Daemon, client: &Client, p: &super::Params) -> ApiResult<Value> {
    let r: BrowserRespondParams = super::super::params(p)?;
    let pending = {
        let mut g = d.m4.panel.browser.lock();
        match g.pending.get(&r.call_id) {
            Some(p) if p.client_id == client.id => g.pending.remove(&r.call_id),
            _ => None,
        }
    };
    let Some(pending) = pending else {
        return Err(ApiError::not_found(format!(
            "browser call {} is unknown or expired",
            r.call_id
        )));
    };
    if let Some((problem, for_agent)) = payload_problem(&r) {
        // Fail the waiting agent at once instead of letting it time out.
        let _ = pending.tx.send(Err(for_agent));
        return Err(ApiError::invalid_params(problem));
    }
    // The caller may have timed out a moment ago; nothing to do then.
    let _ = pending.tx.send(Ok(r));
    Ok(serde_json::json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mx_proto::m4::panel::BrowserError;

    #[test]
    fn answers_become_tool_content() {
        let ok = BrowserRespondParams {
            call_id: "c".into(),
            ok: true,
            text: Some("- button \"Go\" [ref=e1]".into()),
            image_b64: Some("iVBOR".into()),
            mime_type: None,
            error: None,
        };
        let c = content_of(&BrowserAction::Screenshot, ok).unwrap();
        assert_eq!(c.len(), 2);
        assert!(matches!(&c[1], ToolContent::Image { mime_type, .. } if mime_type == "image/png"));
        let empty = BrowserRespondParams {
            call_id: "c".into(),
            ok: true,
            ..Default::default()
        };
        let c = content_of(&BrowserAction::Click, empty).unwrap();
        assert!(matches!(&c[0], ToolContent::Text { text } if text == "click done."));
        let err = BrowserRespondParams {
            call_id: "c".into(),
            ok: false,
            error: Some(BrowserError {
                kind: "staleRef".into(),
                message: "Ref e9 is gone".into(),
            }),
            ..Default::default()
        };
        let e = content_of(&BrowserAction::Click, err).unwrap_err();
        assert_eq!(e.kind(), Some("staleRef"));
        assert_eq!(e.message(), "Ref e9 is gone");
    }

    #[tokio::test]
    async fn idle_limits_and_dropped_calls_are_forgotten() {
        let bridge = Bridge::default();
        let ws = "ws-1".to_owned();
        {
            let mut a = Slot {
                bridge: &bridge,
                workspace_id: &ws,
                limit: bridge.limit(&ws),
                permit: None,
            };
            a.permit = Some(a.limit.clone().acquire_owned().await.unwrap());
            let b = Slot {
                bridge: &bridge,
                workspace_id: &ws,
                limit: bridge.limit(&ws),
                permit: None,
            };
            drop(a);
            // `b` still holds the limit.
            assert_eq!(bridge.limit_count(), 1);
            drop(b);
        }
        assert_eq!(bridge.limit_count(), 0);

        let (tx, _rx) = oneshot::channel();
        bridge
            .lock()
            .pending
            .insert("c1".into(), Pending { client_id: 1, tx });
        drop(PendingGuard {
            bridge: &bridge,
            call_id: "c1".into(),
        });
        assert_eq!(bridge.pending_count(), 0);
    }

    #[test]
    fn long_text_is_cut_on_a_char_boundary() {
        let s = "é".repeat(10);
        let t = truncate(s, 5);
        assert!(t.starts_with("éé"));
        assert!(t.ends_with("(truncated)"));
    }
}
