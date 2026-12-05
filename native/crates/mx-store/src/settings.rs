//! User settings (§2.3 `Settings`): one JSON value per key over app defaults.

use mx_proto::{Account, FollowUpBehavior, PermissionMode, Settings, SettingsPatch};
use rusqlite::{Connection, params};

use crate::codec::{object_entries, overlay, to_json};
use crate::error::Result;
use crate::tx::{Queries, WriteTx};

/// The model alias used when the user never picked one.
pub const DEFAULT_MODEL: &str = "default";

/// Default user settings for a home directory: workspaces under
/// `~/multiplex/workspaces`, permission mode `default`, Enter steers, notify on
/// finish, remote control off, signed out.
pub fn default_settings(home_dir: &str) -> Settings {
    let home = home_dir.trim_end_matches('/');
    Settings {
        workspaces_root: format!("{home}/multiplex/workspaces"),
        default_permission_mode: PermissionMode::Default,
        default_model: DEFAULT_MODEL.to_owned(),
        follow_up_behavior: FollowUpBehavior::Steer,
        notify_on_finish: true,
        remote_control_enabled: false,
        account: None,
        default_effort: None,
        notify_on_needs_input: true,
        notify_on_error: true,
        notification_sound: Settings::DEFAULT_SOUND.to_owned(),
        m3: mx_proto::SettingsM3::default(),
        m4: mx_proto::m4::SettingsM4::default(),
    }
}

/// Prefix of internal cache keys (`cache.models` ...): stored in `settings`
/// but never part of [`Settings`], never in `state` deltas.
pub const INTERNAL_PREFIX: &str = "cache.";

/// Every internal key prefix (M3 adds counters `seq.*` and one-time
/// migration markers `migrate.*`, protocols §5.6; M4 adds per-user MCP
/// overrides `mcp.*`, e.g. `mcp.orgDisabled`, protocols §6.4.5).
pub const INTERNAL_PREFIXES: &[&str] = &["cache.", "seq.", "migrate.", "mcp."];

/// SQL condition selecting the user-visible (non-internal) keys.
const PUBLIC_KEYS: &str = "key NOT LIKE 'cache.%' AND key NOT LIKE 'seq.%' \
     AND key NOT LIKE 'migrate.%' AND key NOT LIKE 'mcp.%'";

pub(crate) fn get(conn: &Connection, defaults: &Settings) -> Result<Settings> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT key, value FROM settings WHERE {PUBLIC_KEYS} ORDER BY key"
    ))?;
    let entries = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // The account is never taken from the defaults.
    let mut base = defaults.clone();
    base.account = None;
    Ok(overlay(&base, entries))
}

/// The highest revision of any settings key (0 when none was written).
pub(crate) fn max_revision(conn: &Connection) -> Result<u64> {
    let r: Option<i64> = conn.query_row(
        &format!("SELECT MAX(revision) FROM settings WHERE {PUBLIC_KEYS}"),
        [],
        |r| r.get(0),
    )?;
    Ok(r.unwrap_or(0) as u64)
}

/// The raw JSON of an internal key ([`INTERNAL_PREFIXES`]).
pub(crate) fn get_internal(conn: &Connection, key: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?)
}

fn check_internal(key: &str) -> Result<()> {
    if INTERNAL_PREFIXES
        .iter()
        .any(|p| key.starts_with(p) && key.len() > p.len())
    {
        Ok(())
    } else {
        Err(crate::StoreError::InvalidState(format!(
            "{key:?} is not an internal settings key"
        )))
    }
}

impl WriteTx<'_> {
    fn put_setting(&mut self, key: &str, json: &str) -> Result<()> {
        let rev = self.revision()? as i64;
        self.tx.execute(
            "INSERT INTO settings (key, value, revision) VALUES (?1, ?2, ?3)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, revision = excluded.revision",
            params![key, json, rev],
        )?;
        Ok(())
    }

    /// `settings.update`: writes the keys present in `patch` (never `account`)
    /// and returns the resulting settings. An empty patch changes nothing and
    /// does not bump the revision.
    pub fn update_settings(&mut self, patch: &SettingsPatch) -> Result<Settings> {
        for (key, json) in object_entries("settings patch", patch)? {
            self.put_setting(&key, &json)?;
        }
        self.get_settings()
    }

    /// Writes an internal key (`cache.*`, `seq.*`, `migrate.*`) without
    /// bumping the revision: it
    /// is not part of `Settings` and never reaches clients.
    pub fn put_internal(&mut self, key: &str, json: &str) -> Result<()> {
        check_internal(key)?;
        self.tx.execute(
            "INSERT INTO settings (key, value, revision) VALUES (?1, ?2, 0)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, json],
        )?;
        Ok(())
    }

    /// Removes an internal key.
    pub fn delete_internal(&mut self, key: &str) -> Result<()> {
        check_internal(key)?;
        self.tx
            .execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    /// Sets or clears the signed-in account (sign-in / sign-out).
    pub fn set_account(&mut self, account: Option<&Account>) -> Result<Settings> {
        let json = to_json("account", &account)?;
        self.put_setting("account", &json)?;
        self.get_settings()
    }
}
