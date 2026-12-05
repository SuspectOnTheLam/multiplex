//! Shell, M4 (protocols §6.4.8; owner: shell): feedback.
//!
//! - `feedback.preview {includeDiagnostics}` → `{meta}`: exactly what
//!   `feedback.send` would upload, so the app can show it before sending.
//! - `feedback.send {kind, body, includeDiagnostics, email?}` → `{id}`:
//!   posts to the Worker's `POST /v1/feedback`, with the device token when
//!   signed in (the Worker records the user) and anonymously otherwise.
//!
//! The diagnostics summary ([`diagnostics_meta`]) is a fixed list of
//! versions and yes/no facts. It never carries paths, tokens, user names,
//! e-mail addresses or environment variables: every string goes through
//! [`scrub`], which drops anything that looks like one.

use std::sync::Arc;
use std::time::Duration;

use mx_proto::ErrorReason;
use mx_proto::m4::shell::{
    FeedbackKind, FeedbackPreviewParams, FeedbackPreviewResult, FeedbackSendParams,
    FeedbackSendResult, MAX_FEEDBACK_CHARS,
};
use serde_json::{Map, Value, json};

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// How long one diagnostics probe may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the upload may take.
const SEND_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest e-mail address accepted (RFC 5321).
const MAX_EMAIL_LEN: usize = 254;

/// Shell's M4 daemon-wide state.
#[derive(Default)]
pub struct State {}

pub async fn dispatch(
    d: &Arc<Daemon>,
    client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    Some(match method {
        "feedback.send" => send(d, client, p).await,
        "feedback.preview" => preview(d, client, p).await,
        _ => return None,
    })
}

/// `feedback` works whenever the daemon runs (signed in or not).
pub fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![mx_proto::features::m4::FEEDBACK]
}

pub fn start(_d: &Arc<Daemon>) {}

pub async fn shutdown(_d: &Arc<Daemon>) {}

// ---- methods --------------------------------------------------------------------------

async fn preview(d: &Arc<Daemon>, client: &Arc<Client>, p: &Params) -> ApiResult<Value> {
    let p: FeedbackPreviewParams = params(p)?;
    to_value(FeedbackPreviewResult {
        meta: meta(d, client, p.include_diagnostics).await,
    })
}

async fn send(d: &Arc<Daemon>, client: &Arc<Client>, p: &Params) -> ApiResult<Value> {
    let p: FeedbackSendParams = params(p)?;
    validate(&p)?;
    let meta = meta(d, client, p.include_diagnostics).await;
    let mut body = json!({
        "kind": match p.kind {
            FeedbackKind::Feedback => "feedback",
            FeedbackKind::Prompt => "prompt",
        },
        "body": p.body,
        "meta": meta,
    });
    if let Some(email) = p.email.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        body["email"] = Value::String(email.to_owned());
    }
    let bytes = serde_json::to_vec(&body)?;
    let reply = upload(d, bytes).await?;
    to_value(FeedbackSendResult {
        id: reply_id(reply.0, &reply.1)?,
    })
}

/// Checks the parameters as the Worker would (protocols §6.4.8).
pub fn validate(p: &FeedbackSendParams) -> ApiResult<()> {
    if p.body.trim().is_empty() {
        return Err(ApiError::invalid_params("feedback can't be empty"));
    }
    if p.body.chars().count() > MAX_FEEDBACK_CHARS {
        return Err(ApiError::invalid_params(format!(
            "feedback is limited to {MAX_FEEDBACK_CHARS} characters"
        )));
    }
    if let Some(email) = p.email.as_deref().map(str::trim).filter(|e| !e.is_empty())
        && !is_email(email)
    {
        return Err(ApiError::invalid_params(
            "that doesn't look like an e-mail address",
        ));
    }
    Ok(())
}

