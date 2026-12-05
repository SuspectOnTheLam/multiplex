//! Remote-control pairing (protocols §5.4.7, §5.9 "Relay E2E"): one-time
//! QR codes, the paired-devices list, revoke, and the [`RelayAuth`] the
//! relay host asks about every client.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use mx_proto::m3::cloud::{
    PairedDevice, PairingState, RemoteDevicesResult, RemotePairingStartResult,
};
use mx_proto::{ErrorReason, EventBody, Topic};
use mx_store::m3::paired_devices;
use rand::Rng;

use crate::cloud::relay::{BoxFuture, ClientHello, Refusal, RelayAuth};
use crate::cloud::relay_client::pairing_url;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// A pairing code is valid this long.
pub const PAIRING_TTL: Duration = Duration::from_secs(10 * 60);
/// Pending pairings kept at once (older ones are cancelled).
const MAX_PENDING: usize = 4;
/// Wrong codes tolerated before every pending pairing is cancelled.
const MAX_BAD_CODES: u32 = 5;
/// RFC 4648 base32 alphabet (no 0/1/8/9 to misread).
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
pub const CODE_LEN: usize = 10;
/// Device names are cut to this many characters.
const MAX_NAME: usize = 64;

struct Pending {
    code: String,
    expires: Instant,
}

/// Pairings waiting for a client.
#[derive(Default)]
pub struct Pairings {
    pending: Mutex<HashMap<String, Pending>>,
    bad_codes: Mutex<u32>,
}

/// A one-time code: 10 base32 characters (50 bits).
pub fn new_code() -> String {
    let mut rng = rand::thread_rng();
    (0..CODE_LEN)
        .map(|_| BASE32[rng.gen_range(0..32)] as char)
        .collect()
}

/// Constant-time string equality.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A PNG of `text` as a QR code.
pub fn qr_png(text: &str) -> ApiResult<Vec<u8>> {
    let code = qrcode::QrCode::new(text.as_bytes())
        .map_err(|e| ApiError::internal(format!("QR code: {e}")))?;
    let img = code
        .render::<image::Luma<u8>>()
        .min_dimensions(320, 320)
        .quiet_zone(true)
        .build();
    let mut png = Vec::new();
    image::DynamicImage::ImageLuma8(img)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| ApiError::internal(format!("QR code: {e}")))?;
    Ok(png)
}

/// A device name as stored: trimmed, no control characters, ≤ 64 chars.
pub fn clean_name(name: &str) -> String {
    let n: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    let n = n.trim();
    if n.is_empty() {
        "Remote device".to_owned()
    } else {
        n.to_owned()
    }
}

fn emit(d: &Daemon, pairing_id: &str, state: PairingState, device: Option<PairedDevice>) {
    d.hub.publish(
        Topic::Remote,
        EventBody::Pairing {
            pairing_id: pairing_id.to_owned(),
            state,
            device,
        },
    );
}

/// `remote.pairingStart`.
pub async fn start(d: &Arc<Daemon>) -> ApiResult<RemotePairingStartResult> {
    if !d.cloud.is_signed_in() {
        return Err(ApiError::unauthenticated(
            "sign in to Multiplex to pair a device",
        ));
    }
    let settings = d.settings().await?;
    if !settings.remote_control_enabled {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "disabled",
            "turn on remote control first",
        ));
    }
    let host = d.cloud.device_id().ok_or_else(|| {
        ApiError::kinded(
            ErrorReason::InvalidState,
            "noDevice",
            "this Mac has no cloud device id yet; try again in a moment",
        )
    })?;
    let key = d.cloud.relay_static_key()?;
    let pairing_id = crate::new_id();
    let code = new_code();
    let expires_at = crate::now_ms() + PAIRING_TTL.as_millis() as i64;
    let url = pairing_url(&host, &pairing_id, &code, &key.public);
    let png = qr_png(&url)?;
    let dropped: Vec<String> = {
        let mut p =
            d.m3.cloud
                .pairings
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        p.retain(|_, v| v.expires > Instant::now());
        let mut dropped = Vec::new();
        while p.len() >= MAX_PENDING {
            let oldest = p
                .iter()
                .min_by_key(|(_, v)| v.expires)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    p.remove(&k);
                    dropped.push(k);
                }
                None => break,
            }
        }
        p.insert(
            pairing_id.clone(),
            Pending {
                code,
                expires: Instant::now() + PAIRING_TTL,
            },
        );
        dropped
    };
    for id in dropped {
        emit(d, &id, PairingState::Cancelled, None);
    }
    // Tell clients when it lapses.
    let weak = Arc::downgrade(d);
    let pid = pairing_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(PAIRING_TTL).await;
        let Some(d) = weak.upgrade() else { return };
        let lapsed =
            d.m3.cloud
                .pairings
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&pid)
                .is_some();
        if lapsed {
            emit(&d, &pid, PairingState::Expired, None);
        }
    });
    Ok(RemotePairingStartResult {
        pairing_id,
        url,
        qr_png_b64: B64.encode(png),
        expires_at,
    })
}

