//! The relay host (§4 "Relay", §5.9 "Relay E2E"): this Mac's end of remote
//! control.
//!
//! The daemon keeps one WebSocket to `GET /v1/relay/host?deviceId=…` (the
//! `RelayHost` Durable Object of this device). The DO forwards opaque frames:
//!
//! - s→h `{"type":"open","conn":"<id>"}`: a remote client connected.
//! - s→h `{"type":"close","conn":"<id>"}`: it went away.
//! - both ways `{"conn":"<id>","dataB64":"…"}`: bytes of that connection.
//! - h→s `{"type":"close","conn":"<id>"}`: drop a client.
//! - `{"type":"ping"}`/`{"type":"pong"}`, and `{"type":"auth","token"}` →
//!   `{"type":"authed"}` to keep the socket authorized past the access
//!   token's 15 minutes.
//!
//! **End to end.** Every data frame of a connection carries exactly one
//! Noise message (`Noise_XX_25519_ChaChaPoly_BLAKE2s`; the relay sees only
//! ciphertext). The client starts the handshake; the host answers with its
//! static key (kept in the Keychain, `build.multiplex.relay`). The client's
//! last handshake message carries its [`ClientHello`]: `{"pair":code,
//! "name":…}` the first time (a code from `remote.pairingStart`), then
//! `{"hello":name}`, accepted only for a paired, unrevoked static key. The
//! host's first transport message is a [`HostWelcome`]. After that the
//! plaintext is the local API's newline-delimited JSON-RPC, exactly as on
//! the Unix socket (`hello` first), split into messages of at most
//! [`MAX_PLAINTEXT`] bytes.
//!
//! The relay only runs while `remoteControlEnabled` is on and the daemon is
//! signed in; otherwise it does not connect, and an `open` that still
//! arrives is refused with a `close`.
//!
//! **What a remote client may call.** The bridge, not the client's own
//! `hello`, decides: requests that would widen or end remote access, or
//! reach the account and its secrets ([`remote_allowed`]), are answered
//! here with `INVALID_STATE` `kind: "remoteNotAllowed"` and never reach the
//! local API.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use futures_util::{SinkExt, StreamExt};
use mx_proto::m3::cloud::PairedDevice;
use mx_store::Queries;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::error::{ApiError, ApiResult};
use mx_proto::ErrorReason;
use mx_proto::rpc::FrameDecoder;

/// The Noise protocol of remote control.
pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
/// The DO's limit; more `open`s than this are refused here too.
pub const MAX_CONNECTIONS: usize = 8;
/// Largest Noise message (the spec's limit).
pub const MAX_NOISE_MESSAGE: usize = 65535;
/// Plaintext bytes per transport message (leaves room for the 16-byte tag).
pub const MAX_PLAINTEXT: usize = 60_000;
/// Raw bytes read from a local connection at a time.
const READ_CHUNK: usize = 256 * 1024;
/// Buffer of a bridged connection (each direction).
const BRIDGE_BUFFER: usize = 256 * 1024;
/// Data frames queued toward one local connection before it counts as
/// stuck and is dropped.
const BRIDGE_QUEUE: usize = 256;
const PING_EVERY: Duration = Duration::from_secs(30);
const REAUTH_EVERY: Duration = Duration::from_secs(10 * 60);
/// A client must finish the handshake (and be authorized) within this.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// The secret holding the host's static keypair.
const STATIC_KEY: &str = "static-key";

/// Whether remote control may be offered at all (`hello.features` lists
/// `remoteControl`). Before E2E encryption this needed the developer flag
/// `MULTIPLEX_DEV_REMOTE_CONTROL`; with Noise it is always available and
/// `remoteControlEnabled` alone gates the host connection.
pub fn dev_flag() -> bool {
    true
}

/// Serves one bridged connection (the daemon spawns `server::serve_stream`).
pub type Handler = Arc<dyn Fn(DuplexStream) + Send + Sync>;

/// A boxed future (the [`RelayAuth`] hooks).
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The first thing a client says, inside the handshake's last message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ClientHello {
    /// First connection: the one-time code of a pairing, and a device name.
    Pair { pair: String, name: String },
    /// Later connections of a paired device.
    Hello { hello: String },
}

/// The host's first transport message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostWelcome {
    pub ok: bool,
    /// The client as this Mac knows it (on success).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<PairedDevice>,
    /// Why it was refused: `unknownDevice`, `badCode`, `expired`, `revoked`,
    /// `badHello`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A refusal: `(error, message)`.
pub type Refusal = (String, String);

