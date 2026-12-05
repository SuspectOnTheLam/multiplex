//! The reference remote-control client (§5.9 "Relay E2E"): what a phone
//! does, in Rust. `multiplex remote pair|call` and the tests use it.
//!
//! 1. Connect `GET /v1/relay/connect?host=<deviceId>` with the client's own
//!    access token (a device session of the same user); wait for `open`.
//! 2. Noise XX as initiator with the client's static key. The host's static
//!    key must equal the `pk` of the pairing link.
//! 3. The last handshake message carries `{"pair":code,"name"}` (first time)
//!    or `{"hello":name}`; the host answers a [`HostWelcome`].
//! 4. Then local-API JSON-RPC lines (`hello` first, which [`RemoteSession`]
//!    sends itself).

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use futures_util::{SinkExt, StreamExt};
use mx_proto::local::{ClientInfo, ClientKind, HelloParams};
use mx_proto::{ErrorObject, Id, Message};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::relay::{
    self, ClientHello, HostWelcome, MAX_NOISE_MESSAGE, StaticKey, noise_params, seal,
};

/// A parsed `multiplex://pair?host=&pid=&code=&pk=` link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingLink {
    /// The host Mac's device id.
    pub host: String,
    pub pairing_id: String,
    pub code: String,
    /// The host's static public key.
    pub host_key: Vec<u8>,
}

impl PairingLink {
    pub fn parse(link: &str) -> Result<PairingLink, String> {
        let url = url::Url::parse(link.trim()).map_err(|e| format!("not a pairing link: {e}"))?;
        let path = format!("{}{}", url.host_str().unwrap_or(""), url.path());
        if url.scheme() != "multiplex" || path.trim_matches('/') != "pair" {
            return Err("not a multiplex://pair link".to_owned());
        }
        let q = |k: &str| {
            url.query_pairs()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.into_owned())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("the pairing link has no {k}"))
        };
        let host_key = B64URL
            .decode(q("pk")?)
            .map_err(|_| "the pairing link's key is not base64url".to_owned())?;
        if host_key.len() != 32 {
            return Err("the pairing link's key has the wrong length".to_owned());
        }
        Ok(PairingLink {
            host: q("host")?,
            pairing_id: q("pid")?,
            code: q("code")?,
            host_key,
        })
    }

    pub fn to_url(&self) -> String {
        pairing_url(&self.host, &self.pairing_id, &self.code, &self.host_key)
    }
}

/// `multiplex://pair?host=…&pid=…&code=…&pk=…`.
pub fn pairing_url(host: &str, pairing_id: &str, code: &str, host_key: &[u8]) -> String {
    let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    format!(
        "multiplex://pair?host={}&pid={}&code={}&pk={}",
        enc(host),
        enc(pairing_id),
        enc(code),
        B64URL.encode(host_key)
    )
}

/// A Mac this client paired with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedHost {
    /// The host's device id.
    pub host: String,
    /// Its static public key (base64url).
    pub host_key: String,
    /// The cloud API it was paired through.
    pub api_url: String,
    /// This client's id on the host (`PairedDevice.id`).
    pub device_id: String,
}

/// The client's identity file (0600 JSON): its static keypair, its name and
/// the hosts it paired with.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientIdentity {
    pub name: String,
    private_key: String,
    public_key: String,
    #[serde(default)]
    pub hosts: Vec<PairedHost>,
}

impl ClientIdentity {
    pub fn generate(name: &str) -> ClientIdentity {
        let k = relay::generate_keypair();
        ClientIdentity {
            name: name.to_owned(),
            private_key: B64.encode(&k.private),
            public_key: B64.encode(&k.public),
            hosts: Vec::new(),
        }
    }

    pub fn key(&self) -> Result<StaticKey, String> {
        let private = B64
            .decode(&self.private_key)
            .map_err(|_| "bad identity key")?;
        let public = B64
            .decode(&self.public_key)
            .map_err(|_| "bad identity key")?;
        Ok(StaticKey { private, public })
    }