/// An e-mail address the Worker's check (zod's e-mail pattern) accepts:
/// dot-separated local parts of `A-Z a-z 0-9 _ ' + -` (not ending in `'`),
/// `@`, ASCII domain labels that start with a letter or digit, and a TLD of
/// at least two letters; ≤ 254 characters. The app's
/// `FeedbackValidation.isPlausibleEmail` is the same rule.
pub fn is_email(s: &str) -> bool {
    if s.len() > MAX_EMAIL_LEN || !s.is_ascii() {
        return false;
    }
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && !local.ends_with('\'')
        && local.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '\'' | '+' | '-'))
        });
    let labels: Vec<&str> = domain.split('.').collect();
    let Some((tld, rest)) = labels.split_last() else {
        return false;
    };
    local_ok
        && !rest.is_empty()
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && rest.iter().all(|l| {
            l.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

// ---- upload ---------------------------------------------------------------------------

/// Posts the feedback: with the device token when signed in, else anonymously.
/// Returns the HTTP status and body.
async fn upload(d: &Arc<Daemon>, body: Vec<u8>) -> ApiResult<(u16, Vec<u8>)> {
    if d.cloud.is_signed_in() {
        match d
            .cloud
            .api_raw(
                reqwest::Method::POST,
                "/v1/feedback",
                Some((body.clone(), "application/json")),
            )
            .await
        {
            Ok(r) => return Ok((r.status, r.body)),
            // The session ended: still deliver it, anonymously.
            Err(e) if e.is(ErrorReason::Unauthenticated) => {}
            Err(e) if e.kind() == Some("offline") => return Err(offline(e.message())),
            Err(e) => return Err(e),
        }
    }
    let http = reqwest::Client::builder()
        .timeout(SEND_TIMEOUT)
        .user_agent(format!("multiplexd/{}", crate::VERSION))
        .build()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let resp = http
        .post(format!("{}/v1/feedback", d.cloud.base_url()))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| offline(&e.to_string()))?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.map_err(|e| offline(&e.to_string()))?;
    Ok((status, bytes.to_vec()))
}

fn offline(detail: &str) -> ApiError {
    ApiError::kinded(
        ErrorReason::InvalidState,
        "offline",
        format!("couldn't reach the Multiplex cloud: {detail}"),
    )
}

/// Maps the Worker's reply to `{id}` or the §6.4.8 errors.
pub fn reply_id(status: u16, body: &[u8]) -> ApiResult<String> {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let message = v["error"]["message"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("HTTP {status}"));
    match status {
        200 | 201 => v["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ApiError::internal("the Multiplex cloud sent no feedback id")),
        429 => Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "rateLimited",
            "you've sent a lot of feedback in the last hour; try again later",
        )),
        413 => {
            let mut e = ApiError::invalid_params(message);
            e.0.data = Some(json!({"kind": "tooLarge"}));
            Err(e)
        }
        400 | 415 | 422 => Err(ApiError::invalid_params(message)),
        // A Worker without its signing secret refuses feedback (protocols §6.9).
        503 if v["error"]["code"].as_str() == Some("NOT_CONFIGURED") => Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "notEnabled",
            "this Multiplex server doesn't accept feedback",
        )),
        404 | 501 => Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "notEnabled",
            "this Multiplex server doesn't accept feedback",
        )),
        s => Err(ApiError::internal(format!(
            "the Multiplex cloud failed (HTTP {s}): {message}"
        ))),
    }
}

// ---- diagnostics ----------------------------------------------------------------------

/// The facts the diagnostics summary is built from (gathered by [`gather`]).
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub app_version: Option<String>,
    pub macos: Option<String>,
    pub arch: String,
    pub sidecar_running: bool,
    pub sdk_version: Option<String>,
    pub claude_version: Option<String>,
    pub claude_signed_in: bool,
    pub login_env_captured: bool,
    pub git_version: Option<String>,
    pub gh_installed: bool,
    pub cloud_signed_in: bool,
}

/// `meta` for `feedback.send`: empty without diagnostics.
async fn meta(d: &Arc<Daemon>, client: &Arc<Client>, include: bool) -> Value {
    if !include {
        return Value::Object(Map::new());
    }
    diagnostics_meta(&gather(d, client).await)
}

async fn gather(d: &Arc<Daemon>, client: &Arc<Client>) -> Facts {
    let shell_env = d.shell_env().await;
    let login_path = shell_env.get("PATH").unwrap_or("").to_owned();
    let (macos, git, agent) = tokio::join!(
        first_line("/usr/bin/sw_vers", &["-productVersion"], ""),
        first_line("git", &["--version"], &login_path),
        crate::m2::agent::status(d, false),
    );
    let sidecar = d.sidecar.health(Duration::from_millis(500)).await;
    let gh_installed = login_path
        .split(':')
        .filter(|p| !p.is_empty())
        .any(|dir| std::path::Path::new(dir).join("gh").is_file());
    Facts {
        app_version: client.info().map(|i| i.version),
        macos,
        arch: std::env::consts::ARCH.to_owned(),
        sidecar_running: sidecar.ok,
        sdk_version: sidecar.sdk_version.or(agent.sdk_version),
        claude_version: agent.claude_version,
        claude_signed_in: agent.auth.logged_in,
        login_env_captured: shell_env.captured,
        git_version: git,
        gh_installed,
        cloud_signed_in: d.cloud.is_signed_in(),
    }
}

