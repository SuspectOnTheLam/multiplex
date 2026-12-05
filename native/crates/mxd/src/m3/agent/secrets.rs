//! Where agent secrets live: MCP bearer tokens, header values and OAuth
//! tokens (Keychain service `build.multiplex.mcp`), and provider credentials
//! (`build.multiplex.provider`). Never SQLite, prompts, env dumps or logs.
//!
//! Tests set `MULTIPLEX_INTERNAL_SECRETS_FILE`; the stores then share that
//! 0600 JSON file with a `<service>/` key prefix and never touch the
//! Keychain.

use std::path::PathBuf;
use std::sync::Arc;

use crate::cloud::secrets::{FileSecrets, SECRETS_FILE_ENV, SecretStore};

/// Keychain service of MCP server secrets.
pub const MCP_SERVICE: &str = "build.multiplex.mcp";
/// Keychain service of provider credentials.
pub const PROVIDER_SERVICE: &str = "build.multiplex.provider";

/// A secret store bound to one service.
pub type Secrets = Arc<dyn SecretStore>;

/// The store of a service: the Keychain, or the test file.
pub fn store(service: &str) -> Secrets {
    match std::env::var_os(SECRETS_FILE_ENV) {
        Some(p) if !p.is_empty() => Arc::new(Prefixed {
            inner: FileSecrets::new(PathBuf::from(p)),
            prefix: format!("{service}/"),
        }),
        _ => Arc::new(Keychain {
            service: service.to_owned(),
        }),
    }
}

pub fn mcp() -> Secrets {
    store(MCP_SERVICE)
}

pub fn provider() -> Secrets {
    store(PROVIDER_SERVICE)
}

/// Runs a (possibly slow: the Keychain may wait on an access prompt)
/// Keychain call without stalling the tokio worker it's on.
fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// Generic passwords in the login Keychain.
struct Keychain {
    service: String,
}

impl SecretStore for Keychain {
    fn get(&self, key: &str) -> Option<String> {
        blocking(|| security_framework::passwords::get_generic_password(&self.service, key))
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        blocking(|| {
            security_framework::passwords::set_generic_password(
                &self.service,
                key,
                value.as_bytes(),
            )
        })
        .map_err(|e| format!("Keychain write failed: {e}"))
    }

    fn delete(&self, key: &str) {
        let _ =
            blocking(|| security_framework::passwords::delete_generic_password(&self.service, key));
    }
}

/// A file store shared by several services.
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
#[cfg(test)]
#[derive(Default)]
pub struct Memory(std::sync::Mutex<std::collections::BTreeMap<String, String>>);

#[cfg(test)]
impl SecretStore for Memory {
    fn get(&self, key: &str) -> Option<String> {
        self.0.lock().unwrap().get(key).cloned()
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.0.lock().unwrap().insert(key.into(), value.into());
        Ok(())
    }

    fn delete(&self, key: &str) {
        self.0.lock().unwrap().remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixed_stores_share_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.json");
        let a = Prefixed {
            inner: FileSecrets::new(file.clone()),
            prefix: "a/".into(),
        };
        let b = Prefixed {
            inner: FileSecrets::new(file.clone()),
            prefix: "b/".into(),
        };
        a.set("k", "1").unwrap();
        b.set("k", "2").unwrap();
        assert_eq!(a.get("k").as_deref(), Some("1"));
        assert_eq!(b.get("k").as_deref(), Some("2"));
        a.delete("k");
        assert_eq!(a.get("k"), None);
        assert_eq!(b.get("k").as_deref(), Some("2"));
        let raw = std::fs::read_to_string(&file).unwrap();
        assert!(raw.contains("\"b/k\""), "{raw}");
    }
}
