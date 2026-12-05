//! In-app Claude sign-in (`agent.loginStart` / `loginComplete` /
//! `loginCancel`): runs `<claude> setup-token` in a hidden PTY, hands the
//! sign-in URL it prints to the app, types the code the user pastes back,
//! and keeps the long-lived `sk-ant-oat…` token it prints as the
//! `oauthToken` provider. The PTY closes after 10 minutes.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mx_proto::ErrorReason;
use mx_proto::local::AgentStatus;
use mx_proto::m3::agent::{AgentLoginStartResult, ProviderInput};
use mx_pty::SpawnOptions;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// How long a login stays open.
pub const LOGIN_TTL: Duration = Duration::from_secs(10 * 60);
const URL_WAIT: Duration = Duration::from_secs(45);
const TOKEN_WAIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(150);
/// How long output may trail the login program's exit.
const EXIT_GRACE: Duration = Duration::from_millis(500);
/// The pseudo workspace id of login PTYs (never listed with a workspace).
// M4 foundation: `pub` so panel can hide this PTY (L8).
pub const PTY_OWNER: &str = "multiplex-agent-login";

/// A login in progress.
#[derive(Debug, Clone)]
pub struct Login {
    pub pty_id: String,
    pub started: Instant,
    /// Everything the program printed (raw, with escape sequences).
    pub raw: Arc<Mutex<Vec<u8>>>,
}

/// The sign-in URL in the program's output: the longest `https://` URL
/// that looks like an authorization page, else the first URL.
pub fn find_url(text: &str) -> Option<String> {
    let urls: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '<' || c == '>')
        .filter_map(|w| w.find("https://").map(|i| &w[i..]))
        .map(|u| u.trim_end_matches(['.', ',', ')', ']']).to_owned())
        .filter(|u| u.len() > "https://".len() + 3)
        .collect();
    // A redrawn or shortened rendering of the link is shorter than the
    // link itself: take the longest sign-in URL.
    urls.iter()
        .filter(|u| u.contains("oauth") || u.contains("authorize"))
        .max_by_key(|u| u.len())
        .or_else(|| urls.first())
        .cloned()
}

/// Plain text of raw terminal output: escape sequences dropped, carriage
/// returns as line breaks, and the targets of OSC 8 hyperlinks kept on lines
/// of their own (a terminal UI may show a shortened label for a link).
pub fn raw_text(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut links = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    // CSI: parameters, then a final byte in @..~.
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    let mut body = String::new();
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            chars.next();
                            break;
                        }
                        body.push(n);
                    }
                    if let Some(rest) = body.strip_prefix("8;")
                        && let Some((_, target)) = rest.split_once(';')
                        && !target.is_empty()
                    {
                        links.push_str(target);
                        links.push('\n');
                    }
                }
                Some(_) | None => {}
            },
            '\r' => out.push('\n'),
            c if c == '\n' || c == '\t' || !c.is_control() => out.push(c),
            _ => {}
        }
    }
    links + &out
}

/// The long-lived token in the program's output.
pub fn find_token(text: &str) -> Option<String> {
    let i = text.find("sk-ant-oat")?;
    let tok: String = text[i..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (tok.len() > 20).then_some(tok)
}

/// A short reason from the program's last lines, for a failed login.
fn last_words(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" ");
    let tail: String = tail.chars().take(300).collect();
    if tail.is_empty() {
        "Claude Code exited without signing in.".to_owned()
    } else {
        tail
    }
}

fn unavailable(kind: &str, msg: impl Into<String>) -> ApiError {
    ApiError::kinded(ErrorReason::AgentUnavailable, kind, msg)
}

/// Single-quotes a word for the shell.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// What the program printed: the raw stream's text, then the screen mirror.
fn text(d: &Daemon, pty: &str, raw: &Mutex<Vec<u8>>) -> String {
    let raw = raw_text(&raw.lock().unwrap_or_else(|e| e.into_inner()));
    let screen = d.ptys.tail_text(pty, 400).unwrap_or_default();
    format!("{raw}\n{screen}")
}

