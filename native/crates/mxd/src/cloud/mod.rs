//! The cloud side (§4): sign-in (PKCE), tokens in the Keychain, metadata
//! sync (push local changes, pull on start and on uplink events) and the
//! uplink WebSocket with reconnect.
//!
//! Everything here degrades quietly: signed out or offline, local features
//! never wait on the network. Base URL: `MULTIPLEX_API_URL` (default
//! `https://api.multiplex.build`).

pub mod relay;
pub mod relay_client;
pub mod secrets;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use futures_util::{SinkExt, StreamExt};
use mx_proto::{Account, Settings};
use mx_store::{Queries, StateChanges, Store};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::error::{ApiError, ApiResult};
use crate::paths::Paths;
use secrets::SecretStore;

pub const DEFAULT_API_URL: &str = "https://api.multiplex.build";
pub const API_URL_ENV: &str = "MULTIPLEX_API_URL";
const REFRESH_KEY: &str = "refresh-token";
/// A sign-in must complete within this time.
const SIGNIN_TTL: Duration = Duration::from_secs(10 * 60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CHANGES_PER_PUSH: usize = 200;
const PING_EVERY: Duration = Duration::from_secs(30);

/// PKCE (RFC 7636, S256): a 43-character verifier and its challenge.
pub fn pkce_pair() -> (String, String) {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let verifier = B64URL.encode(bytes);
    let challenge = pkce_challenge(&verifier);
    (verifier, challenge)
}

pub fn pkce_challenge(verifier: &str) -> String {
    B64URL.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_token(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut b);
    B64URL.encode(b)
}

/// This Mac's name for the device list.
pub fn device_name() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
    let name = if ok {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        String::new()
    };
    let name: String = name
        .trim_end_matches(".local")
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    if name.trim().is_empty() {
        "Mac".to_owned()
    } else {
        name
    }
}

/// The `wss://` form of an `https://` base URL.
pub fn ws_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    let ws = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_owned()
    };
    format!("{ws}{path}")
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiUser {
    id: String,
    login: String,
    #[serde(default)]
    avatar_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    #[serde(default)]
    user: Option<ApiUser>,
    #[serde(default)]
    device_id: Option<String>,
}

/// Bookkeeping kept in `cloud-state.json` (no secrets).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Persisted {
    device_id: Option<String>,
    pushed_revision: u64,
    pull_revision: u64,
    uplink_offset: u64,
    /// The latest metadata of every entity pulled from the cloud.
    remote: BTreeMap<String, Value>,
}

struct AccessToken {
    token: String,
    valid_until: Instant,
}

#[derive(Debug)]
struct CloudError {
    status: Option<u16>,
    /// The API's `error.code` (`LAST_OWNER`, `INVITE_USED`…), when it sent one.
    code: Option<String>,
    message: String,
    /// The refresh token was refused: the device session is over (signed
    /// out elsewhere, revoked, token reuse) and only a new sign-in helps.
    /// This is the only error that signs the daemon out.
    revoked: bool,
}

impl CloudError {
    fn net(e: impl std::fmt::Display) -> Self {
        CloudError {
            status: None,
            code: None,
            message: e.to_string(),
            revoked: false,
        }
    }

    /// The access token was not accepted (expired early, rotated keys): get
    /// a new one and try again. Not a sign-out by itself.
    fn is_unauthorized(&self) -> bool {
        self.status == Some(401)
    }

    /// The server rejected the request itself (validation): retrying the
    /// same request cannot help.
    fn is_rejected(&self) -> bool {
        self.status == Some(400)
    }
}

/// Longest title sent to the cloud (its change `data` is capped at 16 KiB).
pub const MAX_SYNC_TITLE_CHARS: usize = 500;

struct Inner {
    base_url: String,
    http: reqwest::Client,
    secrets: Box<dyn SecretStore>,
    state_path: PathBuf,
    persisted: Mutex<Persisted>,
    signins: Mutex<HashMap<String, (String, Instant)>>,
    token: tokio::sync::Mutex<Option<AccessToken>>,
    store: Store,
    state_notify: Arc<Notify>,
    push_notify: Notify,
    pull_notify: Notify,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// Bumped on sign-in / sign-out; background loops of an older
    /// generation stop.
    generation: AtomicU64,
    /// The relay host (§4): set by the daemon; see [`relay`].
    relay_handler: OnceLock<relay::Handler>,
    /// Who may use the relay (M3 pairing; set by the daemon's cloud area).
    relay_auth: OnceLock<Arc<dyn relay::RelayAuth>>,
    relay_changed: Notify,
    /// Sign-in, sign-out or a settings change (the M4 org cache loop waits
    /// on it to refetch at once after a sign-in or an org switch).
    account_changed: Notify,
    /// The relay host's Noise static keypair lives here (`build.multiplex.relay`).
    relay_secrets: Box<dyn SecretStore>,
    /// The keypair once loaded (creation is serialized: the relay host and
    /// `remote.pairingStart` must never mint two different keys).
    relay_key: Mutex<Option<relay::StaticKey>>,
    /// Called when pulled entities changed (the `remote` topic, M3).
    remote_changed: OnceLock<RemoteChanged>,
    /// The last `/v1/me` (device names for `remote.workspaces`).
    me_cache: Mutex<Option<(Instant, mx_proto::local::AccountMe)>>,
    // M4 foundation: uplink `team` topic events (set by `m4::start`).
    team_events: OnceLock<TeamEvents>,
}

/// Callback for "pulled entities changed".
pub type RemoteChanged = Arc<dyn Fn() + Send + Sync>;

// M4 foundation: uplink `team` topic routing (m4-plan §4.1).
/// Callback for one uplink `team` event's `data` (and `{"type":"gap"}` when
/// the log no longer covers our offset).
pub type TeamEvents = Arc<dyn Fn(Value) + Send + Sync>;