    /// Loads `path`, or creates (and saves) a new identity named `name`.
    pub fn load_or_create(path: &Path, name: &str) -> Result<ClientIdentity, String> {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b)
                .map_err(|e| format!("{} is not a client identity: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let id = ClientIdentity::generate(name);
                id.save(path)?;
                Ok(id)
            }
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("tmp");
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(&serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    /// Records (or replaces) a paired host.
    pub fn remember(&mut self, host: PairedHost) {
        self.hosts.retain(|h| h.host != host.host);
        self.hosts.push(host);
    }
}

/// The default identity file: `<data dir>/remote-client.json`.
pub fn default_identity_path(data_dir: &Path) -> PathBuf {
    data_dir.join("remote-client.json")
}

/// Why a remote call failed.
#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    /// The host answered the JSON-RPC call with an error.
    #[error("{}", .0.message)]
    Rpc(ErrorObject),
    /// The host refused the connection (`HostWelcome.error`).
    #[error("{message}")]
    Refused { error: String, message: String },
    /// The relay is unreachable or refused the socket (HTTP status, if any).
    #[error("{message}")]
    Relay {
        status: Option<u16>,
        message: String,
    },
    /// The host's key is not the one in the pairing link.
    #[error("the Mac's key does not match the pairing link")]
    KeyMismatch,
    #[error("{0}")]
    Protocol(String),
    #[error("the connection closed")]
    Closed,
    #[error("timed out")]
    Timeout,
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// An end-to-end encrypted local-API connection to a Mac through the relay.
pub struct RemoteSession {
    ws: Ws,
    transport: snow::TransportState,
    /// Decrypted bytes not yet split into lines.
    buf: Vec<u8>,
    next_id: i64,
    pub welcome: HostWelcome,
    pub timeout: Duration,
}

impl RemoteSession {
    /// Connects to `host` through the relay at `api_base`, runs the
    /// handshake (checking the host key), says `hello` (pairing or
    /// returning device), and then the local-API `hello`.
    pub async fn connect(
        api_base: &str,
        token: &str,
        host: &str,
        host_key: &[u8],
        me: &StaticKey,
        hello: ClientHello,
    ) -> Result<RemoteSession, RemoteError> {
        let mut url = super::ws_url(api_base, "/v1/relay/connect?host=");
        url.push_str(&url::form_urlencoded::byte_serialize(host.as_bytes()).collect::<String>());
        let mut req = url
            .into_client_request()
            .map_err(|e| RemoteError::Protocol(e.to_string()))?;
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|_| RemoteError::Protocol("bad token".to_owned()))?,
        );
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(req),
        )
        .await
        .map_err(|_| RemoteError::Timeout)?
        .map_err(|e| match e {
            tungstenite::Error::Http(resp) => RemoteError::Relay {
                status: Some(resp.status().as_u16()),
                message: format!("the relay refused the connection (HTTP {})", resp.status()),
            },
            e => RemoteError::Relay {
                status: None,
                message: e.to_string(),
            },
        })?;
        let mut ws = ws;
        // The DO says `open` first.
        loop {
            let v = next_json(&mut ws).await?;
            match v.get("type").and_then(Value::as_str) {
                Some("open") => break,
                Some("error") => return Err(RemoteError::Protocol(v.to_string())),
                _ => continue,
            }
        }
        let mut hs = snow::Builder::new(noise_params())
            .local_private_key(&me.private)
            .and_then(|b| b.build_initiator())
            .map_err(|e| RemoteError::Protocol(e.to_string()))?;
        let mut msg = vec![0u8; MAX_NOISE_MESSAGE];
        let mut payload = vec![0u8; MAX_NOISE_MESSAGE];
        let n = hs
            .write_message(&[], &mut msg)
            .map_err(|e| RemoteError::Protocol(e.to_string()))?;
        send_data(&mut ws, &msg[..n]).await?;
        let reply = next_data(&mut ws).await?;
        hs.read_message(&reply, &mut payload)
            .map_err(|e| RemoteError::Protocol(format!("bad handshake from the Mac: {e}")))?;
        if hs.get_remote_static() != Some(host_key) {
            let _ = ws.close(None).await;
            return Err(RemoteError::KeyMismatch);
        }
        let hello_bytes =
            serde_json::to_vec(&hello).map_err(|e| RemoteError::Protocol(e.to_string()))?;
        let n = hs
            .write_message(&hello_bytes, &mut msg)
            .map_err(|e| RemoteError::Protocol(e.to_string()))?;
        send_data(&mut ws, &msg[..n]).await?;
        let mut transport = hs
            .into_transport_mode()
            .map_err(|e| RemoteError::Protocol(e.to_string()))?;
        let first = next_data(&mut ws).await?;
        let plain = relay::open(&mut transport, &first)
            .map_err(|e| RemoteError::Protocol(format!("decrypt failed: {e}")))?;
        let welcome: HostWelcome = serde_json::from_slice(&plain)
            .map_err(|e| RemoteError::Protocol(format!("unexpected welcome: {e}")))?;
        if !welcome.ok {
            let _ = ws.close(None).await;
            return Err(RemoteError::Refused {
                error: welcome.error.unwrap_or_default(),
                message: welcome
                    .message
                    .unwrap_or_else(|| "the Mac refused the connection".to_owned()),
            });
        }
        let mut s = RemoteSession {
            ws,
            transport,
            buf: Vec::new(),
            next_id: 0,
            welcome,
            timeout: Duration::from_secs(60),
        };
        s.call(
            "hello",
            serde_json::to_value(HelloParams {
                protocol: mx_proto::PROTOCOL_LOCAL.to_owned(),
                client: ClientInfo {
                    kind: ClientKind::Relay,
                    version: crate::VERSION.to_owned(),
                    name: hello_name(&hello),
                },
            })
            .map_err(|e| RemoteError::Protocol(e.to_string()))?,
        )
        .await?;
        Ok(s)
    }

    /// Calls a local-API method on the Mac.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, RemoteError> {
        self.next_id += 1;
        let id = self.next_id;
        let frame = mx_proto::encode_request(&Id::Number(id), method, &params)
            .map_err(|e| RemoteError::Protocol(e.to_string()))?;
        for m in
            seal(&mut self.transport, &frame).map_err(|e| RemoteError::Protocol(e.to_string()))?
        {
            send_data(&mut self.ws, &m).await?;
        }
        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            while let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                if let Ok(Message::Response(r)) = mx_proto::decode_frame(&line[..line.len() - 1])
                    && r.id == Some(Id::Number(id))
                {
                    return r.outcome.map_err(RemoteError::Rpc);
                }
            }
            let data = tokio::time::timeout_at(deadline, next_data(&mut self.ws))
                .await
                .map_err(|_| RemoteError::Timeout)??;
            let plain = relay::open(&mut self.transport, &data)
                .map_err(|e| RemoteError::Protocol(format!("decrypt failed: {e}")))?;
            self.buf.extend(plain);
        }
    }

    pub async fn close(mut self) {
        let _ = self
            .ws
            .send(tungstenite::Message::Text(
                json!({"type": "close"}).to_string().into(),
            ))
            .await;
        let _ = self.ws.close(None).await;
    }
}