/// Collects the PTY's raw output into `buf` until it exits.
fn capture(d: &Daemon, pty: &str, buf: Arc<Mutex<Vec<u8>>>) {
    let Ok((_, mut rx)) = d.ptys.subscribe(pty) else {
        return;
    };
    let ptys = d.ptys.clone();
    let id = pty.to_owned();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(mx_pty::PtyEvent::Data { bytes, .. }) => {
                    let mut b = buf.lock().unwrap_or_else(|e| e.into_inner());
                    if b.len() < 4 * 1024 * 1024 {
                        b.extend_from_slice(&bytes);
                    }
                    drop(b);
                    let _ = ptys.ack(&id, bytes.len() as u64);
                }
                Ok(mx_pty::PtyEvent::Exit { .. }) => return,
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            }
        }
    });
}

fn exited(d: &Daemon, pty: &str) -> bool {
    !matches!(d.ptys.exit_code(pty), Ok(None))
}

pub async fn start(d: &Arc<Daemon>) -> ApiResult<AgentLoginStartResult> {
    let claude = super::claude_binary(d).await;
    let env: Vec<(String, String)> = d
        .shell_env()
        .await
        .child_env()
        .into_iter()
        .chain([
            // We open the URL ourselves.
            ("BROWSER".to_owned(), "/usr/bin/true".to_owned()),
            (
                "CLAUDE_AGENT_SDK_CLIENT_APP".to_owned(),
                "multiplex".to_owned(),
            ),
        ])
        .collect();
    let mut opts = SpawnOptions::new(PTY_OWNER, crate::paths::home_dir());
    opts.command = Some(format!("{} setup-token", shell_quote(&claude)));
    opts.inherit_env = false;
    opts.env = env;
    opts.cols = mx_pty::MAX_COLS;
    opts.rows = 60;
    opts.title = Some("Claude sign-in".to_owned());
    let pty = d.ptys.spawn(opts).map_err(|e| {
        unavailable(
            "loginUnavailable",
            format!("Couldn't start Claude Code to sign in: {e}"),
        )
    })?;
    let raw = Arc::new(Mutex::new(Vec::new()));
    capture(d, &pty, raw.clone());
    let deadline = Instant::now() + URL_WAIT;
    let url = loop {
        let t = text(d, &pty, &raw);
        if let Some(u) = find_url(&t) {
            break u;
        }
        if exited(d, &pty) || Instant::now() >= deadline {
            let _ = d.ptys.kill(&pty);
            return Err(unavailable(
                "loginUnavailable",
                format!(
                    "Claude Code didn't show a sign-in link ({}).",
                    last_words(&t)
                ),
            ));
        }
        tokio::time::sleep(POLL).await;
    };
    let id = crate::new_id();
    {
        let mut logins = d.m3.agent.logins.lock().unwrap_or_else(|e| e.into_inner());
        logins.insert(
            id.clone(),
            Login {
                pty_id: pty.clone(),
                started: Instant::now(),
                raw,
            },
        );
    }
    // Close it after the TTL if nobody finished it.
    let (dd, lid) = (d.clone(), id.clone());
    tokio::spawn(async move {
        tokio::time::sleep(LOGIN_TTL).await;
        let _ = cancel(&dd, &lid).await;
    });
    tracing::info!("Claude sign-in started");
    Ok(AgentLoginStartResult { login_id: id, url })
}

fn take(d: &Daemon, id: &str) -> Option<Login> {
    d.m3.agent
        .logins
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(id)
}