/// Where an uplink `team` event goes: `data.kind` `org.*` to the cloud area
/// (`m4::cloud::on_uplink_event`), everything else to team
/// (`m4::team::on_uplink_event`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamEventRoute {
    Org,
    Team,
}

pub fn team_event_route(data: &Value) -> TeamEventRoute {
    match data.get("kind").and_then(Value::as_str) {
        Some(k) if k.starts_with(mx_proto::m4::cloud::uplink_kinds::PREFIX) => TeamEventRoute::Org,
        _ => TeamEventRoute::Team,
    }
}
// End M4 foundation.

/// The daemon's cloud client. Cheap to clone.
#[derive(Clone)]
pub struct Cloud {
    inner: Arc<Inner>,
}

impl Cloud {
    pub fn new(paths: &Paths, store: Store, state_notify: Arc<Notify>) -> Cloud {
        let base_url = std::env::var(API_URL_ENV)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_API_URL.to_owned())
            .trim_end_matches('/')
            .to_owned();
        let http = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .user_agent(format!("multiplexd/{}", crate::VERSION))
            .build()
            .unwrap_or_default();
        let state_path = paths.cloud_state();
        let persisted = std::fs::read(&state_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Cloud {
            inner: Arc::new(Inner {
                base_url,
                http,
                secrets: secrets::default_store(),
                state_path,
                persisted: Mutex::new(persisted),
                signins: Mutex::new(HashMap::new()),
                token: tokio::sync::Mutex::new(None),
                store,
                state_notify,
                push_notify: Notify::new(),
                pull_notify: Notify::new(),
                tasks: Mutex::new(Vec::new()),
                generation: AtomicU64::new(0),
                relay_handler: OnceLock::new(),
                relay_auth: OnceLock::new(),
                relay_changed: Notify::new(),
                account_changed: Notify::new(),
                relay_secrets: secrets::store_for(secrets::RELAY_SERVICE),
                relay_key: Mutex::new(None),
                remote_changed: OnceLock::new(),
                team_events: OnceLock::new(),
                me_cache: Mutex::new(None),
            }),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }

    fn save(&self) {
        let p = self
            .inner
            .persisted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let path = self.inner.state_path.clone();
        if let Ok(bytes) = serde_json::to_vec_pretty(&p) {
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    fn signed_in(&self) -> bool {
        self.inner.secrets.get(REFRESH_KEY).is_some()
    }

    /// Whether this daemon holds a cloud session.
    pub fn is_signed_in(&self) -> bool {
        self.signed_in()
    }

    /// This device's session id (`deviceId`), once signed in.
    pub fn device_id(&self) -> Option<String> {
        self.inner
            .persisted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .device_id
            .clone()
    }

    /// The latest pulled `Change` of every entity (other devices' and our
    /// own), as stored in `cloud-state.json`.
    pub fn remote_snapshot(&self) -> Vec<Value> {
        self.inner
            .persisted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remote
            .values()
            .cloned()
            .collect()
    }

    /// Called whenever a pull changed the pulled entities (set once).
    pub fn set_remote_changed_handler(&self, f: RemoteChanged) {
        let _ = self.inner.remote_changed.set(f);
    }

    fn remote_changed(&self) {
        if let Some(f) = self.inner.remote_changed.get() {
            f();
        }
    }

    // M4 foundation: the uplink `team` topic handler (set once by `m4::start`).
    pub fn set_team_event_handler(&self, f: TeamEvents) {
        let _ = self.inner.team_events.set(f);
    }

    fn team_event(&self, data: Value) {
        if let Some(f) = self.inner.team_events.get() {
            f(data);
        }
    }

    /// At daemon start: resume sync and the uplink when signed in.
    pub async fn start(&self) {
        let account = self
            .inner
            .store
            .read_async(|r| r.get_settings())
            .await
            .ok()
            .and_then(|s| s.account);
        match (account.is_some(), self.signed_in()) {
            (true, true) => self.spawn_tasks(),
            (true, false) => {
                // The token is gone (Keychain reset): show signed out.
                let _ = self.set_account(None).await;
            }
            _ => {}
        }
    }

    /// Local entities changed: push soon.
    pub fn local_changed(&self) {
        self.inner.push_notify.notify_one();
    }

    pub async fn stop(&self) {
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        self.inner.relay_changed.notify_waiters();
        let tasks: Vec<_> = self
            .inner
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for t in tasks {
            t.abort();
        }
    }

    fn spawn_tasks(&self) {
        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let mut tasks = self.inner.tasks.lock().unwrap_or_else(|e| e.into_inner());
        for t in tasks.drain(..) {
            t.abort();
        }
        let me = self.clone();
        tasks.push(tokio::spawn(async move { me.sync_loop(generation).await }));
        let me = self.clone();
        tasks.push(tokio::spawn(
            async move { me.uplink_loop(generation).await },
        ));
        let me = self.clone();
        tasks.push(tokio::spawn(async move { me.relay_loop(generation).await }));
    }

    fn current(&self, generation: u64) -> bool {
        self.inner.generation.load(Ordering::SeqCst) == generation
    }

    async fn set_account(&self, account: Option<Account>) -> ApiResult<Settings> {
        let s = self
            .inner
            .store
            .write_async(move |w| w.set_account(account.as_ref()))
            .await?;
        self.inner.state_notify.notify_one();
        self.inner.account_changed.notify_waiters();
        Ok(s)
    }

    /// Resolves at the next sign-in, sign-out or settings change (see
    /// [`Cloud::settings_changed`]).
    pub async fn account_or_settings_changed(&self) {
        self.inner.account_changed.notified().await;
    }

    // ---- sign-in ---------------------------------------------------------------

    /// `account.signInStart`: the URL the app opens in the browser.
    pub fn sign_in_start(&self) -> ApiResult<String> {
        let (verifier, challenge) = pkce_pair();
        let state = random_token(24);
        let mut url = url::Url::parse(&format!("{}/v1/auth/desktop/start", self.inner.base_url))
            .map_err(|e| ApiError::internal(format!("bad API URL: {e}")))?;
        url.query_pairs_mut()
            .append_pair("challenge", &challenge)
            .append_pair("state", &state)
            .append_pair("device", &device_name());
        let mut signins = self.inner.signins.lock().unwrap_or_else(|e| e.into_inner());
        signins.retain(|_, (_, at)| at.elapsed() < SIGNIN_TTL);
        signins.insert(state, (verifier, Instant::now()));
        Ok(url.to_string())
    }

    /// `account.signInComplete`: exchanges the callback's code for tokens.
    pub async fn sign_in_complete(&self, callback_url: &str) -> ApiResult<Settings> {
        let url = url::Url::parse(callback_url)
            .map_err(|e| ApiError::invalid_params(format!("callbackUrl is not a URL: {e}")))?;
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        if let Some(err) = q.get("error") {
            let desc = q.get("error_description").cloned().unwrap_or_default();
            return Err(ApiError::unauthenticated(format!(
                "sign-in failed: {err} {desc}"
            )));
        }
        let state = q
            .get("state")
            .ok_or_else(|| ApiError::invalid_params("callbackUrl has no state"))?;
        let code = q
            .get("code")
            .ok_or_else(|| ApiError::invalid_params("callbackUrl has no code"))?;
        let verifier = {
            let mut signins = self.inner.signins.lock().unwrap_or_else(|e| e.into_inner());
            match signins.remove(state) {
                Some((v, at)) if at.elapsed() < SIGNIN_TTL => v,
                _ => {
                    return Err(ApiError::invalid_state(
                        "unknown or expired sign-in; start again",
                    ));
                }
            }
        };
        let tokens: TokenResponse = self
            .post(
                "/v1/auth/token",
                &json!({"code": code, "verifier": verifier}),
                None,
            )
            .await
            .map_err(|e| {
                if matches!(e.status, Some(400 | 401 | 403)) {
                    ApiError::unauthenticated(format!("sign-in refused: {}", e.message))
                } else {
                    ApiError::internal(format!("sign-in failed: {}", e.message))
                }
            })?;
        let user = tokens
            .user
            .clone()
            .ok_or_else(|| ApiError::internal("sign-in response has no user"))?;
        self.inner
            .secrets
            .set(REFRESH_KEY, &tokens.refresh_token)
            .map_err(ApiError::internal)?;
        {
            let mut p = self
                .inner
                .persisted
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            p.device_id = tokens.device_id.clone().or(p.device_id.take());
            p.pushed_revision = 0;
            p.uplink_offset = 0;
        }
        self.save();
        *self.inner.token.lock().await = Some(AccessToken {
            token: tokens.access_token.clone(),
            valid_until: Instant::now() + Duration::from_secs(tokens.expires_in),
        });
        let settings = self
            .set_account(Some(Account {
                user_id: user.id,
                login: user.login,
                avatar_url: user.avatar_url,
            }))
            .await?;
        self.spawn_tasks();
        Ok(settings)
    }

    /// `account.signOut`: revokes the device session (best effort) and
    /// forgets the tokens.
    pub async fn sign_out(&self) -> ApiResult<()> {
        self.stop().await;
        if self.signed_in()
            && let Ok(token) = self.access_token().await
        {
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                self.post::<Value>("/v1/auth/signout", &json!({}), Some(&token)),
            )
            .await;
        }
        self.forget_tokens().await;
        self.set_account(None).await?;
        self.forget_remote();
        Ok(())
    }

    /// Signed out: other devices' entities are no longer ours to show.
    fn forget_remote(&self) {
        {
            let mut p = self
                .inner
                .persisted
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            p.remote.clear();
            p.pull_revision = 0;
        }
        *self
            .inner
            .me_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.save();
        self.remote_changed();
    }

    async fn forget_access_token(&self) {
        *self.inner.token.lock().await = None;
    }

    async fn forget_tokens(&self) {
        self.inner.secrets.delete(REFRESH_KEY);
        *self.inner.token.lock().await = None;
        let mut p = self
            .inner
            .persisted
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        p.pushed_revision = 0;
        p.uplink_offset = 0;
        drop(p);
        self.save();
    }

    /// Signed out by the server (refresh refused, session revoked).
    async fn signed_out_remotely(&self) {
        tracing::warn!("the cloud session ended; signing out");
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        self.inner.relay_changed.notify_waiters();
        self.forget_tokens().await;
        let _ = self.set_account(None).await;
        self.forget_remote();
    }

    // ---- M2: account and catalog ----------------------------------------------------

    /// `account.me` (§2.5 M2): proxies `GET /v1/me`. `UNAUTHENTICATED` when
    /// signed out; `INTERNAL` with `data.kind: "offline"` when the cloud
    /// cannot be reached.
    pub async fn me(&self) -> ApiResult<mx_proto::local::AccountMe> {
        let v = self.api(reqwest::Method::GET, "/v1/me", None).await?;
        let me = parse_me(&v)
            .ok_or_else(|| ApiError::internal("the cloud sent an unexpected /v1/me"))?;
        *self
            .inner
            .me_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), me.clone()));
        Ok(me)
    }

    /// `/v1/me`, at most `max_age` old; the last one we had when the cloud
    /// can't be reached.
    pub async fn me_cached(&self, max_age: Duration) -> Option<mx_proto::local::AccountMe> {
        let cached = self
            .inner
            .me_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some((at, me)) = &cached
            && at.elapsed() < max_age
        {
            return Some(me.clone());
        }
        match self.me().await {
            Ok(me) => Some(me),
            Err(_) => cached.map(|(_, me)| me),
        }
    }

    /// An authenticated call to the cloud API (M3 org, device, export and
    /// share routes). Errors map to the local API:
    /// - signed out, or the session ended: `UNAUTHENTICATED`;
    /// - unreachable: `INTERNAL` `kind: "offline"`;
    /// - 404: `NOT_FOUND`; 400/413: -32602 (`kind: "tooLarge"` for 413);
    /// - 403: `INVALID_STATE` `kind: "forbidden"`; 409/410: `INVALID_STATE`
    ///   with the API code in camelCase as `kind` (`LAST_OWNER` → `lastOwner`).
    pub async fn api(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> ApiResult<Value> {
        if !self.signed_in() {
            return Err(ApiError::unauthenticated("not signed in to Multiplex"));
        }
        let token = match self.access_token().await {
            Ok(t) => t,
            Err(e) if e.revoked => {
                self.signed_out_remotely().await;
                return Err(ApiError::unauthenticated("signed out"));
            }
            Err(e) => return Err(api_error(e)),
        };
        match self.send(method.clone(), path, body.as_ref(), &token).await {
            Err(e) if e.is_unauthorized() => {
                // Expired early (or keys rotated): one fresh token, once.
                self.forget_access_token().await;
                let token = match self.access_token().await {
                    Ok(t) => t,
                    Err(e) if e.revoked => {
                        self.signed_out_remotely().await;
                        return Err(ApiError::unauthenticated("signed out"));
                    }
                    Err(e) => return Err(api_error(e)),
                };
                self.send(method, path, body.as_ref(), &token)
                    .await
                    .map_err(api_error)
            }
            r => r.map_err(api_error),
        }
    }

    /// An unauthenticated GET (public routes such as share links).
    pub async fn public_get(&self, path: &str) -> ApiResult<Value> {
        let req = self
            .inner
            .http
            .get(format!("{}{path}", self.inner.base_url));
        let resp = req
            .send()
            .await
            .map_err(|e| api_error(CloudError::net(e)))?;
        decode(resp).await.map_err(api_error)
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        token: &str,
    ) -> Result<Value, CloudError> {
        let mut req = self
            .inner
            .http
            .request(method, format!("{}{path}", self.inner.base_url))
            .bearer_auth(token);
        if let Some(b) = body {
            req = req.json(b);
        }
        decode(req.send().await.map_err(CloudError::net)?).await
    }

    /// The cloud model catalog (`GET /v1/models`), when signed in.
    pub async fn models_catalog(&self) -> Option<Value> {
        if !self.signed_in() {
            return None;
        }
        let req = self
            .inner
            .http
            .get(format!("{}/v1/models", self.inner.base_url))
            .timeout(Duration::from_secs(10));
        decode::<Value>(req.send().await.ok()?).await.ok()
    }

    // ---- HTTP --------------------------------------------------------------------

    async fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &Value,
        token: Option<&str>,
    ) -> Result<T, CloudError> {
        let mut req = self
            .inner
            .http
            .post(format!("{}{path}", self.inner.base_url))
            .json(body);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        decode(req.send().await.map_err(CloudError::net)?).await
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        token: &str,
    ) -> Result<T, CloudError> {
        let req = self
            .inner
            .http
            .get(format!("{}{path}", self.inner.base_url))
            .bearer_auth(token);
        decode(req.send().await.map_err(CloudError::net)?).await
    }

    /// A valid access token, refreshed (and the refresh token rotated) when
    /// it expires within a minute.
    async fn access_token(&self) -> Result<String, CloudError> {
        let mut tok = self.inner.token.lock().await;
        if let Some(t) = tok.as_ref()
            && t.valid_until > Instant::now() + Duration::from_secs(60)
        {
            return Ok(t.token.clone());
        }
        let refresh = self.inner.secrets.get(REFRESH_KEY).ok_or(CloudError {
            status: Some(401),
            code: None,
            message: "signed out".to_owned(),
            revoked: true,
        })?;
        let r: TokenResponse = self
            .post("/v1/auth/refresh", &json!({"refreshToken": refresh}), None)
            .await
            .map_err(|mut e| {
                // 401: revoked, reused or expired; 400: a token the server
                // can never accept. Either way this device is signed out.
                e.revoked = matches!(e.status, Some(400 | 401));
                e
            })?;
        self.inner
            .secrets
            .set(REFRESH_KEY, &r.refresh_token)
            .map_err(CloudError::net)?;
        if let Some(dev) = r.device_id.clone() {
            self.inner
                .persisted
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .device_id = Some(dev);
            self.save();
        }
        *tok = Some(AccessToken {
            token: r.access_token.clone(),
            valid_until: Instant::now() + Duration::from_secs(r.expires_in),
        });
        Ok(r.access_token)
    }

    /// Like [`access_token`], signing out when the server refuses.
    async fn token_or_sign_out(&self) -> Option<String> {
        match self.access_token().await {
            Ok(t) => Some(t),
            Err(e) if e.revoked => {
                self.signed_out_remotely().await;
                None
            }
            Err(e) => {
                tracing::debug!("cloud token unavailable: {}", e.message);
                None
            }
        }
    }

    // ---- sync --------------------------------------------------------------------

    async fn sync_loop(&self, generation: u64) {
        let _ = self.pull_all().await;
        self.inner.push_notify.notify_one();
        let mut backoff = Duration::from_secs(1);
        loop {
            tokio::select! {
                _ = self.inner.push_notify.notified() => {
                    if !self.current(generation) { return; }
                    match self.push_once().await {
                        Ok(()) => backoff = Duration::from_secs(1),
                        Err(e) => {
                            if e.revoked {
                                self.signed_out_remotely().await;
                                return;
                            }
                            if e.is_unauthorized() {
                                // The next attempt refreshes the access token.
                                self.forget_access_token().await;
                            }
                            tracing::debug!("sync push failed: {}; retrying in {backoff:?}", e.message);
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(Duration::from_secs(300));
                            self.inner.push_notify.notify_one();
                        }
                    }
                }
                _ = self.inner.pull_notify.notified() => {
                    if !self.current(generation) { return; }
                    if let Err(e) = self.pull_all().await {
                        tracing::debug!("sync pull failed: {}", e.message);
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(300)) => {
                    if !self.current(generation) { return; }
                    self.inner.push_notify.notify_one();
                }
            }
        }
    }

    async fn push_once(&self) -> Result<(), CloudError> {
        let since = self
            .inner
            .persisted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pushed_revision;
        let changes = self
            .inner
            .store
            .read_async(move |r| r.changes_since(since))
            .await
            .map_err(CloudError::net)?;
        if changes.revision <= since {
            return Ok(());
        }
        let list = wire_changes(&changes);
        if !list.is_empty() {
            let token = self.access_token().await?;
            let device = self
                .inner
                .persisted
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .device_id
                .clone()
                .unwrap_or_else(|| "unknown-device".to_owned());
            for chunk in list.chunks(MAX_CHANGES_PER_PUSH) {
                let r: Result<Value, _> = self
                    .post(
                        "/v1/sync/push",
                        &json!({"deviceId": device, "changes": chunk}),
                        Some(&token),
                    )
                    .await;
                match r {
                    Ok(_) => {}
                    // One invalid change refuses the whole batch: push the
                    // changes one at a time and skip the ones refused, so a
                    // bad change never blocks the rest (or signs anyone out).
                    Err(e) if e.is_rejected() => {
                        tracing::warn!(
                            "sync push refused ({}); pushing changes one by one",
                            e.message
                        );
                        for change in chunk {
                            let one: Result<Value, _> = self
                                .post(
                                    "/v1/sync/push",
                                    &json!({"deviceId": device, "changes": [change]}),
                                    Some(&token),
                                )
                                .await;
                            match one {
                                Ok(_) => {}
                                Err(e) if e.is_rejected() => {
                                    let what = |k: &str| {
                                        change
                                            .get(k)
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("?")
                                            .to_owned()
                                    };
                                    tracing::warn!(
                                        "the cloud refused the {} {} change; skipping it: {}",
                                        what("entity"),
                                        what("id"),
                                        e.message
                                    );
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        self.inner
            .persisted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pushed_revision = changes.revision;
        self.save();
        Ok(())
    }

    async fn pull_all(&self) -> Result<(), CloudError> {
        let token = self.access_token().await?;
        let mut changed = false;
        for _ in 0..100 {
            let after = self
                .inner
                .persisted
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pull_revision;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Pull {
                changes: Vec<Value>,
                revision: u64,
                #[serde(default)]
                has_more: bool,
            }
            let page: Pull = self
                .get(&format!("/v1/sync/pull?after={after}&limit=500"), &token)
                .await?;
            {
                let mut p = self
                    .inner
                    .persisted
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                changed |= !page.changes.is_empty();
                for c in page.changes {
                    let key = format!(
                        "{}:{}",
                        c.get("entity").and_then(Value::as_str).unwrap_or("?"),
                        c.get("id").and_then(Value::as_str).unwrap_or("?")
                    );
                    if c.get("deleted").and_then(Value::as_bool) == Some(true) {
                        p.remote.remove(&key);
                    } else {
                        p.remote.insert(key, c);
                    }
                }
                p.pull_revision = p.pull_revision.max(page.revision);
            }
            self.save();
            if !page.has_more {
                break;
            }
        }
        if changed {
            self.remote_changed();
        }
        Ok(())
    }

    // ---- uplink ------------------------------------------------------------------

    async fn uplink_loop(&self, generation: u64) {
        let mut backoff = Duration::from_secs(1);
        loop {
            if !self.current(generation) {
                return;
            }
            match self.uplink_session(generation).await {
                Ok(()) => backoff = Duration::from_secs(1),
                Err(UplinkEnd::Revoked) => {
                    // 4403: the server says the device session is over.
                    // Believe it only if the refresh token is refused too.
                    self.forget_access_token().await;
                    match self.access_token().await {
                        Err(e) if e.revoked => {
                            self.signed_out_remotely().await;
                            return;
                        }
                        _ => tracing::debug!("uplink closed with 4403 but the session is live"),
                    }
                }
                Err(UplinkEnd::Stopped) => return,
                Err(UplinkEnd::Failed(e)) => {
                    tracing::debug!("uplink: {e}; reconnecting in {backoff:?}");
                }
            }
            let jitter = Duration::from_millis(rand::random::<u64>() % 500);
            tokio::time::sleep(backoff + jitter).await;
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
    }

    async fn uplink_session(&self, generation: u64) -> Result<(), UplinkEnd> {
        let Some(token) = self.token_or_sign_out().await else {
            return if self.signed_in() {
                Err(UplinkEnd::Failed("no access token".to_owned()))
            } else {
                Err(UplinkEnd::Stopped)
            };
        };
        let mut req = ws_url(&self.inner.base_url, "/v1/uplink")
            .into_client_request()
            .map_err(|e| UplinkEnd::Failed(e.to_string()))?;
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|_| UplinkEnd::Failed("bad token".to_owned()))?,
        );
        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(req),
        )
        .await
        .map_err(|_| UplinkEnd::Failed("connect timed out".to_owned()))?
        .map_err(|e| UplinkEnd::Failed(e.to_string()))?;
        let (device, offset) = {
            let p = self
                .inner
                .persisted
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (
                p.device_id
                    .clone()
                    .unwrap_or_else(|| "unknown-device".to_owned()),
                p.uplink_offset,
            )
        };
        let send = |v: Value| tungstenite::Message::Text(v.to_string().into());
        ws.send(send(json!({
            "type": "hello",
            "protocol": mx_proto::PROTOCOL_UPLINK,
            "token": token,
            "deviceId": device,
        })))
        .await
        .map_err(|e| UplinkEnd::Failed(e.to_string()))?;
        let mut welcomed = false;
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        // Re-auth well before the 15-minute access token expires.
        let mut reauth = tokio::time::interval(Duration::from_secs(10 * 60));
        reauth.tick().await;
        loop {
            if !self.current(generation) {
                let _ = ws.close(None).await;
                return Err(UplinkEnd::Stopped);
            }
            tokio::select! {
                msg = ws.next() => {
                    let msg = match msg {
                        Some(Ok(m)) => m,
                        Some(Err(e)) => return Err(UplinkEnd::Failed(e.to_string())),
                        None => return Ok(()),
                    };
                    match msg {
                        tungstenite::Message::Text(t) => {
                            let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                            match v.get("type").and_then(Value::as_str) {
                                Some("welcome") if !welcomed => {
                                    welcomed = true;
                                    ws.send(send(json!({"type": "subscribe", "topics": ["sync", "relay"], "after": offset})))
                                        .await
                                        .map_err(|e| UplinkEnd::Failed(e.to_string()))?;
                                    // M4 foundation: `team` in its own frame, so an M3
                                    // Worker's INVALID_TOPIC error leaves sync and relay
                                    // subscribed.
                                    ws.send(send(json!({"type": "subscribe", "topics": ["team"], "after": offset})))
                                        .await
                                        .map_err(|e| UplinkEnd::Failed(e.to_string()))?;
                                    self.inner.pull_notify.notify_one();
                                }
                                Some("event") => {
                                    if let Some(o) = v.get("offset").and_then(Value::as_u64) {
                                        ws.send(send(json!({"type": "ack", "offset": o})))
                                            .await
                                            .map_err(|e| UplinkEnd::Failed(e.to_string()))?;
                                        self.inner.persisted.lock().unwrap_or_else(|e| e.into_inner()).uplink_offset = o;
                                        self.save();
                                    }
                                    if v.get("topic").and_then(Value::as_str) == Some("sync") {
                                        self.inner.pull_notify.notify_one();
                                    }
                                    // M4 foundation: team and org events.
                                    if v.get("topic").and_then(Value::as_str) == Some("team") {
                                        self.team_event(v.get("data").cloned().unwrap_or(Value::Null));
                                    }
                                }
                                // M4 foundation: a `team` gap goes to the team handler.
                                Some("gap") if v.get("topic").and_then(Value::as_str) == Some("team") => {
                                    self.team_event(json!({"type": "gap"}));
                                }
                                Some("gap") => self.inner.pull_notify.notify_one(),
                                Some("ping") => {
                                    let _ = ws.send(send(json!({"type": "pong"}))).await;
                                }
                                _ => {}
                            }
                        }
                        tungstenite::Message::Close(frame) => {
                            let code = frame.as_ref().map(|f| u16::from(f.code)).unwrap_or(1000);
                            return match code {
                                4403 => Err(UplinkEnd::Revoked),
                                4401 => {
                                    *self.inner.token.lock().await = None;
                                    Err(UplinkEnd::Failed("token expired".to_owned()))
                                }
                                _ => Err(UplinkEnd::Failed(format!("closed with {code}"))),
                            };
                        }
                        _ => {}
                    }
                }
                _ = ping.tick() => {
                    ws.send(send(json!({"type": "ping"})))
                        .await
                        .map_err(|e| UplinkEnd::Failed(e.to_string()))?;
                }
                _ = reauth.tick() => {
                    *self.inner.token.lock().await = None;
                    if let Some(t) = self.token_or_sign_out().await {
                        ws.send(send(json!({"type": "auth", "token": t})))
                            .await
                            .map_err(|e| UplinkEnd::Failed(e.to_string()))?;
                    }
                }
            }
        }
    }
}

enum UplinkEnd {
    Revoked,
    Stopped,
    Failed(String),
}

async fn decode<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T, CloudError> {
    let status = resp.status();
    let bytes = resp.bytes().await.map_err(CloudError::net)?;
    if !status.is_success() {
        let err = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v.get("error").cloned());
        let field = |k: &str| {
            err.as_ref()
                .and_then(|e| e.get(k))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        return Err(CloudError {
            status: Some(status.as_u16()),
            code: field("code"),
            message: field("message").unwrap_or_else(|| format!("HTTP {status}")),
            revoked: false,
        });
    }
    serde_json::from_slice(&bytes).map_err(|e| CloudError {
        status: Some(status.as_u16()),
        code: None,
        message: format!("bad response: {e}"),
        revoked: false,
    })
}

/// `LAST_OWNER` → `lastOwner`.
fn camel_kind(code: &str) -> String {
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

/// A cloud API failure as a local-API error (see [`Cloud::api`]).
fn api_error(e: CloudError) -> ApiError {
    use mx_proto::ErrorReason;
    let kind = e.code.as_deref().map(camel_kind);
    match e.status {
        None => ApiError::kinded(
            ErrorReason::Internal,
            "offline",
            format!("the Multiplex cloud is unreachable: {}", e.message),
        ),
        Some(401) => ApiError::unauthenticated(e.message),
        Some(404) => ApiError::not_found(e.message),
        Some(403) => ApiError::kinded(ErrorReason::InvalidState, "forbidden", e.message),
        Some(409 | 410) => ApiError::kinded(
            ErrorReason::InvalidState,
            kind.as_deref().unwrap_or("conflict"),
            e.message,
        ),
        Some(413) => {
            let mut err = ApiError::invalid_params(e.message);
            err.0.data = Some(serde_json::json!({"kind": "tooLarge"}));
            err
        }
        Some(400 | 422) => ApiError::invalid_params(e.message),
        Some(s) => ApiError::internal(format!(
            "the Multiplex cloud failed (HTTP {s}): {}",
            e.message
        )),
    }
}

/// Maps a `/v1/me` body to [`mx_proto::local::AccountMe`] (lenient: unknown
/// org kinds count as teams, missing optional fields are absent).
pub fn parse_me(v: &Value) -> Option<mx_proto::local::AccountMe> {
    use mx_proto::local::{AccountDevice, AccountMe, AccountOrg, AccountUser, OrgKind};
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let u = v.get("user")?;
    let user = AccountUser {
        id: s(u, "id")?,
        login: s(u, "login")?,
        name: s(u, "name").filter(|n| !n.is_empty()),
        avatar_url: s(u, "avatarUrl"),
        email: s(u, "email").filter(|e| !e.is_empty()),
    };
    let orgs = v
        .get("orgs")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|o| {
                    Some(AccountOrg {
                        id: s(o, "id")?,
                        name: s(o, "name").unwrap_or_default(),
                        kind: if s(o, "kind").as_deref() == Some("personal") {
                            OrgKind::Personal
                        } else {
                            OrgKind::Team
                        },
                        // M3: unknown spellings are dropped, not fatal.
                        plan: o
                            .get("plan")
                            .and_then(|p| serde_json::from_value(p.clone()).ok()),
                        role: o
                            .get("role")
                            .and_then(|r| serde_json::from_value(r.clone()).ok()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let devices = v
        .get("devices")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|d| {
                    Some(AccountDevice {
                        id: s(d, "id")?,
                        name: s(d, "name").unwrap_or_default(),
                        created_at: d.get("createdAt").and_then(Value::as_i64).unwrap_or(0),
                        last_seen_at: d.get("lastSeenAt").and_then(Value::as_i64),
                        current: d.get("current").and_then(Value::as_bool).unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(AccountMe {
        user,
        orgs,
        devices,
    })
}

/// The sync `Change`s of local entity changes: metadata only (§4).
fn wire_changes(c: &StateChanges) -> Vec<Value> {
    let rev = c.revision;
    let title = |t: &str| mx_proto::chat::truncate_chars(t, MAX_SYNC_TITLE_CHARS);
    let mut out = Vec::new();
    for r in &c.repos {
        out.push(
            json!({"entity": "repo", "id": r.id, "revision": rev, "data": {
                "name": r.name, "defaultBranch": r.default_branch, "remoteUrl": r.remote_url,
                "createdAt": r.created_at, "updatedAt": r.updated_at,
            }}),
        );
    }
    for w in &c.workspaces {
        // M3: shortId, status, sectionId and the PR summary (protocols §5.9).
        out.push(json!({"entity": "workspace", "id": w.id, "revision": rev, "data": {
            "repoId": w.repo_id, "number": w.number, "dirName": w.dir_name, "title": title(&w.title),
            "branch": w.branch, "targetBranch": w.target_branch, "state": w.state,
            "stats": w.stats, "prUrl": w.pr_url, "createdAt": w.created_at, "updatedAt": w.updated_at,
            "shortId": (w.short_id > 0).then_some(w.short_id), "status": w.status,
            "sectionId": w.section_id, "pr": w.pr,
        }}));
    }
    for s in &c.sections {
        out.push(
            json!({"entity": "section", "id": s.id, "revision": rev, "data": {
                "name": title(&s.name), "sortOrder": s.sort_order,
                "createdAt": s.created_at, "updatedAt": s.updated_at,
            }}),
        );
    }
    for s in &c.sessions {
        out.push(
            json!({"entity": "session", "id": s.id, "revision": rev, "data": {
                "workspaceId": s.workspace_id, "title": title(&s.title), "status": s.status,
                "permissionMode": s.permission_mode, "model": s.model, "costUsd": s.cost_usd,
                "createdAt": s.created_at, "updatedAt": s.updated_at,
            }}),
        );
    }
    for (entity, ids) in [
        ("repo", &c.deleted_repo_ids),
        ("workspace", &c.deleted_workspace_ids),
        ("session", &c.deleted_session_ids),
        ("section", &c.deleted_section_ids),
    ] {
        for id in ids {
            out.push(json!({"entity": entity, "id": id, "revision": rev, "deleted": true}));
        }
    }
    // JSON null fields are dropped so data stays small.
    for ch in &mut out {
        if let Some(Value::Object(d)) = ch.get_mut("data") {
            d.retain(|_, v| !v.is_null());
        }
    }
    out
}

// M4 team: status-preserving calls for the team routes (binary snapshots,
// 429 and route-specific error codes are mapped by `m4::team`).
/// A cloud reply as received (any status).
pub struct RawReply {
    pub status: u16,
    pub headers: reqwest::header::HeaderMap,
    pub body: Vec<u8>,
}

impl RawReply {
    /// The API's `error.code`, if the body carries one.
    pub fn error_code(&self) -> Option<String> {
        serde_json::from_slice::<Value>(&self.body)
            .ok()?
            .get("error")?
            .get("code")?
            .as_str()
            .map(str::to_owned)
    }

    /// The API's `error.message`, else `HTTP <status>`.
    pub fn error_message(&self) -> String {
        serde_json::from_slice::<Value>(&self.body)
            .ok()
            .and_then(|v| v.get("error")?.get("message")?.as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {}", self.status))
    }
}

impl Cloud {
    /// An authenticated call that returns every HTTP status to the caller.
    /// `body` is `(bytes, content type)`. Errors: signed out or session
    /// ended → `UNAUTHENTICATED`; unreachable → `INTERNAL` `kind: "offline"`.
    pub async fn api_raw(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<(Vec<u8>, &'static str)>,
    ) -> ApiResult<RawReply> {
        if !self.signed_in() {
            return Err(ApiError::unauthenticated("not signed in to Multiplex"));
        }
        for attempt in 0..2 {
            let token = match self.access_token().await {
                Ok(t) => t,
                Err(e) if e.revoked => {
                    self.signed_out_remotely().await;
                    return Err(ApiError::unauthenticated("signed out"));
                }
                Err(e) => return Err(api_error(e)),
            };
            let mut req = self
                .inner
                .http
                .request(method.clone(), format!("{}{path}", self.inner.base_url))
                .bearer_auth(&token);
            if let Some((bytes, ct)) = &body {
                req = req
                    .header(reqwest::header::CONTENT_TYPE, *ct)
                    .body(bytes.clone());
            }
            let resp = req
                .send()
                .await
                .map_err(|e| api_error(CloudError::net(e)))?;
            let status = resp.status().as_u16();
            let headers = resp.headers().clone();
            let body = resp
                .bytes()
                .await
                .map_err(|e| api_error(CloudError::net(e)))?
                .to_vec();
            if status == 401 && attempt == 0 {
                self.forget_access_token().await;
                continue;
            }
            if status == 401 {
                return Err(ApiError::unauthenticated("signed out"));
            }
            return Ok(RawReply {
                status,
                headers,
                body,
            });
        }
        Err(ApiError::unauthenticated("signed out"))
    }
}
// End M4 team.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_rfc7636_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (v, c) = pkce_pair();
        assert_eq!(v.len(), 43);
        assert_eq!(c.len(), 43);
        assert!(
            v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
    }

    #[test]
    fn only_a_refused_refresh_signs_out() {
        let e = |status| CloudError {
            status: Some(status),
            code: None,
            message: String::new(),
            revoked: false,
        };
        // A validation error (e.g. change data over 16 KiB) is not an auth
        // problem, and a 401 on a data call only means "refresh the token".
        assert!(e(400).is_rejected() && !e(400).is_unauthorized() && !e(400).revoked);
        assert!(e(401).is_unauthorized() && !e(401).revoked);
        assert!(!e(403).is_unauthorized() && !e(403).is_rejected());
        assert!(!CloudError::net("offline").revoked);
    }

    #[test]
    fn titles_are_capped_for_sync() {
        let c = StateChanges {
            revision: 1,
            sessions: vec![mx_proto::Session {
                title: "t".repeat(50_000),
                ..serde_json::from_value(json!({
                    "id": "s", "workspaceId": "w", "title": "", "status": "idle",
                    "permissionMode": "default", "createdAt": 1, "updatedAt": 1
                }))
                .unwrap()
            }],
            ..Default::default()
        };
        let w = wire_changes(&c);
        assert!(w[0]["data"].to_string().len() < 16 * 1024);
    }

    #[test]
    fn me_mapping() {
        let me = parse_me(&json!({
            "user": {"id": "u1", "login": "wilson", "name": null, "avatarUrl": "https://a/u1.png"},
            "orgs": [{"id": "o1", "name": "wilson", "kind": "personal", "role": "owner"},
                     {"id": "o2", "name": "Acme", "kind": "enterprise"}],
            "devices": [{"id": "d1", "name": "Mac", "createdAt": 1, "lastSeenAt": 2, "current": true},
                        {"id": "d2", "name": "iPhone", "createdAt": 3, "lastSeenAt": null, "current": false}]
        }))
        .unwrap();
        assert_eq!(me.user.name, None);
        assert_eq!(me.orgs[0].kind, mx_proto::local::OrgKind::Personal);
        assert_eq!(me.orgs[1].kind, mx_proto::local::OrgKind::Team);
        assert!(me.devices[0].current && !me.devices[1].current);
        assert_eq!(me.devices[1].last_seen_at, None);
        assert!(parse_me(&json!({"orgs": []})).is_none());
    }

    #[test]
    fn urls() {
        assert_eq!(
            ws_url("https://api.x.y/", "/v1/uplink"),
            "wss://api.x.y/v1/uplink"
        );
        assert_eq!(
            ws_url("http://127.0.0.1:9", "/v1/uplink"),
            "ws://127.0.0.1:9/v1/uplink"
        );
        assert!(!device_name().is_empty());
    }

    #[test]
    fn change_mapping() {
        let c = StateChanges {
            revision: 7,
            repos: vec![mx_proto::Repo {
                id: "r1".into(),
                name: "app".into(),
                path: "/secret/path".into(),
                default_branch: "main".into(),
                remote_url: None,
                settings: Default::default(),
                created_at: 1,
                updated_at: 2,
                display_name: None,
                hidden: false,
                sort_order: None,
                remote: "origin".into(),
                icon: None,
            }],
            deleted_session_ids: vec!["s1".into()],
            ..Default::default()
        };
        let w = wire_changes(&c);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0]["entity"], "repo");
        assert_eq!(w[0]["revision"], 7);
        assert!(w[0]["data"].get("path").is_none(), "paths are not synced");
        assert!(w[0]["data"].get("remoteUrl").is_none());
        assert_eq!(
            w[1],
            json!({"entity":"session","id":"s1","revision":7,"deleted":true})
        );
    }
}
