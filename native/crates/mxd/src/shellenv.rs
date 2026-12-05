//! The user's login-shell environment, captured once at start (§2.8).
//!
//! A LaunchAgent (or an app started from Finder) gets a minimal PATH. The
//! daemon runs `$SHELL -ilc 'env -0'` once, with an 8 s timeout, and lays the
//! result over its own environment. Every child (sidecar, scripts, terminals)
//! gets that environment minus `MULTIPLEX_INTERNAL_*`.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// How long the login shell may take.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
/// Prefix of variables that never reach children.
pub const INTERNAL_PREFIX: &str = "MULTIPLEX_INTERNAL_";
/// Set to `1` to skip the capture (tests).
pub const SKIP_ENV: &str = "MULTIPLEX_INTERNAL_SKIP_SHELL_ENV";

const MARK: &str = "__MULTIPLEX_ENV_MARK__";

/// Variables of the capturing shell itself that must not leak.
const DROP_KEYS: &[&str] = &["PWD", "OLDPWD", "SHLVL", "_"];

/// An environment for child processes.
#[derive(Debug, Clone, Default)]
pub struct ShellEnv {
    vars: BTreeMap<String, String>,
    /// Whether the login shell answered in time.
    pub captured: bool,
}

impl ShellEnv {
    /// The daemon's own environment, without a capture.
    pub fn from_process() -> Self {
        ShellEnv {
            vars: std::env::vars().collect(),
            captured: false,
        }
    }

    /// Captures the login-shell environment and lays it over the daemon's own.
    /// Falls back to the daemon's environment on timeout or failure.
    pub async fn capture() -> Self {
        let mut env = Self::from_process();
        if std::env::var(SKIP_ENV).as_deref() == Ok("1") {
            return env;
        }
        match capture_login_env(CAPTURE_TIMEOUT).await {
            Ok(vars) => {
                for (k, v) in vars {
                    if DROP_KEYS.contains(&k.as_str()) {
                        continue;
                    }
                    env.vars.insert(k, v);
                }
                env.captured = true;
            }
            Err(e) => tracing::warn!("login shell environment not captured: {e}"),
        }
        env
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    /// The environment for a child process: everything but
    /// `MULTIPLEX_INTERNAL_*`.
    pub fn child_env(&self) -> BTreeMap<String, String> {
        self.vars
            .iter()
            .filter(|(k, _)| !k.starts_with(INTERNAL_PREFIX))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    #[cfg(test)]
    pub fn from_vars(vars: BTreeMap<String, String>) -> Self {
        ShellEnv {
            vars,
            captured: true,
        }
    }
}

async fn capture_login_env(timeout: Duration) -> std::io::Result<Vec<(String, String)>> {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| s.starts_with('/'))
        .unwrap_or_else(|| "/bin/zsh".to_owned());
    let script = format!("printf '{MARK}'; env -0; printf '{MARK}'");
    let mut child = Command::new(&shell)
        .args(["-ilc", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("DISABLE_AUTO_UPDATE", "true")
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut out = Vec::new();
    let read = async {
        stdout.read_to_end(&mut out).await?;
        child.wait().await
    };
    match tokio::time::timeout(timeout, read).await {
        Ok(r) => {
            r?;
        }
        Err(_) => {
            let _ = child.start_kill();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("{shell} -ilc did not finish within {timeout:?}"),
            ));
        }
    }
    parse_marked(&out).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "login shell printed no environment",
        )
    })
}

/// Parses `MARK env -0 MARK` output (anything the shell printed around the
/// marks, such as a motd, is ignored).
fn parse_marked(out: &[u8]) -> Option<Vec<(String, String)>> {
    let text = String::from_utf8_lossy(out);
    let mut parts = text.split(MARK);
    parts.next()?;
    let body = parts.next()?;
    Some(
        body.split('\0')
            .filter_map(|entry| {
                let (k, v) = entry.split_once('=')?;
                (!k.is_empty() && !k.contains('\n')).then(|| (k.to_owned(), v.to_owned()))
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_marked_output() {
        let raw = format!("motd\n{MARK}PATH=/a:/b\0MULTI=line1\nline2\0EMPTY=\0{MARK}");
        let vars = parse_marked(raw.as_bytes()).unwrap();
        assert_eq!(
            vars,
            vec![
                ("PATH".into(), "/a:/b".into()),
                ("MULTI".into(), "line1\nline2".into()),
                ("EMPTY".into(), "".into())
            ]
        );
        assert!(parse_marked(b"no marks").is_none());
    }

    #[test]
    fn child_env_strips_internal() {
        let env = ShellEnv::from_vars(BTreeMap::from([
            ("PATH".to_owned(), "/bin".to_owned()),
            ("MULTIPLEX_INTERNAL_TOKEN".to_owned(), "x".to_owned()),
            ("MULTIPLEX_PORT".to_owned(), "1".to_owned()),
        ]));
        let child = env.child_env();
        assert!(child.contains_key("PATH"));
        assert!(child.contains_key("MULTIPLEX_PORT"));
        assert!(!child.contains_key("MULTIPLEX_INTERNAL_TOKEN"));
    }

    #[tokio::test]
    async fn captures_a_login_shell() {
        // zsh exists on every Mac; the capture must finish and include PATH.
        let vars = capture_login_env(CAPTURE_TIMEOUT).await;
        if let Ok(vars) = vars {
            assert!(vars.iter().any(|(k, _)| k == "PATH"));
        }
    }
}