fn hello_name(h: &ClientHello) -> String {
    match h {
        ClientHello::Pair { name, .. } => name.clone(),
        ClientHello::Hello { hello } => hello.clone(),
    }
}

async fn send_data(ws: &mut Ws, bytes: &[u8]) -> Result<(), RemoteError> {
    ws.send(tungstenite::Message::Text(
        json!({"dataB64": B64.encode(bytes)}).to_string().into(),
    ))
    .await
    .map_err(|_| RemoteError::Closed)
}

async fn next_json(ws: &mut Ws) -> Result<Value, RemoteError> {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(60), ws.next())
            .await
            .map_err(|_| RemoteError::Timeout)?;
        match msg {
            Some(Ok(tungstenite::Message::Text(t))) => {
                return serde_json::from_str(t.as_str())
                    .map_err(|e| RemoteError::Protocol(e.to_string()));
            }
            Some(Ok(tungstenite::Message::Close(_))) | None | Some(Err(_)) => {
                return Err(RemoteError::Closed);
            }
            Some(Ok(_)) => continue,
        }
    }
}

/// The next data frame's bytes (skips pongs and the like).
async fn next_data(ws: &mut Ws) -> Result<Vec<u8>, RemoteError> {
    loop {
        let v = next_json(ws).await?;
        if let Some(d) = v.get("dataB64").and_then(Value::as_str) {
            return B64
                .decode(d)
                .map_err(|e| RemoteError::Protocol(e.to_string()));
        }
        if v.get("type").and_then(Value::as_str) == Some("error") {
            return Err(RemoteError::Protocol(v.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_links() {
        let key = [9u8; 32];
        let url = pairing_url("dev 1", "p1", "ABCDE23456", &key);
        assert!(url.starts_with("multiplex://pair?host=dev+1&pid=p1&code=ABCDE23456&pk="));
        let l = PairingLink::parse(&url).unwrap();
        assert_eq!(l.host, "dev 1");
        assert_eq!(l.host_key, key);
        assert_eq!(PairingLink::parse(&l.to_url()).unwrap(), l);
        assert!(PairingLink::parse("multiplex://workspace/x").is_err());
        assert!(PairingLink::parse("multiplex://pair?host=a&pid=b&code=c&pk=AAAA").is_err());
        assert!(PairingLink::parse("https://pair?host=a").is_err());
    }

    #[test]
    fn identity_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("id.json");
        let mut a = ClientIdentity::load_or_create(&p, "Phone").unwrap();
        let b = ClientIdentity::load_or_create(&p, "Other").unwrap();
        assert_eq!(a.key().unwrap(), b.key().unwrap());
        assert_eq!(b.name, "Phone");
        a.remember(PairedHost {
            host: "h".into(),
            host_key: "k".into(),
            api_url: "u".into(),
            device_id: "d".into(),
        });
        a.save(&p).unwrap();
        assert_eq!(
            ClientIdentity::load_or_create(&p, "x").unwrap().hosts.len(),
            1
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