/// The diagnostics summary uploaded with feedback. Versions and yes/no
/// facts only; every string is scrubbed.
pub fn diagnostics_meta(f: &Facts) -> Value {
    let mut m = Map::new();
    let mut put = |k: &str, v: Option<&str>| {
        if let Some(v) = v.and_then(scrub) {
            m.insert(k.to_owned(), Value::String(v));
        }
    };
    put("appVersion", f.app_version.as_deref());
    put("daemonVersion", Some(crate::VERSION));
    put("daemonBuild", Some(crate::BUILD_ID));
    put("macOS", f.macos.as_deref());
    put("arch", Some(&f.arch));
    put("agentSdk", f.sdk_version.as_deref());
    put(
        "claudeCode",
        f.claude_version
            .as_deref()
            .map(|v| v.split_whitespace().next().unwrap_or(v)),
    );
    put(
        "git",
        f.git_version
            .as_deref()
            .map(|v| v.trim_start_matches("git version").trim()),
    );
    m.insert("sidecarRunning".into(), Value::Bool(f.sidecar_running));
    m.insert("claudeSignedIn".into(), Value::Bool(f.claude_signed_in));
    m.insert("loginEnvironment".into(), Value::Bool(f.login_env_captured));
    m.insert("ghInstalled".into(), Value::Bool(f.gh_installed));
    m.insert("signedIn".into(), Value::Bool(f.cloud_signed_in));
    Value::Object(m)
}

/// A string safe to upload, or `None` when it could identify the user or
/// carry a secret: paths, URLs, e-mail addresses, `KEY=value` pairs and
/// token-like strings are dropped. Kept strings are at most 64 chars.
pub fn scrub(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() || s.len() > 64 {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let looks_secret = s.contains('/')
        || s.contains('\\')
        || s.contains('~')
        || s.contains('@')
        || s.contains('=')
        || lower.contains("://")
        || ["sk-", "ghp_", "gho_", "ghs_", "ghu_", "github_pat_", "mxr_", "eyj"]
            .iter()
            .any(|p| lower.contains(p))
        // A long run of letters and digits without separators reads as a key.
        || s
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w.len() >= 24);
    (!looks_secret).then(|| s.to_owned())
}