pub async fn complete(d: &Arc<Daemon>, id: &str, code: &str) -> ApiResult<AgentStatus> {
    let code = code.trim();
    if code.is_empty() || code.chars().any(|c| c.is_control()) {
        return Err(ApiError::invalid_params("paste the code Claude showed you"));
    }
    let login = {
        let logins = d.m3.agent.logins.lock().unwrap_or_else(|e| e.into_inner());
        logins.get(id).cloned()
    };
    let Some(login) = login else {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "unknownLogin",
            "This sign-in expired. Start again.",
        ));
    };
    let pty = login.pty_id.clone();
    let before = text(d, &pty, &login.raw);
    d.ptys
        .write(&pty, format!("{code}\r").into_bytes())
        .map_err(|_| {
            ApiError::kinded(
                ErrorReason::InvalidState,
                "unknownLogin",
                "This sign-in expired. Start again.",
            )
        })?;
    let deadline = Instant::now() + TOKEN_WAIT;
    let token = loop {
        let t = text(d, &pty, &login.raw);
        if let Some(tok) = find_token(&t) {
            break tok;
        }
        let tail = last_words(&t);
        let failed = tail != last_words(&before) && {
            let lower = tail.to_lowercase();
            lower.contains("invalid") || lower.contains("error") || lower.contains("failed")
        };
        let gone = exited(d, &pty);
        if gone && !failed {
            // The last output can reach the capture after the exit (a
            // program that prints the token and quits at once): read once
            // more before calling it a failure.
            tokio::time::sleep(EXIT_GRACE).await;
            if let Some(tok) = find_token(&text(d, &pty, &login.raw)) {
                break tok;
            }
        }
        if failed || gone || Instant::now() >= deadline {
            take(d, id);
            let _ = d.ptys.close(&pty).await;
            return Err(ApiError::kinded(
                ErrorReason::InvalidState,
                "loginFailed",
                format!("Sign-in didn't finish: {}", last_words(&t)),
            ));
        }
        tokio::time::sleep(POLL).await;
    };
    take(d, id);
    let _ = d.ptys.close(&pty).await;
    tracing::info!("Claude sign-in finished; stored the token in the Keychain");
    super::providers::activate(d, ProviderInput::OauthToken { token }).await
}

pub async fn cancel(d: &Arc<Daemon>, id: &str) -> ApiResult<()> {
    if let Some(l) = take(d, id) {
        let _ = d.ptys.close(&l.pty_id).await;
    }
    Ok(())
}

/// Closes every login PTY (daemon shutdown).
pub async fn cancel_all(d: &Arc<Daemon>) {
    let ids: Vec<String> =
        d.m3.agent
            .logins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
    for id in ids {
        let _ = cancel(d, &id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_and_token_parsing() {
        let out = "Welcome\nBrowser didn't open? Use the url below to sign in:\n\nhttps://claude.ai/oauth/authorize?code=true&client_id=abc&state=x\n\nPaste code here if prompted >";
        assert_eq!(
            find_url(out).as_deref(),
            Some("https://claude.ai/oauth/authorize?code=true&client_id=abc&state=x")
        );
        assert_eq!(
            find_url("see https://docs.example.com/x."),
            Some("https://docs.example.com/x".into())
        );
        assert_eq!(find_url("no link"), None);
        let done = "✓ Long-lived authentication token created successfully!\n\nYour OAuth token (valid for 1 year):\n\nsk-ant-oat01-AbC_d-1234567890abcdefghij\n\nStore this token securely.";
        assert_eq!(
            find_token(done).as_deref(),
            Some("sk-ant-oat01-AbC_d-1234567890abcdefghij")
        );
        assert_eq!(find_token("sk-ant-oat"), None);
        assert_eq!(last_words("a\n\nb\nc\nd\n"), "b c d");
    }

    #[test]
    fn raw_output() {
        let raw = b"\x1b[2J\x1b[1mSign in:\x1b[0m\r\n\x1b]8;;https://claude.ai/oauth/authorize?code=true&client_id=c&state=s\x1b\\https://claude.ai/oauth/authorize?code=tr\xe2\x80\xa6\x1b]8;;\x1b\\\r\n";
        let t = raw_text(raw);
        assert!(t.contains("Sign in:"));
        assert!(!t.contains('\u{1b}'));
        assert_eq!(
            find_url(&t).as_deref(),
            Some("https://claude.ai/oauth/authorize?code=true&client_id=c&state=s")
        );
    }
}
