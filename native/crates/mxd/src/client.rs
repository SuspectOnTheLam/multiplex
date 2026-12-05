//! A small async client of the local API (used by the CLI and the tests).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use mx_proto::local::{ClientInfo, ClientKind, HelloParams, HelloResult};
use mx_proto::rpc::FrameDecoder;
use mx_proto::{ErrorObject, Event, Id, Message};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::{Mutex, mpsc, oneshot};

/// Why a call failed.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{}", .0.message)]
    Rpc(ErrorObject),
    #[error("connection: {0}")]
    Io(#[from] std::io::Error),
    #[error("decode: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("timed out")]
    Timeout,
    #[error("connection closed")]
    Closed,
}

impl ClientError {
    pub fn rpc(&self) -> Option<&ErrorObject> {
        match self {
            ClientError::Rpc(e) => Some(e),
            _ => None,
        }
    }

    pub fn reason(&self) -> Option<mx_proto::ErrorReason> {
        self.rpc().and_then(|e| e.reason())
    }
}

type Pending = Arc<std::sync::Mutex<HashMap<i64, oneshot::Sender<Result<Value, ErrorObject>>>>>;

/// A connection to multiplexd.
pub struct Client {
    writer: Mutex<OwnedWriteHalf>,
    pending: Pending,
    next_id: AtomicI64,
    events: Mutex<mpsc::UnboundedReceiver<Event>>,
    pub timeout: Duration,
}

impl Client {
    /// Connects (without `hello`).
    pub async fn connect(socket: &Path) -> std::io::Result<Client> {
        let stream = UnixStream::connect(socket).await?;
        let (mut rd, wr) = stream.into_split();
        let pending: Pending = Arc::default();
        let (etx, erx) = mpsc::unbounded_channel();
        let p = pending.clone();
        tokio::spawn(async move {
            let mut dec = FrameDecoder::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                while let Some(line) = dec.next_line() {
                    let Ok(line) = line else { continue };
                    match mx_proto::decode_frame(&line) {
                        Ok(Message::Response(r)) => {
                            if let Some(Id::Number(n)) = r.id
                                && let Some(tx) =
                                    p.lock().unwrap_or_else(|e| e.into_inner()).remove(&n)
                            {
                                let _ = tx.send(r.outcome);
                            }
                        }
                        Ok(Message::Notification(n)) if n.method == "event" => {
                            if let Ok(ev) = n.parse_params::<Event>() {
                                let _ = etx.send(ev);
                            }
                        }
                        _ => {}
                    }
                }
                match rd.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => dec.push(&buf[..n]),
                }
            }
            p.lock().unwrap_or_else(|e| e.into_inner()).clear();
        });
        Ok(Client {
            writer: Mutex::new(wr),
            pending,
            next_id: AtomicI64::new(0),
            events: Mutex::new(erx),
            timeout: Duration::from_secs(60),
        })
    }

    /// Connects and says hello.
    pub async fn connect_hello(
        socket: &Path,
        kind: ClientKind,
        name: &str,
    ) -> Result<(Client, HelloResult), ClientError> {
        let c = Client::connect(socket).await?;
        let hello = c.hello(kind, name).await?;
        Ok((c, hello))
    }

    pub async fn hello(&self, kind: ClientKind, name: &str) -> Result<HelloResult, ClientError> {
        self.call(
            "hello",
            &HelloParams {
                protocol: mx_proto::PROTOCOL_LOCAL.to_owned(),
                client: ClientInfo {
                    kind,
                    version: crate::VERSION.to_owned(),
                    name: name.to_owned(),
                },
            },
        )
        .await
    }

    /// Calls a method and decodes its result.
    pub async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, ClientError> {
        let v = self
            .call_value(method, serde_json::to_value(params)?)
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn call_value(&self, method: &str, params: Value) -> Result<Value, ClientError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let frame = mx_proto::encode_request(&Id::Number(id), method, &params)?;
        self.writer.lock().await.write_all(&frame).await?;
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(ClientError::Rpc(e)),
            Ok(Err(_)) => Err(ClientError::Closed),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                Err(ClientError::Timeout)
            }
        }
    }

    /// The next `event` notification, or `None` after `wait`.
    pub async fn next_event(&self, wait: Duration) -> Option<Event> {
        let mut rx = self.events.lock().await;
        tokio::time::timeout(wait, rx.recv()).await.ok().flatten()
    }

    /// Drops events received so far.
    pub async fn drain_events(&self) -> Vec<Event> {
        let mut rx = self.events.lock().await;
        let mut out = Vec::new();
        while let Ok(e) = rx.try_recv() {
            out.push(e);
        }
        out
    }
}
