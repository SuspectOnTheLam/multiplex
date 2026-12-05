//! `paired_devices`: remote-control clients paired with this Mac (M3, owner:
//! cloud).

use mx_proto::m3::cloud::PairedDevice;
use rusqlite::{OptionalExtension, Row, params};

use crate::error::{Result, map_unique};
use crate::tx::{Queries, WriteTx};

/// A paired device with its static public key.
#[derive(Debug, Clone, PartialEq)]
pub struct PairedDeviceRow {
    pub device: PairedDevice,
    /// The client's Noise static public key.
    pub public_key: Vec<u8>,
    pub revoked_at: Option<i64>,
}

const COLS: &str =
    "id, name, created_at, last_connected_at, last_disconnected_at, public_key, revoked_at";

fn row(r: &Row<'_>) -> rusqlite::Result<PairedDeviceRow> {
    Ok(PairedDeviceRow {
        device: PairedDevice {
            id: r.get(0)?,
            name: r.get(1)?,
            created_at: r.get(2)?,
            last_connected_at: r.get(3)?,
            last_disconnected_at: r.get(4)?,
        },
        public_key: r.get(5)?,
        revoked_at: r.get(6)?,
    })
}

/// Every device that is not revoked, newest first.
pub fn list_active(q: &impl Queries) -> Result<Vec<PairedDeviceRow>> {
    let mut stmt = q.conn().prepare_cached(&format!(
        "SELECT {COLS} FROM paired_devices WHERE revoked_at IS NULL ORDER BY created_at DESC, id"
    ))?;
    Ok(stmt
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn find(q: &impl Queries, id: &str) -> Result<Option<PairedDeviceRow>> {
    Ok(q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM paired_devices WHERE id = ?1"),
            [id],
            row,
        )
        .optional()?)
}

pub fn find_by_key(q: &impl Queries, public_key: &[u8]) -> Result<Option<PairedDeviceRow>> {
    Ok(q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM paired_devices WHERE public_key = ?1"),
            [public_key],
            row,
        )
        .optional()?)
}

/// Records a newly paired device. A known key is a `Conflict`.
pub fn insert(w: &mut WriteTx<'_>, name: &str, public_key: &[u8]) -> Result<PairedDeviceRow> {
    let id = crate::new_id();
    let now = w.now();
    w.tx.execute(
        "INSERT INTO paired_devices (id, name, public_key, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![id, name, public_key, now],
    )
    .map_err(|e| map_unique(e, || "this device is already paired".to_owned()))?;
    find(w, &id)?.ok_or_else(|| super::not_found("paired device", &id))
}

/// Stamps a connect (`true`) or disconnect (`false`).
pub fn mark(w: &mut WriteTx<'_>, id: &str, connected: bool) -> Result<()> {
    let now = w.now();
    let sql = if connected {
        "UPDATE paired_devices SET last_connected_at = ?2 WHERE id = ?1"
    } else {
        "UPDATE paired_devices SET last_disconnected_at = ?2 WHERE id = ?1"
    };
    w.tx.execute(sql, params![id, now])?;
    Ok(())
}

/// Stamps a disconnect on every device whose last connect has none after
/// it. At daemon start no relay connection is open, so a stamp missing
/// from the last run (quit, crash, update) is filled in. Returns how many
/// rows changed.
pub fn close_open(w: &mut WriteTx<'_>) -> Result<usize> {
    let now = w.now();
    Ok(w.tx.execute(
        "UPDATE paired_devices SET last_disconnected_at = ?1
           WHERE last_connected_at IS NOT NULL
             AND (last_disconnected_at IS NULL OR last_connected_at > last_disconnected_at)",
        params![now],
    )?)
}

pub fn revoke(w: &mut WriteTx<'_>, id: &str) -> Result<()> {
    let now = w.now();
    let n = w.tx.execute(
        "UPDATE paired_devices SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
        params![id, now],
    )?;
    if n == 0 {
        return Err(super::not_found("paired device", id));
    }
    Ok(())
}

/// Pairs `public_key` as `name`: a new row, or (for a key paired before and
/// revoked since) the old row restored under the new name. Pairing needs a
/// fresh one-time code, so a revoked device can only come back that way.
pub fn pair(w: &mut WriteTx<'_>, name: &str, public_key: &[u8]) -> Result<PairedDeviceRow> {
    match find_by_key(w, public_key)? {
        None => insert(w, name, public_key),
        Some(existing) => {
            let now = w.now();
            w.tx.execute(
                "UPDATE paired_devices SET name = ?2, revoked_at = NULL, created_at = ?3,
                   last_connected_at = NULL, last_disconnected_at = NULL WHERE id = ?1",
                params![existing.device.id, name, now],
            )?;
            find(w, &existing.device.id)?
                .ok_or_else(|| super::not_found("paired device", &existing.device.id))
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Store, StoreOptions};

    #[test]
    fn pair_revoke_and_pair_again() {
        let dir = tempfile::tempdir().unwrap();
        let store =
            Store::open_with(dir.path().join("db.sqlite"), StoreOptions::default()).unwrap();
        let a = store
            .write(|w| super::pair(w, "Phone", &[1u8; 32]))
            .unwrap();
        assert_eq!(a.device.name, "Phone");
        let id = a.device.id.clone();
        let i = id.clone();
        store.write(move |w| super::mark(w, &i, true)).unwrap();
        let listed = store.read(|r| super::list_active(r)).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].device.last_connected_at.is_some());
        let i = id.clone();
        store.write(move |w| super::revoke(w, &i)).unwrap();
        assert!(store.read(|r| super::list_active(r)).unwrap().is_empty());
        let i = id.clone();
        assert!(store.write(move |w| super::revoke(w, &i)).is_err());
        let again = store
            .write(|w| super::pair(w, "Phone 2", &[1u8; 32]))
            .unwrap();
        assert_eq!(again.device.id, a.device.id);
        assert_eq!(again.revoked_at, None);
        assert_eq!(again.device.name, "Phone 2");
        assert_eq!(again.device.last_connected_at, None);
        let other = store
            .write(|w| super::pair(w, "Tablet", &[2u8; 32]))
            .unwrap();
        assert_ne!(other.device.id, a.device.id);
    }

    #[test]
    fn close_open_stamps_dangling_connections() {
        let dir = tempfile::tempdir().unwrap();
        let store =
            Store::open_with(dir.path().join("db.sqlite"), StoreOptions::default()).unwrap();
        let a = store
            .write(|w| super::pair(w, "Phone", &[1u8; 32]))
            .unwrap();
        let b = store
            .write(|w| super::pair(w, "Tablet", &[2u8; 32]))
            .unwrap();
        let (ia, ib) = (a.device.id.clone(), b.device.id.clone());
        store.write(move |w| super::mark(w, &ia, true)).unwrap();
        assert_eq!(
            store.write(super::close_open).unwrap(),
            1,
            "only the connected one"
        );
        let got = store
            .read(|r| super::find(r, &a.device.id))
            .unwrap()
            .unwrap();
        assert!(got.device.last_disconnected_at >= got.device.last_connected_at);
        assert_eq!(
            store.write(super::close_open).unwrap(),
            0,
            "nothing left open"
        );
        let untouched = store.read(|r| super::find(r, &ib)).unwrap().unwrap();
        assert_eq!(untouched.device.last_disconnected_at, None);
    }
}