/// Who may use the relay. The daemon's cloud area implements it (pairings
/// and `paired_devices`).
pub trait RelayAuth: Send + Sync {
    /// A client finished the handshake with `client_key` and said `hello`.
    fn authorize(
        &self,
        client_key: Vec<u8>,
        hello: ClientHello,
    ) -> BoxFuture<Result<PairedDevice, Refusal>>;
    /// An authorized connection of `device_id` ended.
    fn disconnected(&self, device_id: String) -> BoxFuture<()>;
    /// The subset of `device_ids` that is revoked now.
    fn revoked(&self, device_ids: Vec<String>) -> BoxFuture<Vec<String>>;
}

/// A Curve25519 static keypair.
#[derive(Clone, PartialEq, Eq)]
pub struct StaticKey {
    pub private: Vec<u8>,
    pub public: Vec<u8>,
}

impl std::fmt::Debug for StaticKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticKey")
            .field("public", &B64URL.encode(&self.public))
            .finish_non_exhaustive()
    }
}

pub fn noise_params() -> snow::params::NoiseParams {
    NOISE_PARAMS.parse().expect("valid Noise parameters")
}

/// A fresh static keypair.
pub fn generate_keypair() -> StaticKey {
    let kp = snow::Builder::new(noise_params())
        .generate_keypair()
        .expect("the default resolver generates X25519 keys");
    StaticKey {
        private: kp.private,
        public: kp.public,
    }
}

impl StaticKey {
    /// `{"private":"<b64>","public":"<b64>"}` (how it is stored).
    pub fn to_json(&self) -> String {
        json!({"private": B64.encode(&self.private), "public": B64.encode(&self.public)})
            .to_string()
    }

    pub fn from_json(s: &str) -> Option<StaticKey> {
        let v: Value = serde_json::from_str(s).ok()?;
        let get = |k: &str| B64.decode(v.get(k)?.as_str()?).ok();
        let key = StaticKey {
            private: get("private")?,
            public: get("public")?,
        };
        (key.private.len() == 32 && key.public.len() == 32).then_some(key)
    }
}

/// The host URL for this device.
pub fn host_url(base: &str, device_id: &str) -> String {
    let mut u = super::ws_url(base, "/v1/relay/host");
    u.push_str("?deviceId=");
    u.push_str(&url::form_urlencoded::byte_serialize(device_id.as_bytes()).collect::<String>());
    u
}

/// Encrypts `plain` into one or more transport messages.
pub fn seal(t: &mut snow::TransportState, plain: &[u8]) -> Result<Vec<Vec<u8>>, snow::Error> {
    let mut out = Vec::new();
    for chunk in plain.chunks(MAX_PLAINTEXT) {
        let mut buf = vec![0u8; chunk.len() + 16];
        let n = t.write_message(chunk, &mut buf)?;
        buf.truncate(n);
        out.push(buf);
    }
    Ok(out)
}