/// `remote.pairingCancel`.
pub fn cancel(d: &Daemon, pairing_id: &str) -> ApiResult<()> {
    let removed =
        d.m3.cloud
            .pairings
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(pairing_id)
            .is_some();
    if !removed {
        return Err(ApiError::not_found(format!(
            "no pending pairing {pairing_id}"
        )));
    }
    emit(d, pairing_id, PairingState::Cancelled, None);
    Ok(())
}

/// `remote.devices`.
pub async fn devices(d: &Daemon) -> ApiResult<RemoteDevicesResult> {
    let rows = d
        .store
        .read_async(|r| paired_devices::list_active(r))
        .await?;
    Ok(RemoteDevicesResult {
        devices: rows.into_iter().map(|r| r.device).collect(),
    })
}

/// `remote.revoke`: the device can't connect again, and its live
/// connections close.
pub async fn revoke(d: &Daemon, id: &str) -> ApiResult<()> {
    let id = id.to_owned();
    d.store
        .write_async(move |w| paired_devices::revoke(w, &id))
        .await?;
    d.cloud.relay_devices_changed();
    Ok(())
}

/// The relay's authorizer, backed by the pending pairings and
/// `paired_devices`.
pub struct DaemonRelayAuth {
    d: Weak<Daemon>,
    /// Open relay connections per paired device: a device's disconnect is
    /// stamped only when its last connection closes.
    live: Arc<Mutex<HashMap<String, usize>>>,
}

impl DaemonRelayAuth {
    pub fn new(d: &Arc<Daemon>) -> Self {
        DaemonRelayAuth {
            d: Arc::downgrade(d),
            live: Arc::default(),
        }
    }
}

/// Counts a connection of `id` in; true when it is the device's first.
fn connection_opened(live: &Mutex<HashMap<String, usize>>, id: &str) -> bool {
    let mut l = live.lock().unwrap_or_else(|e| e.into_inner());
    let n = l.entry(id.to_owned()).or_insert(0);
    *n += 1;
    *n == 1
}

/// Counts a connection of `id` out; true when it was the device's last.
fn connection_closed(live: &Mutex<HashMap<String, usize>>, id: &str) -> bool {
    let mut l = live.lock().unwrap_or_else(|e| e.into_inner());
    match l.get_mut(id) {
        Some(n) if *n > 1 => {
            *n -= 1;
            false
        }
        Some(_) => {
            l.remove(id);
            true
        }
        None => false,
    }
}

/// Clients re-read `remote.devices` (and `remote.workspaces`).
fn devices_changed(d: &Daemon) {
    d.hub.publish(Topic::Remote, EventBody::Changed);
}

/// At daemon start no relay connection is open: fills in the disconnect
/// stamps the last run could not write (quit, crash, update).
pub fn close_stale_connections(d: &Daemon) {
    match d.store.write(paired_devices::close_open) {
        Ok(0) => {}
        Ok(n) => {
            tracing::info!("remote control: closed {n} connection stamp(s) left from the last run")
        }
        Err(e) => tracing::warn!("remote control: could not close stale connections: {e}"),
    }
}

fn refusal(error: &str, message: &str) -> Refusal {
    (error.to_owned(), message.to_owned())
}

/// Pending pairings a code attempt ended, with how (clients showing their
/// QR codes are told).
type Ended = Vec<(String, PairingState)>;