/// The first line of a command's output, or `None` when it fails or times out.
/// With an empty `path`, `program` must be absolute.
async fn first_line(program: &str, args: &[&str], path: &str) -> Option<String> {
    let exe = if program.starts_with('/') {
        program.to_owned()
    } else {
        path.split(':')
            .filter(|p| !p.is_empty())
            .map(|dir| std::path::Path::new(dir).join(program))
            .find(|p| p.is_file())?
            .to_string_lossy()
            .into_owned()
    };
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    if !path.is_empty() {
        cmd.env("PATH", path);
    }
    let out = tokio::time::timeout(PROBE_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(body: &str, email: Option<&str>) -> FeedbackSendParams {
        FeedbackSendParams {
            kind: FeedbackKind::Feedback,
            body: body.to_owned(),
            include_diagnostics: false,
            email: email.map(str::to_owned),
        }
    }

    #[test]
    fn validation() {
        assert!(validate(&p("hello", None)).is_ok());
        assert!(validate(&p("  \n ", None)).is_err());
        assert!(validate(&p(&"é".repeat(MAX_FEEDBACK_CHARS), None)).is_ok());
        assert!(validate(&p(&"a".repeat(MAX_FEEDBACK_CHARS + 1), None)).is_err());
        assert!(validate(&p("x", Some("me@example.com"))).is_ok());
        assert!(validate(&p("x", Some("  "))).is_ok());
        for bad in [
            "me",
            "me@",
            "@x.com",
            "me@x",
            "me @x.com",
            "a@b@c.com",
            "me@-x.com",
        ] {
            assert!(validate(&p("x", Some(bad))).is_err(), "{bad}");
        }
    }

    /// Shared with the app's `FeedbackValidationTests` and the Worker's
    /// feedback test: the addresses zod's `z.email()` accepts and refuses.
    const EMAIL_OK: &[&str] = &[
        "me@example.com",
        "first.last+tag@sub.example.co",
        "o'neil@example.com",
        "a_b-c@x-y.io",
        "1@2a.io",
    ];
    const EMAIL_BAD: &[&str] = &[
        "me",
        "me@",
        "@x.com",
        "me@x",
        "me @x.com",
        "a@b@c.com",
        "me@-x.com",
        "\"quoted\"@example.com",
        ".me@example.com",
        "me.@example.com",
        "me..you@example.com",
        "me'@example.com",
        "me@example.c",
        "me@example.123",
        "me!@example.com",
        "me@exa_mple.com",
        "jörg@example.com",
        "me@exämple.com",
        "me@.example.com",
        "me@example..com",
        "me@example.com.",
    ];

    #[test]
    fn email_matches_the_workers_rule() {
        for ok in EMAIL_OK {
            assert!(is_email(ok), "{ok}");
        }
        for bad in EMAIL_BAD {
            assert!(!is_email(bad), "{bad}");
        }
        assert!(!is_email(&format!("{}@example.com", "a".repeat(250))));
    }

    #[test]
    fn scrub_drops_anything_identifying() {
        assert_eq!(scrub("15.2").as_deref(), Some("15.2"));
        assert_eq!(scrub("2.1.3").as_deref(), Some("2.1.3"));
        assert_eq!(scrub("arm64").as_deref(), Some("arm64"));
        for bad in [
            "/Users/jane/.local/bin/claude",
            "~/code",
            "jane@example.com",
            "HOME=/Users/jane",
            "https://example.com",
            "sk-ant-api03-abc",
            "ghp_0123456789",
            "eyJhbGciOiJFZERTQSJ9",
            "abcdefghijklmnopqrstuvwxyz0123",
            "C:\\Users",
            "",
        ] {
            assert_eq!(scrub(bad), None, "{bad}");
        }
        assert_eq!(scrub(&"x".repeat(65)), None);
    }

    #[test]
    fn diagnostics_meta_has_versions_and_flags_only() {
        let f = Facts {
            app_version: Some("0.4.0".into()),
            macos: Some("15.2".into()),
            arch: "aarch64".into(),
            sidecar_running: true,
            sdk_version: Some("0.2.9".into()),
            claude_version: Some("2.1.3 (Claude Code)".into()),
            claude_signed_in: true,
            login_env_captured: true,
            git_version: Some("git version 2.47.1".into()),
            gh_installed: false,
            cloud_signed_in: false,
        };
        let m = diagnostics_meta(&f);
        assert_eq!(m["appVersion"], "0.4.0");
        assert_eq!(m["macOS"], "15.2");
        assert_eq!(m["claudeCode"], "2.1.3");
        assert_eq!(m["git"], "2.47.1");
        assert_eq!(m["daemonVersion"], crate::VERSION);
        assert_eq!(m["sidecarRunning"], true);
        assert_eq!(m["ghInstalled"], false);
        // A path where a version should be is dropped, not uploaded.
        let leaky = Facts {
            claude_version: Some("/Users/jane/bin/claude".into()),
            app_version: Some("jane@example.com".into()),
            ..f
        };
        let m = diagnostics_meta(&leaky);
        assert!(m.get("claudeCode").is_none());
        assert!(m.get("appVersion").is_none());
        let text = m.to_string();
        assert!(!text.contains("jane"), "{text}");
    }

    #[test]
    fn replies_map_to_errors() {
        assert_eq!(reply_id(201, br#"{"id":"f1"}"#).unwrap(), "f1");
        let e = reply_id(429, br#"{"error":{"code":"RATE_LIMITED","message":"x"}}"#).unwrap_err();
        assert_eq!(e.kind(), Some("rateLimited"));
        assert!(e.is(ErrorReason::InvalidState));
        let e = reply_id(413, b"{}").unwrap_err();
        assert_eq!(e.0.code, -32602);
        assert_eq!(e.kind(), Some("tooLarge"));
        assert_eq!(reply_id(400, b"{}").unwrap_err().0.code, -32602);
        assert_eq!(reply_id(501, b"{}").unwrap_err().kind(), Some("notEnabled"));
        let not_configured = br#"{"error":{"code":"NOT_CONFIGURED","message":"x"}}"#;
        assert_eq!(
            reply_id(503, not_configured).unwrap_err().kind(),
            Some("notEnabled")
        );
        assert!(reply_id(503, b"{}").unwrap_err().is(ErrorReason::Internal));
        assert!(reply_id(500, b"{}").unwrap_err().is(ErrorReason::Internal));
        assert!(reply_id(200, b"{}").is_err());
    }
}