/// Decrypts one transport message.
pub fn open(t: &mut snow::TransportState, msg: &[u8]) -> Result<Vec<u8>, snow::Error> {
    let mut buf = vec![0u8; msg.len()];
    let n = t.read_message(msg, &mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

/// Something a bridged local connection produced.
enum Out {
    Data { conn: String, bytes: Vec<u8> },
    Closed { conn: String },
}

/// A remote client bridged to a local-API connection.
struct Bridge {
    to_local: mpsc::Sender<Vec<u8>>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        // Dropping both halves of the duplex ends the local connection.
        self.reader.abort();
        self.writer.abort();
    }
}

impl Bridge {
    fn open(conn: &str, handler: &Handler, out: &mpsc::Sender<Out>) -> Bridge {
        let (local, remote) = tokio::io::duplex(BRIDGE_BUFFER);
        handler(local);
        let (mut rd, mut wr) = tokio::io::split(remote);
        let (to_local, mut rx) = mpsc::channel::<Vec<u8>>(BRIDGE_QUEUE);
        let (refused_out, refused_id) = (out.clone(), conn.to_owned());
        let writer = tokio::spawn(async move {
            // Whole lines only: each request is checked before it goes on.
            let mut dec = FrameDecoder::new();
            'read: while let Some(bytes) = rx.recv().await {
                dec.push(&bytes);
                let mut pass = Vec::new();
                while let Some(line) = dec.next_line() {
                    let Ok(line) = line else {
                        // Longer than any local-API frame: end the connection.
                        break 'read;
                    };
                    match remote_refusal(&line) {
                        Refused::No => {
                            pass.extend_from_slice(&line);
                            pass.push(b'\n');
                        }
                        Refused::Silently => {}
                        Refused::Answer(frame) => {
                            let frame = Out::Data {
                                conn: refused_id.clone(),
                                bytes: frame,
                            };
                            if refused_out.send(frame).await.is_err() {
                                break 'read;
                            }
                        }
                    }
                }
                if !pass.is_empty() && wr.write_all(&pass).await.is_err() {
                    break;
                }
            }
            let _ = wr.shutdown().await;
        });
        let (out, id) = (out.clone(), conn.to_owned());
        let reader = tokio::spawn(async move {
            let mut buf = vec![0u8; READ_CHUNK];
            loop {
                match rd.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let frame = Out::Data {
                            conn: id.clone(),
                            bytes: buf[..n].to_vec(),
                        };
                        if out.send(frame).await.is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = out.send(Out::Closed { conn: id }).await;
        });
        Bridge {
            to_local,
            reader,
            writer,
        }
    }
}

/// Methods a remote client may not call: they would pair or revoke
/// devices, reach the account, its organizations and secrets, or stop the
/// daemon. `account.me` and `org.members` stay readable.
const REMOTE_DENIED: &[&str] = &[
    "remote.pairingStart",
    "remote.pairingCancel",
    "remote.revoke",
    "account.signInStart",
    "account.signInComplete",
    "account.signOut",
    "account.revokeDevice",
    "account.export",
    "org.create",
    "org.rename",
    "org.delete",
    "org.invite",
    "org.join",
    "org.setRole",
    "org.removeMember",
    "org.leave",
    "linear.connect",
    "linear.disconnect",
    "github.token",
    "github.setToken",
    "daemon.shutdown",
];

/// `settings.update` keys a remote client may not change.
const REMOTE_DENIED_SETTINGS: &[&str] = &["remoteControlEnabled", "remoteKeepAwake"];

/// Whether a remote client may call `method` with `params`.
pub fn remote_allowed(method: &str, params: Option<&Value>) -> bool {
    if REMOTE_DENIED.contains(&method) {
        return false;
    }
    if method == "settings.update" {
        let touches = |p: &Value| REMOTE_DENIED_SETTINGS.iter().any(|k| p.get(*k).is_some());
        return !params.is_some_and(touches);
    }
    true
}

/// What the bridge does with one line from a remote client.
#[derive(Debug, PartialEq)]
enum Refused {
    /// Pass it to the local API.
    No,
    /// A refused notification: drop it.
    Silently,
    /// A refused request: this error response goes back to the client.
    Answer(Vec<u8>),
}

/// Checks one JSON-RPC line from a remote client. Lines that aren't
/// requests go on unchanged (the local API answers them as usual).
fn remote_refusal(line: &[u8]) -> Refused {
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(line) else {
        return Refused::No;
    };
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Refused::No;
    };
    if remote_allowed(method, obj.get("params")) {
        return Refused::No;
    }
    let Some(id) = obj
        .get("id")
        .and_then(|v| mx_proto::rpc::Id::deserialize(v).ok())
    else {
        return Refused::Silently;
    };
    let e = ApiError::kinded(
        ErrorReason::InvalidState,
        "remoteNotAllowed",
        format!("{method} can only be used on the Mac itself"),
    );
    match mx_proto::encode_error(Some(&id), &e.0) {
        Ok(frame) => Refused::Answer(frame),
        Err(_) => Refused::Silently,
    }
}

/// One client connection's Noise state.
enum ConnState {
    /// Waiting for the client's `e`.
    Start(Box<snow::HandshakeState>),
    /// Sent `e, ee, s, es`; waiting for `s, se` and the hello.
    Responded(Box<snow::HandshakeState>),
    /// The handshake carried no hello: the first transport message must.
    AwaitHello(Box<snow::TransportState>),
    Open {
        transport: Box<snow::TransportState>,
        bridge: Bridge,
        device_id: String,
    },
    /// Taken out while a frame is handled (never seen otherwise).
    Taken,
}

struct Conn {
    state: ConnState,
    opened: Instant,
}

impl Conn {
    fn device_id(&self) -> Option<&str> {
        match &self.state {
            ConnState::Open { device_id, .. } => Some(device_id),
            _ => None,
        }
    }
}

/// What to do after a client frame.
enum Step {
    /// Send these frames.
    Send(Vec<Value>),
    /// Send these frames, then close the connection.
    Close(Vec<Value>, String),
}

/// Why a host session ended.
enum End {
    /// Remote control was turned off (or the daemon signed out / stopped).
    Disabled,
    /// The access token was refused (4401): refresh and reconnect.
    Unauthorized,
    Failed(String),
}