/// Takes the pending pairing whose code is `code` (single use). Also
/// returns the pairings the attempt ended: the matched one when it had
/// lapsed, or every pending one once too many wrong codes came in.
fn take_pairing(p: &Pairings, code: &str) -> (Result<String, Refusal>, Ended) {
    let mut pending = p.pending.lock().unwrap_or_else(|e| e.into_inner());
    // Compare against every pending code, in constant time each.
    let hit = pending
        .iter()
        .filter(|(_, v)| same(&v.code, code))
        .map(|(k, v)| (k.clone(), v.expires))
        .next();
    match hit {
        Some((id, expires)) => {
            pending.remove(&id);
            if expires <= Instant::now() {
                return (
                    Err(refusal(
                        "expired",
                        "this pairing code has expired; show a new QR code on the Mac",
                    )),
                    vec![(id, PairingState::Expired)],
                );
            }
            *p.bad_codes.lock().unwrap_or_else(|e| e.into_inner()) = 0;
            (Ok(id), Vec::new())
        }
        None => {
            let mut bad = p.bad_codes.lock().unwrap_or_else(|e| e.into_inner());
            *bad += 1;
            let mut ended = Vec::new();
            if *bad >= MAX_BAD_CODES {
                // Someone is guessing: no code stays valid.
                ended = pending
                    .drain()
                    .map(|(id, _)| (id, PairingState::Cancelled))
                    .collect();
                ended.sort_by(|a, b| a.0.cmp(&b.0));
                *bad = 0;
            }
            (
                Err(refusal(
                    "badCode",
                    "this pairing code is not valid; show a new QR code on the Mac",
                )),
                ended,
            )
        }
    }
}

impl RelayAuth for DaemonRelayAuth {
    fn authorize(
        &self,
        client_key: Vec<u8>,
        hello: ClientHello,
    ) -> BoxFuture<Result<PairedDevice, Refusal>> {
        let d = self.d.clone();
        let live = self.live.clone();
        Box::pin(async move {
            let d = d
                .upgrade()
                .ok_or_else(|| refusal("unavailable", "the Mac is shutting down"))?;
            if client_key.len() != 32 {
                return Err(refusal("badHello", "bad client key"));
            }
            match hello {
                ClientHello::Pair { pair, name } => {
                    let (taken, ended) = take_pairing(&d.m3.cloud.pairings, pair.trim());
                    for (id, state) in ended {
                        emit(&d, &id, state, None);
                    }
                    let pairing_id = taken?;
                    let name = clean_name(&name);
                    let row = d
                        .store
                        .write_async(move |w| {
                            let row = paired_devices::pair(w, &name, &client_key)?;
                            paired_devices::mark(w, &row.device.id, true)?;
                            paired_devices::find(w, &row.device.id)
                        })
                        .await
                        .map_err(|e| refusal("unavailable", &e.to_string()))?
                        .ok_or_else(|| refusal("unavailable", "the device was not saved"))?;
                    tracing::info!(
                        "remote control: paired {} ({})",
                        row.device.name,
                        row.device.id
                    );
                    emit(
                        &d,
                        &pairing_id,
                        PairingState::Paired,
                        Some(row.device.clone()),
                    );
                    connection_opened(&live, &row.device.id);
                    devices_changed(&d);
                    Ok(row.device)
                }
                ClientHello::Hello { .. } => {
                    let key = client_key.clone();
                    let row = d
                        .store
                        .read_async(move |r| paired_devices::find_by_key(r, &key))
                        .await
                        .map_err(|e| refusal("unavailable", &e.to_string()))?;
                    let Some(row) = row else {
                        return Err(refusal(
                            "unknownDevice",
                            "this device is not paired with the Mac; scan a pairing QR code first",
                        ));
                    };
                    if row.revoked_at.is_some() {
                        return Err(refusal(
                            "revoked",
                            "this device's access was revoked on the Mac",
                        ));
                    }
                    let id = row.device.id.clone();
                    let device = d
                        .store
                        .write_async(move |w| {
                            paired_devices::mark(w, &id, true)?;
                            paired_devices::find(w, &id)
                        })
                        .await
                        .map_err(|e| refusal("unavailable", &e.to_string()))?
                        .map(|r| r.device)
                        .unwrap_or(row.device);
                    if connection_opened(&live, &device.id) {
                        devices_changed(&d);
                    }
                    Ok(device)
                }
            }
        })
    }

