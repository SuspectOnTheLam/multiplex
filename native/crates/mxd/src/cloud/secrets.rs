//! Where cloud tokens live: the macOS Keychain (never SQLite, §2.7).
//!
//! `MULTIPLEX_INTERNAL_SECRETS_FILE=<path>` swaps in a 0600 JSON file, for
//! tests only, so they never touch the user's Keychain.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;

/// Keychain service name of the daemon's items.
pub const KEYCHAIN_SERVICE: &str = "build.multiplex.multiplexd";
/// Test override.
pub const SECRETS_FILE_ENV: &str = "MULTIPLEX_INTERNAL_SECRETS_FILE";

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    fn delete(&self, key: &str);
}

/// Keychain service of the relay host's Noise static keypair (M3).
pub const RELAY_SERVICE: &str = "build.multiplex.relay";
/// Keychain service of the Linear API key (M3).
pub const LINEAR_SERVICE: &str = "build.multiplex.linear";

/// The store to use: the Keychain, or the test file.
pub fn default_store() -> Box<dyn SecretStore> {
    store_for(KEYCHAIN_SERVICE)
}

/// The store of one Keychain service. With the test file, the keys of a
/// service other than the default are prefixed `<service>/` in that file.
pub fn store_for(service: &str) -> Box<dyn SecretStore> {
    match std::env::var_os(SECRETS_FILE_ENV) {
        Some(p) if !p.is_empty() => {
            let prefix = if service == KEYCHAIN_SERVICE {
                String::new()
            } else {
                format!("{service}/")
            };
            Box::new(Prefixed {
                inner: FileSecrets::new(PathBuf::from(p)),
                prefix,
            })
        }
        _ => Box::new(Keychain {
            service: service.to_owned(),
        }),
    }
}

/// Keys of one service inside a shared test file.
struct Prefixed {
    inner: FileSecrets,
    prefix: String,
}

impl SecretStore for Prefixed {
    fn get(&self, key: &str) -> Option<String> {
        self.inner.get(&format!("{}{key}", self.prefix))
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.inner.set(&format!("{}{key}", self.prefix), value)
    }

    fn delete(&self, key: &str) {
        self.inner.delete(&format!("{}{key}", self.prefix))
    }
}

/// An in-memory store (unit tests).
#[derive(Default)]
pub struct MemorySecrets {
    map: Mutex<BTreeMap<String, String>>,
}

impl SecretStore for MemorySecrets {
    fn get(&self, key: &str) -> Option<String> {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    fn delete(&self, key: &str) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

/// Generic passwords in the login Keychain.
pub struct Keychain {
    service: String,
}

impl SecretStore for Keychain {
    fn get(&self, key: &str) -> Option<String> {
        security_framework::passwords::get_generic_password(&self.service, key)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        security_framework::passwords::set_generic_password(&self.service, key, value.as_bytes())
            .map_err(|e| format!("Keychain write failed: {e}"))
    }

    fn delete(&self, key: &str) {
        let _ = security_framework::passwords::delete_generic_password(&self.service, key);
    }
}

/// A JSON file of secrets (tests).
pub struct FileSecrets {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileSecrets {
    pub fn new(path: PathBuf) -> Self {
        FileSecrets {
            path,
            lock: Mutex::new(()),
        }
    }

    fn read(&self) -> BTreeMap<String, String> {
        std::fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn write(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        let tmp = self.path.with_extension("tmp");
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(&serde_json::to_vec(map).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
}

impl SecretStore for FileSecrets {
    fn get(&self, key: &str) -> Option<String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.read().get(key).cloned()
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut m = self.read();
        m.insert(key.to_owned(), value.to_owned());
        self.write(&m)
    }

    fn delete(&self, key: &str) {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut m = self.read();
        if m.remove(key).is_some() {
            let _ = self.write(&m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileSecrets::new(dir.path().join("s.json"));
        assert_eq!(s.get("a"), None);
        s.set("a", "1").unwrap();
        s.set("b", "2").unwrap();
        assert_eq!(s.get("a").as_deref(), Some("1"));
        s.delete("a");
        assert_eq!(s.get("a"), None);
        assert_eq!(s.get("b").as_deref(), Some("2"));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("s.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