fn text(v: Value) -> tungstenite::Message {
    tungstenite::Message::Text(v.to_string().into())
}

fn data_frame(conn: &str, bytes: &[u8]) -> Value {
    json!({"conn": conn, "dataB64": B64.encode(bytes)})
}

impl super::Cloud {
    /// Bridges relay connections to the local API (set once by the daemon).
    /// Without a handler the relay never connects.
    pub fn set_relay_handler(&self, handler: Handler) {
        let _ = self.inner.relay_handler.set(handler);
    }

    /// Who may connect (set once by the daemon). Without it the relay never
    /// connects.
    pub fn set_relay_auth(&self, auth: Arc<dyn RelayAuth>) {
        let _ = self.inner.relay_auth.set(auth);
        self.inner.relay_changed.notify_waiters();
    }

    /// Settings changed: the relay re-checks `remoteControlEnabled`.
    pub fn settings_changed(&self) {
        self.inner.relay_changed.notify_waiters();
        self.inner.account_changed.notify_waiters();
    }

    /// A paired device was revoked: its live connections close.
    pub fn relay_devices_changed(&self) {
        self.inner.relay_changed.notify_waiters();
    }

    /// This Mac's relay static keypair (created once, on first use).
    pub fn relay_static_key(&self) -> ApiResult<StaticKey> {
        let mut cached = self
            .inner
            .relay_key
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(k) = cached.as_ref() {
            return Ok(k.clone());
        }
        let k = match self
            .inner
            .relay_secrets
            .get(STATIC_KEY)
            .and_then(|s| StaticKey::from_json(&s))
        {
            Some(k) => k,
            None => {
                let k = generate_keypair();
                self.inner
                    .relay_secrets
                    .set(STATIC_KEY, &k.to_json())
                    .map_err(ApiError::internal)?;
                k
            }
        };
        *cached = Some(k.clone());
        Ok(k)
    }

    /// Whether the relay may serve: a handler and an authorizer, the
    /// setting, a sign-in, and this sign-in generation still current.
    async fn relay_allowed(&self, generation: u64) -> bool {
        if self.inner.relay_handler.get().is_none()
            || self.inner.relay_auth.get().is_none()
            || !self.current(generation)
        {
            return false;
        }
        self.inner
            .store
            .read_async(|r| r.get_settings())
            .await
            .map(|s| s.remote_control_enabled && s.account.is_some())
            .unwrap_or(false)
    }