    fn disconnected(&self, device_id: String) -> BoxFuture<()> {
        let d = self.d.clone();
        let last = connection_closed(&self.live, &device_id);
        Box::pin(async move {
            if !last {
                return;
            }
            if let Some(d) = d.upgrade() {
                let _ = d
                    .store
                    .write_async(move |w| paired_devices::mark(w, &device_id, false))
                    .await;
                devices_changed(&d);
            }
        })
    }

    fn revoked(&self, device_ids: Vec<String>) -> BoxFuture<Vec<String>> {
        let d = self.d.clone();
        Box::pin(async move {
            let Some(d) = d.upgrade() else {
                return device_ids;
            };
            d.store
                .read_async(move |r| {
                    let mut out = Vec::new();
                    for id in device_ids {
                        match paired_devices::find(r, &id)? {
                            Some(row) if row.revoked_at.is_none() => {}
                            _ => out.push(id),
                        }
                    }
                    Ok(out)
                })
                .await
                .unwrap_or_default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        let c = new_code();
        assert_eq!(c.len(), CODE_LEN);
        assert!(c.bytes().all(|b| BASE32.contains(&b)));
        assert_ne!(new_code(), c);
        assert!(same("ABC", "ABC") && !same("ABC", "ABD") && !same("AB", "ABC"));
    }

    #[test]
    fn single_use_and_guessing() {
        let p = Pairings::default();
        let add = |id: &str, code: &str, ttl: Duration| {
            p.pending.lock().unwrap().insert(
                id.into(),
                Pending {
                    code: code.into(),
                    expires: Instant::now() + ttl,
                },
            );
        };
        let take = |code: &str| take_pairing(&p, code);
        add("p1", "AAAAAAAAAA", PAIRING_TTL);
        assert_eq!(take("AAAAAAAAAA"), (Ok("p1".to_owned()), Vec::new()));
        assert_eq!(take("AAAAAAAAAA").0.unwrap_err().0, "badCode");
        add("p2", "BBBBBBBBBB", Duration::ZERO);
        let (r, ended) = take("BBBBBBBBBB");
        assert_eq!(r.unwrap_err().0, "expired");
        assert_eq!(ended, vec![("p2".to_owned(), PairingState::Expired)]);
        add("p3", "CCCCCCCCCC", PAIRING_TTL);
        add("p4", "DDDDDDDDDD", PAIRING_TTL);
        // The wrong guess above counted; three more stay below the limit.
        for _ in 0..MAX_BAD_CODES - 2 {
            let (r, ended) = take("ZZZZZZZZZZ");
            assert!(r.is_err() && ended.is_empty());
        }
        // The last allowed guess cancels every pending code, and says so.
        let (r, ended) = take("ZZZZZZZZZZ");
        assert_eq!(r.unwrap_err().0, "badCode");
        assert_eq!(
            ended,
            vec![
                ("p3".to_owned(), PairingState::Cancelled),
                ("p4".to_owned(), PairingState::Cancelled)
            ]
        );
        assert_eq!(
            take("CCCCCCCCCC").0.unwrap_err().0,
            "badCode",
            "guessing cancels every pending code"
        );
    }

    #[test]
    fn connection_counting() {
        let live = Mutex::new(HashMap::new());
        assert!(connection_opened(&live, "a"));
        assert!(!connection_opened(&live, "a"), "a second connection");
        assert!(!connection_closed(&live, "a"), "one is still open");
        assert!(connection_closed(&live, "a"), "the last one closed");
        assert!(!connection_closed(&live, "a"), "nothing open");
        assert!(live.lock().unwrap().is_empty());
    }

    #[test]
    fn qr_and_names() {
        let png = qr_png("multiplex://pair?host=h&pid=p&code=ABCDEFGHJK&pk=x").unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(clean_name("  Wilson's\u{7} iPhone "), "Wilson's iPhone");
        assert_eq!(clean_name("\n"), "Remote device");
        assert_eq!(clean_name(&"x".repeat(100)).len(), MAX_NAME);
    }
}
