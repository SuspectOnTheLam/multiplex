//! Connected clients and their subscriptions (§2.5 subscribe, §2.6 events).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use mx_proto::local::ClientInfo;
use mx_proto::{Event, EventBody, Topic};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Outgoing frames of one client (already newline-terminated JSON).
pub type FrameTx = mpsc::UnboundedSender<Arc<[u8]>>;

/// One connected client.
pub struct Client {
    pub id: u64,
    tx: FrameTx,
    info: Mutex<Option<ClientInfo>>,
    topics: Mutex<HashSet<Topic>>,
    /// PTY forwarders (pty id → task), one per subscribed `pty:<id>`.
    pty_forwarders: Mutex<HashMap<String, JoinHandle<()>>>,
}

impl Client {
    pub fn info(&self) -> Option<ClientInfo> {
        self.info.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_info(&self, info: ClientInfo) {
        *self.info.lock().unwrap_or_else(|e| e.into_inner()) = Some(info);
    }

    /// Sends a raw frame. Returns false when the connection is gone.
    pub fn send(&self, frame: Arc<[u8]>) -> bool {
        self.tx.send(frame).is_ok()
    }

    pub fn is_subscribed(&self, topic: &Topic) -> bool {
        self.topics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(topic)
    }

    pub fn subscribe(&self, topics: &[Topic]) {
        let mut t = self.topics.lock().unwrap_or_else(|e| e.into_inner());
        t.extend(topics.iter().cloned());
    }

    pub fn unsubscribe(&self, topics: &[Topic]) {
        let mut t = self.topics.lock().unwrap_or_else(|e| e.into_inner());
        for topic in topics {
            t.remove(topic);
        }
    }

    pub fn topics(&self) -> Vec<Topic> {
        self.topics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// Replaces the PTY forwarder for `pty_id` (aborting any previous one).
    pub fn set_pty_forwarder(&self, pty_id: &str, task: JoinHandle<()>) {
        let old = self
            .pty_forwarders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(pty_id.to_owned(), task);
        if let Some(old) = old {
            old.abort();
        }
    }

    pub fn has_pty_forwarder(&self, pty_id: &str) -> bool {
        self.pty_forwarders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(pty_id)
            .is_some_and(|t| !t.is_finished())
    }

    pub fn drop_pty_forwarder(&self, pty_id: &str) {
        if let Some(t) = self
            .pty_forwarders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(pty_id)
        {
            t.abort();
        }
    }

    fn drop_all_forwarders(&self) {
        for (_, t) in self
            .pty_forwarders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
        {
            t.abort();
        }
    }

    /// Sends one `event` notification to this client.
    pub fn send_event(&self, topic: Topic, body: EventBody) -> bool {
        match encode_event(topic, body) {
            Some(frame) => self.send(frame),
            None => false,
        }
    }
}

fn encode_event(topic: Topic, body: EventBody) -> Option<Arc<[u8]>> {
    let event = Event::new(topic, body);
    match mx_proto::rpc::encode_typed_notification::<mx_proto::local::methods::EventNotification>(
        &event,
    ) {
        Ok(bytes) => Some(Arc::from(bytes)),
        Err(e) => {
            tracing::error!("could not encode event: {e}");
            None
        }
    }
}

/// Every connected client.
#[derive(Default)]
pub struct Hub {
    clients: Mutex<HashMap<u64, Arc<Client>>>,
    next_id: AtomicU64,
}

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a connection's outgoing channel.
    pub fn register(&self, tx: FrameTx) -> Arc<Client> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let client = Arc::new(Client {
            id,
            tx,
            info: Mutex::new(None),
            topics: Mutex::new(HashSet::new()),
            pty_forwarders: Mutex::new(HashMap::new()),
        });
        self.clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, client.clone());
        client
    }

    pub fn unregister(&self, id: u64) {
        let c = self
            .clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        if let Some(c) = c {
            c.drop_all_forwarders();
        }
    }

    /// Whether a client of `kind` is connected (said so in `hello`).
    pub fn has_client_kind(&self, kind: mx_proto::local::ClientKind) -> bool {
        self.clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|c| c.info().is_some_and(|i| i.kind == kind))
    }

    pub fn client_count(&self) -> usize {
        self.clients.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn subscribers(&self, topic: &Topic) -> Vec<Arc<Client>> {
        self.clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|c| c.is_subscribed(topic))
            .cloned()
            .collect()
    }

    /// Whether any client subscribes to `topic`.
    pub fn has_subscribers(&self, topic: &Topic) -> bool {
        !self.subscribers(topic).is_empty()
    }

    /// Whether any client of one of `kinds` (its hello's `ClientInfo.kind`)
    /// subscribes to `topic`. (M4 panel: app-only checks.)
    pub fn has_subscribers_of_kind(
        &self,
        topic: &Topic,
        kinds: &[mx_proto::local::ClientKind],
    ) -> bool {
        self.subscribers(topic)
            .iter()
            .any(|c| c.info().is_some_and(|i| kinds.contains(&i.kind)))
    }

    /// Publishes an event to every subscriber of `topic`.
    pub fn publish(&self, topic: Topic, body: EventBody) {
        let subs = self.subscribers(&topic);
        if subs.is_empty() {
            return;
        }
        if let Some(frame) = encode_event(topic, body) {
            for c in subs {
                c.send(frame.clone());
            }
        }
    }
}