    /// Keeps the host connection up while remote control is allowed.
    pub(super) async fn relay_loop(&self, generation: u64) {
        let mut backoff = Duration::from_secs(1);
        loop {
            if !self.current(generation) {
                return;
            }
            // Created before the check: `notify_waiters` reaches a
            // `Notified` from its creation on, so no change slips through.
            let changed = self.inner.relay_changed.notified();
            if !self.relay_allowed(generation).await {
                tokio::select! {
                    _ = changed => {}
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
                continue;
            }
            match self.relay_session(generation).await {
                End::Disabled => {
                    backoff = Duration::from_secs(1);
                    continue;
                }
                End::Unauthorized => {
                    self.forget_access_token().await;
                    tracing::debug!("relay: access token refused; refreshing");
                }
                End::Failed(e) => tracing::debug!("relay: {e}; reconnecting in {backoff:?}"),
            }
            let jitter = Duration::from_millis(rand::random::<u64>() % 500);
            let changed = self.inner.relay_changed.notified();
            tokio::select! {
                _ = changed => {}
                _ = tokio::time::sleep(backoff + jitter) => {}
            }
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
    }

    /// Runs one host connection until it ends.
    async fn relay_session(&self, generation: u64) -> End {
        let (Some(handler), Some(auth)) = (
            self.inner.relay_handler.get().cloned(),
            self.inner.relay_auth.get().cloned(),
        ) else {
            return End::Disabled;
        };
        let key = match self.relay_static_key() {
            Ok(k) => k,
            Err(e) => return End::Failed(format!("no relay key: {}", e.message())),
        };
        let Some(token) = self.token_or_sign_out().await else {
            return if self.signed_in() {
                End::Failed("no access token".to_owned())
            } else {
                End::Disabled
            };
        };
        let Some(device) = self.device_id() else {
            return End::Failed("no device id yet".to_owned());
        };
        let mut req = match host_url(&self.inner.base_url, &device).into_client_request() {
            Ok(r) => r,
            Err(e) => return End::Failed(e.to_string()),
        };
        match format!("Bearer {token}").parse() {
            Ok(v) => {
                req.headers_mut().insert("Authorization", v);
            }
            Err(_) => return End::Failed("bad token".to_owned()),
        }
        let ws = match tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(req),
        )
        .await
        {
            Err(_) => return End::Failed("connect timed out".to_owned()),
            Ok(Err(tungstenite::Error::Http(resp))) if resp.status().as_u16() == 401 => {
                return End::Unauthorized;
            }
            Ok(Err(e)) => return End::Failed(e.to_string()),
            Ok(Ok((ws, _))) => ws,
        };
        tracing::info!("relay host connected");
        let (mut sink, mut stream) = ws.split();
        let (out_tx, mut out_rx) = mpsc::channel::<Out>(BRIDGE_QUEUE);
        let mut conns: HashMap<String, Conn> = HashMap::new();
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        let mut sweep = tokio::time::interval(Duration::from_secs(5));
        sweep.tick().await;
        let mut reauth = tokio::time::interval(REAUTH_EVERY);
        reauth.tick().await;
        macro_rules! send {
            ($v:expr) => {
                if let Err(e) = sink.send(text($v)).await {
                    drop_all(&mut conns, &auth);
                    return End::Failed(e.to_string());
                }
            };
        }
        macro_rules! close_conn {
            ($conn:expr) => {{
                let conn: String = $conn;
                if let Some(c) = conns.remove(&conn) {
                    if let Some(id) = c.device_id() {
                        tokio::spawn(auth.disconnected(id.to_owned()));
                    }
                }
                send!(json!({"type": "close", "conn": conn}));
            }};
        }
        loop {
            let changed = self.inner.relay_changed.notified();
            tokio::select! {
                msg = stream.next() => {
                    let msg = match msg {
                        Some(Ok(m)) => m,
                        Some(Err(e)) => {
                            drop_all(&mut conns, &auth);
                            return End::Failed(e.to_string());
                        }
                        None => {
                            drop_all(&mut conns, &auth);
                            return End::Failed("relay closed".to_owned());
                        }
                    };
                    let t = match msg {
                        tungstenite::Message::Text(t) => t,
                        tungstenite::Message::Close(frame) => {
                            drop_all(&mut conns, &auth);
                            let code = frame.as_ref().map(|f| u16::from(f.code)).unwrap_or(1000);
                            return if code == 4401 {
                                End::Unauthorized
                            } else {
                                End::Failed(format!("relay closed with {code}"))
                            };
                        }
                        _ => continue,
                    };
                    let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                    let conn = v.get("conn").and_then(Value::as_str).map(str::to_owned);
                    match (v.get("type").and_then(Value::as_str), conn) {
                        (Some("open"), Some(conn)) => {
                            if !self.relay_allowed(generation).await {
                                tracing::warn!("relay: refused connection {conn}: remote control is off");
                                send!(json!({"type": "close", "conn": conn}));
                            } else if conns.len() >= MAX_CONNECTIONS || conns.contains_key(&conn) {
                                send!(json!({"type": "close", "conn": conn}));
                            } else {
                                match responder(&key) {
                                    Ok(hs) => {
                                        conns.insert(conn, Conn {
                                            state: ConnState::Start(Box::new(hs)),
                                            opened: Instant::now(),
                                        });
                                    }
                                    Err(e) => {
                                        tracing::warn!("relay: no Noise responder: {e}");
                                        send!(json!({"type": "close", "conn": conn}));
                                    }
                                }
                            }
                        }
                        (Some("close"), Some(conn)) => {
                            if let Some(id) = conns.remove(&conn).and_then(|c| c.device_id().map(str::to_owned)) {
                                tracing::info!("relay: device {id} disconnected");
                                tokio::spawn(auth.disconnected(id));
                            }
                        }
                        (None, Some(conn)) => {
                            let data = v
                                .get("dataB64")
                                .and_then(Value::as_str)
                                .and_then(|d| B64.decode(d).ok());
                            let step = match (conns.get_mut(&conn), data) {
                                (Some(c), Some(bytes)) => {
                                    client_frame(&conn, c, &bytes, &handler, &out_tx, &auth).await
                                }
                                _ => Step::Close(Vec::new(), "unknown connection or bad data".to_owned()),
                            };
                            match step {
                                Step::Send(frames) => {
                                    for f in frames {
                                        send!(f);
                                    }
                                }
                                Step::Close(frames, why) => {
                                    for f in frames {
                                        send!(f);
                                    }
                                    tracing::info!("relay: closing connection {conn}: {why}");
                                    close_conn!(conn);
                                }
                            }
                        }
                        (Some("ping"), _) => send!(json!({"type": "pong"})),
                        (Some("error"), _) => tracing::warn!("relay error frame: {v}"),
                        _ => {}
                    }
                }
                out = out_rx.recv() => match out {
                    Some(Out::Data { conn, bytes }) => {
                        let sealed = match conns.get_mut(&conn).map(|c| &mut c.state) {
                            Some(ConnState::Open { transport, .. }) => Some(seal(transport, &bytes)),
                            _ => None,
                        };
                        match sealed {
                            Some(Ok(msgs)) => {
                                for m in msgs {
                                    send!(data_frame(&conn, &m));
                                }
                            }
                            Some(Err(e)) => {
                                tracing::warn!("relay: encrypt failed on {conn}: {e}");
                                close_conn!(conn);
                            }
                            None => {}
                        }
                    }
                    Some(Out::Closed { conn }) if conns.contains_key(&conn) => close_conn!(conn),
                    _ => {}
                },
                _ = ping.tick() => send!(json!({"type": "ping"})),
                _ = sweep.tick() => {
                    let stale: Vec<String> = conns
                        .iter()
                        .filter(|(_, c)| c.device_id().is_none() && c.opened.elapsed() > HANDSHAKE_TIMEOUT)
                        .map(|(k, _)| k.clone())
                        .collect();
                    for conn in stale {
                        tracing::info!("relay: connection {conn} did not finish the handshake");
                        close_conn!(conn);
                    }
                }
                _ = reauth.tick() => {
                    self.forget_access_token().await;
                    match self.token_or_sign_out().await {
                        Some(t) => send!(json!({"type": "auth", "token": t})),
                        None if !self.signed_in() => {
                            drop_all(&mut conns, &auth);
                            return End::Disabled;
                        }
                        None => {}
                    }
                }
                _ = changed => {
                    if !self.relay_allowed(generation).await {
                        for conn in conns.keys() {
                            let _ = sink.send(text(json!({"type": "close", "conn": conn}))).await;
                        }
                        drop_all(&mut conns, &auth);
                        let _ = sink.close().await;
                        tracing::info!("relay host disconnected: remote control is off");
                        return End::Disabled;
                    }
                    // A device may have been revoked: close its connections.
                    let ids: Vec<String> = conns.values().filter_map(|c| c.device_id().map(str::to_owned)).collect();
                    if !ids.is_empty() {
                        let revoked = auth.revoked(ids).await;
                        let gone: Vec<String> = conns
                            .iter()
                            .filter(|(_, c)| c.device_id().is_some_and(|d| revoked.iter().any(|r| r == d)))
                            .map(|(k, _)| k.clone())
                            .collect();
                        for conn in gone {
                            tracing::info!("relay: closing {conn}: its device was revoked");
                            close_conn!(conn);
                        }
                    }
                }
            }
        }
    }
}

/// Every connection ends (the host socket went away).
fn drop_all(conns: &mut HashMap<String, Conn>, auth: &Arc<dyn RelayAuth>) {
    for (_, c) in conns.drain() {
        if let Some(id) = c.device_id() {
            tokio::spawn(auth.disconnected(id.to_owned()));
        }
    }
}

fn responder(key: &StaticKey) -> Result<snow::HandshakeState, snow::Error> {
    snow::Builder::new(noise_params())
        .local_private_key(&key.private)?
        .build_responder()
}

fn welcome_frames(
    conn: &str,
    t: &mut snow::TransportState,
    w: &HostWelcome,
) -> Result<Vec<Value>, String> {
    let bytes = serde_json::to_vec(w).map_err(|e| e.to_string())?;
    seal(t, &bytes)
        .map(|msgs| msgs.iter().map(|m| data_frame(conn, m)).collect())
        .map_err(|e| e.to_string())
}

/// Authorizes a hello; on success the connection opens its bridge.
async fn authorize(
    conn_id: &str,
    conn: &mut Conn,
    mut transport: Box<snow::TransportState>,
    hello_bytes: &[u8],
    handler: &Handler,
    out: &mpsc::Sender<Out>,
    auth: &Arc<dyn RelayAuth>,
) -> Step {
    let client_key = transport.get_remote_static().map(<[u8]>::to_vec);
    let hello: Option<ClientHello> = serde_json::from_slice(hello_bytes).ok();
    let refuse = |transport: &mut snow::TransportState, error: &str, message: &str| {
        let w = HostWelcome {
            ok: false,
            device: None,
            error: Some(error.to_owned()),
            message: Some(message.to_owned()),
        };
        let frames = welcome_frames(conn_id, transport, &w).unwrap_or_default();
        Step::Close(frames, format!("refused: {message}"))
    };
    let (Some(client_key), Some(hello)) = (client_key, hello) else {
        return refuse(
            &mut transport,
            "badHello",
            "the first message must be a pair or hello",
        );
    };
    match auth.authorize(client_key, hello).await {
        Ok(device) => {
            let w = HostWelcome {
                ok: true,
                device: Some(device.clone()),
                error: None,
                message: None,
            };
            let frames = match welcome_frames(conn_id, &mut transport, &w) {
                Ok(f) => f,
                Err(e) => {
                    // Counted as connected by the authorizer: count it out.
                    tokio::spawn(auth.disconnected(device.id));
                    return Step::Close(Vec::new(), e);
                }
            };
            tracing::info!("relay: device {} ({}) connected", device.name, device.id);
            conn.state = ConnState::Open {
                transport,
                bridge: Bridge::open(conn_id, handler, out),
                device_id: device.id,
            };
            Step::Send(frames)
        }
        Err((error, message)) => refuse(&mut transport, &error, &message),
    }
}

/// One data frame from a client.
async fn client_frame(
    conn_id: &str,
    conn: &mut Conn,
    bytes: &[u8],
    handler: &Handler,
    out: &mpsc::Sender<Out>,
    auth: &Arc<dyn RelayAuth>,
) -> Step {
    if bytes.len() > MAX_NOISE_MESSAGE {
        return Step::Close(Vec::new(), "message too large".to_owned());
    }
    // Take the state out; every arm that continues puts the next one back.
    match std::mem::replace(&mut conn.state, ConnState::Taken) {
        ConnState::Taken => Step::Close(Vec::new(), "connection state lost".to_owned()),
        ConnState::Start(mut hs) => {
            let mut payload = vec![0u8; MAX_NOISE_MESSAGE];
            if let Err(e) = hs.read_message(bytes, &mut payload) {
                return Step::Close(Vec::new(), format!("bad handshake: {e}"));
            }
            let mut msg = vec![0u8; MAX_NOISE_MESSAGE];
            let n = match hs.write_message(&[], &mut msg) {
                Ok(n) => n,
                Err(e) => return Step::Close(Vec::new(), format!("handshake failed: {e}")),
            };
            conn.state = ConnState::Responded(hs);
            Step::Send(vec![data_frame(conn_id, &msg[..n])])
        }
        ConnState::Responded(mut hs) => {
            let mut payload = vec![0u8; MAX_NOISE_MESSAGE];
            let n = match hs.read_message(bytes, &mut payload) {
                Ok(n) => n,
                Err(e) => return Step::Close(Vec::new(), format!("bad handshake: {e}")),
            };
            let transport = match hs.into_transport_mode() {
                Ok(t) => Box::new(t),
                Err(e) => return Step::Close(Vec::new(), format!("handshake failed: {e}")),
            };
            if n == 0 {
                conn.state = ConnState::AwaitHello(transport);
                return Step::Send(Vec::new());
            }
            authorize(conn_id, conn, transport, &payload[..n], handler, out, auth).await
        }
        ConnState::AwaitHello(mut t) => match open(&mut t, bytes) {
            Ok(plain) => authorize(conn_id, conn, t, &plain, handler, out, auth).await,
            Err(e) => Step::Close(Vec::new(), format!("decrypt failed: {e}")),
        },
        ConnState::Open {
            mut transport,
            bridge,
            device_id,
        } => {
            let plain = match open(&mut transport, bytes) {
                Ok(p) => p,
                Err(e) => {
                    conn.state = ConnState::Open {
                        transport,
                        bridge,
                        device_id,
                    };
                    return Step::Close(Vec::new(), format!("decrypt failed: {e}"));
                }
            };
            let delivered = plain.is_empty() || bridge.to_local.try_send(plain).is_ok();
            conn.state = ConnState::Open {
                transport,
                bridge,
                device_id,
            };
            if delivered {
                Step::Send(Vec::new())
            } else {
                Step::Close(Vec::new(), "the local connection is stuck".to_owned())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_limits() {
        assert_eq!(
            host_url("https://api.x.y", "dev 1/2"),
            "wss://api.x.y/v1/relay/host?deviceId=dev+1%2F2"
        );
        // A full Noise message, base64-encoded in its JSON frame, fits the
        // DO's 1 MiB cap; a full plaintext chunk fits a Noise message.
        let frame =
            json!({"conn": "0".repeat(40), "dataB64": B64.encode(vec![0u8; MAX_NOISE_MESSAGE])});
        assert!(frame.to_string().len() < 1024 * 1024);
        const { assert!(MAX_PLAINTEXT + 16 <= MAX_NOISE_MESSAGE) };
    }

    #[test]
    fn keys_round_trip() {
        let k = generate_keypair();
        assert_eq!(k.public.len(), 32);
        assert_eq!(StaticKey::from_json(&k.to_json()), Some(k.clone()));
        assert!(StaticKey::from_json("{}").is_none());
        assert!(!format!("{k:?}").contains(&B64URL.encode(&k.private)));
    }

    #[test]
    fn remote_clients_cannot_widen_their_access() {
        assert!(remote_allowed("state.get", None));
        assert!(remote_allowed("session.send", Some(&json!({"text": "hi"}))));
        assert!(remote_allowed("account.me", None));
        assert!(remote_allowed("org.members", Some(&json!({"orgId": "o"}))));
        for m in [
            "remote.pairingStart",
            "remote.revoke",
            "account.signOut",
            "account.export",
            "org.invite",
            "linear.connect",
            "github.token",
        ] {
            assert!(!remote_allowed(m, None), "{m}");
        }
        assert!(remote_allowed(
            "settings.update",
            Some(&json!({"theme": "dark"}))
        ));
        assert!(!remote_allowed(
            "settings.update",
            Some(&json!({"theme": "dark", "remoteControlEnabled": false}))
        ));
        assert!(!remote_allowed(
            "settings.update",
            Some(&json!({"remoteKeepAwake": false}))
        ));

        assert_eq!(
            remote_refusal(br#"{"jsonrpc":"2.0","id":1,"method":"state.get"}"#),
            Refused::No
        );
        assert_eq!(remote_refusal(b"not json"), Refused::No);
        assert_eq!(
            remote_refusal(br#"{"jsonrpc":"2.0","method":"account.signOut"}"#),
            Refused::Silently
        );
        let Refused::Answer(frame) =
            remote_refusal(br#"{"jsonrpc":"2.0","id":"7","method":"remote.pairingStart"}"#)
        else {
            panic!("a refused request is answered");
        };
        let v: Value = serde_json::from_slice(&frame).unwrap();
        assert_eq!(v["id"], "7");
        assert_eq!(v["error"]["data"]["kind"], "remoteNotAllowed");
        assert_eq!(v["error"]["data"]["reason"], "INVALID_STATE");
        assert!(frame.ends_with(b"\n"));
    }

    #[test]
    fn hello_shapes() {
        let p: ClientHello =
            serde_json::from_str(r#"{"pair":"ABCDEFGHJK","name":"Phone"}"#).unwrap();
        assert_eq!(
            p,
            ClientHello::Pair {
                pair: "ABCDEFGHJK".into(),
                name: "Phone".into()
            }
        );
        let h: ClientHello = serde_json::from_str(r#"{"hello":"Phone"}"#).unwrap();
        assert_eq!(
            h,
            ClientHello::Hello {
                hello: "Phone".into()
            }
        );
        assert!(serde_json::from_str::<ClientHello>(r#"{"x":1}"#).is_err());
    }

    #[test]
    fn seal_and_open_large_payloads() {
        let a = generate_keypair();
        let b = generate_keypair();
        let mut i = snow::Builder::new(noise_params())
            .local_private_key(&a.private)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut r = responder(&b).unwrap();
        let (mut buf, mut tmp) = (vec![0u8; 4096], vec![0u8; 4096]);
        let n = i.write_message(&[], &mut buf).unwrap();
        r.read_message(&buf[..n], &mut tmp).unwrap();
        let n = r.write_message(&[], &mut buf).unwrap();
        i.read_message(&buf[..n], &mut tmp).unwrap();
        assert_eq!(i.get_remote_static().unwrap(), &b.public[..]);
        let n = i.write_message(br#"{"hello":"x"}"#, &mut buf).unwrap();
        let m = r.read_message(&buf[..n], &mut tmp).unwrap();
        assert_eq!(&tmp[..m], br#"{"hello":"x"}"#);
        assert_eq!(r.get_remote_static().unwrap(), &a.public[..]);
        let mut it = i.into_transport_mode().unwrap();
        let mut rt = r.into_transport_mode().unwrap();
        let big = vec![7u8; 150_000];
        let msgs = seal(&mut rt, &big).unwrap();
        assert_eq!(msgs.len(), 3);
        let mut got = Vec::new();
        for m in msgs {
            assert!(m.len() <= MAX_NOISE_MESSAGE);
            got.extend(open(&mut it, &m).unwrap());
        }
        assert_eq!(got, big);
        // Tampering is detected.
        let mut bad = seal(&mut it, b"hi").unwrap().remove(0);
        bad[0] ^= 1;
        assert!(open(&mut rt, &bad).is_err());
    }
}
