//! `mcp.importCandidates`: MCP servers configured in other tools on this Mac
//! (m3-parity §7.6). Only remote http(s) servers can be imported; local
//! (stdio) ones are listed with the reason. Servers Claude Code already
//! loads through its own settings are marked `alreadyLoaded`.
//!
//! Sources: Claude Code (`~/.claude.json`, repos' `.mcp.json`), Claude Code
//! plugins, Claude Desktop, Cursor, Codex (`~/.codex/config.toml`) and
//! OpenCode. Every file is optional and a malformed one is skipped.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mx_proto::m3::agent::{McpImportCandidate, McpImportSourceKind, McpImportTransport};
use serde_json::Value;

pub const STDIO_REASON: &str = "Only remote HTTPS servers are supported";
pub const HTTP_REASON: &str = "Only HTTPS URLs are supported for remote servers";

/// A candidate plus what importing it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub candidate: McpImportCandidate,
    pub headers: BTreeMap<String, String>,
}

/// Every candidate, in source order. `repos` are registered repo paths.
pub fn scan(home: &Path, repos: &[PathBuf]) -> Vec<Found> {
    let mut out = Vec::new();
    // Claude Code, user scope (+ per-project "local" scope).
    let claude_json = home.join(".claude.json");
    if let Some(v) = read_json(&claude_json) {
        if let Some(servers) = v.get("mcpServers") {
            push_map(
                &mut out,
                servers,
                McpImportSourceKind::ClaudeCode,
                &claude_json,
                true,
            );
        }
        if let Some(projects) = v.get("projects").and_then(Value::as_object) {
            for (_, p) in projects {
                if let Some(servers) = p.get("mcpServers") {
                    push_map(
                        &mut out,
                        servers,
                        McpImportSourceKind::ClaudeCode,
                        &claude_json,
                        false,
                    );
                }
            }
        }
    }
    // Claude Code, project scope: loaded from the worktree.
    for repo in repos {
        let f = repo.join(".mcp.json");
        if let Some(v) = read_json(&f) {
            let servers = v.get("mcpServers").unwrap_or(&v);
            push_map(&mut out, servers, McpImportSourceKind::ClaudeCode, &f, true);
        }
    }
    // Claude Code plugins.
    for dir in plugin_dirs(home) {
        for f in [
            dir.join(".mcp.json"),
            dir.join(".claude-plugin/plugin.json"),
        ] {
            if let Some(v) = read_json(&f) {
                let servers = match v.get("mcpServers") {
                    Some(Value::String(rel)) => {
                        read_json(&dir.join(rel)).map(|v| v.get("mcpServers").cloned().unwrap_or(v))
                    }
                    Some(s) => Some(s.clone()),
                    None if f.ends_with(".mcp.json") => Some(v.clone()),
                    None => None,
                };
                if let Some(s) = servers {
                    push_map(
                        &mut out,
                        &s,
                        McpImportSourceKind::ClaudeCodePlugin,
                        &f,
                        true,
                    );
                }
            }
        }
    }
    // Claude Desktop.
    let desktop = home.join("Library/Application Support/Claude/claude_desktop_config.json");
    if let Some(v) = read_json(&desktop)
        && let Some(servers) = v.get("mcpServers")
    {
        push_map(
            &mut out,
            servers,
            McpImportSourceKind::ClaudeDesktop,
            &desktop,
            false,
        );
    }
    // Cursor (user, then each repo).
    let mut cursor_files = vec![home.join(".cursor/mcp.json")];
    cursor_files.extend(repos.iter().map(|r| r.join(".cursor/mcp.json")));
    for f in cursor_files {
        if let Some(v) = read_json(&f)
            && let Some(servers) = v.get("mcpServers")
        {
            push_map(&mut out, servers, McpImportSourceKind::Cursor, &f, false);
        }
    }
    // Codex.
    let codex = home.join(".codex/config.toml");
    if let Ok(raw) = std::fs::read_to_string(&codex) {
        for (name, table) in codex_servers(&raw) {
            push_one(
                &mut out,
                &name,
                &table,
                McpImportSourceKind::Codex,
                &codex,
                false,
            );
        }
    }
    // OpenCode.
    for f in [
        home.join(".config/opencode/opencode.json"),
        home.join(".config/opencode/opencode.jsonc"),
        home.join(".config/opencode/config.json"),
    ] {
        if let Some(v) = read_json(&f)
            && let Some(servers) = v.get("mcp").and_then(Value::as_object)
        {
            for (name, s) in servers {
                push_one(&mut out, name, s, McpImportSourceKind::Opencode, &f, false);
            }
        }
    }
    out
}

pub(crate) fn read_json(p: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(p).ok()?;
    serde_json::from_str(&raw)
        .ok()
        .or_else(|| serde_json::from_str(&strip_json_comments(&raw)).ok())
}

/// Drops `//` and `/* */` comments outside strings (JSONC).
fn strip_json_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Install folders of Claude Code plugins.
fn plugin_dirs(home: &Path) -> Vec<PathBuf> {
    let Some(v) = read_json(&home.join(".claude/plugins/installed_plugins.json")) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    let mut add = |e: &Value| {
        if let Some(p) = e.get("installPath").and_then(Value::as_str) {
            dirs.push(crate::paths::expand_home(p));
        }
    };
    if let Some(plugins) = v.get("plugins").and_then(Value::as_object) {
        for (_, e) in plugins {
            match e {
                Value::Array(items) => items.iter().for_each(&mut add),
                e => add(e),
            }
        }
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

fn push_map(
    out: &mut Vec<Found>,
    servers: &Value,
    kind: McpImportSourceKind,
    file: &Path,
    loaded: bool,
) {
    if let Some(m) = servers.as_object() {
        for (name, s) in m {
            push_one(out, name, s, kind, file, loaded);
        }
    }
}

fn is_loopback(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Whether a URL may be added as a managed server: https, or http on
/// loopback.
pub fn url_allowed(raw: &str) -> bool {
    match url::Url::parse(raw.trim()) {
        Ok(u) => u.scheme() == "https" || (u.scheme() == "http" && is_loopback(&u)),
        Err(_) => false,
    }
}

fn push_one(
    out: &mut Vec<Found>,
    name: &str,
    s: &Value,
    kind: McpImportSourceKind,
    file: &Path,
    loaded: bool,
) {
    let ty = s.get("type").and_then(Value::as_str).unwrap_or("");
    let url = s
        .get("url")
        .or_else(|| s.get("serverUrl"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let has_command = s.get("command").is_some() || ty == "stdio" || ty == "local";
    let transport = match (&url, ty) {
        (None, _) => McpImportTransport::Stdio,
        (Some(_), "sse") => McpImportTransport::Sse,
        (Some(u), "") if u.trim_end_matches('/').ends_with("/sse") => McpImportTransport::Sse,
        (Some(_), _) => McpImportTransport::Http,
    };
    let (supported, reason) = match (&url, transport) {
        (_, McpImportTransport::Stdio) => (false, Some(STDIO_REASON.to_owned())),
        (Some(u), _) if !url_allowed(u) => (false, Some(HTTP_REASON.to_owned())),
        _ => (true, None),
    };
    if url.is_none() && !has_command {
        return;
    }
    let headers = s
        .get("headers")
        .or_else(|| s.get("http_headers"))
        .and_then(Value::as_object)
        .map(|h| {
            h.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let source_file = file.to_string_lossy().into_owned();
    out.push(Found {
        candidate: McpImportCandidate {
            key: format!("{}:{}:{}", kind_key(kind), source_file, name),
            name: name.to_owned(),
            url,
            transport,
            source_kind: kind,
            source_file,
            supported,
            reason,
            already_loaded: loaded,
        },
        headers,
    });
}

fn kind_key(k: McpImportSourceKind) -> &'static str {
    match k {
        McpImportSourceKind::ClaudeCode => "claudeCode",
        McpImportSourceKind::ClaudeCodePlugin => "claudeCodePlugin",
        McpImportSourceKind::ClaudeDesktop => "claudeDesktop",
        McpImportSourceKind::Cursor => "cursor",
        McpImportSourceKind::Codex => "codex",
        McpImportSourceKind::Opencode => "opencode",
    }
}

/// `[mcp_servers.<name>]` tables of a Codex `config.toml`, as JSON objects
/// (strings, string arrays and inline string tables only; enough to tell a
/// URL from a command).
pub fn codex_servers(raw: &str) -> Vec<(String, Value)> {
    let mut out: Vec<(String, serde_json::Map<String, Value>)> = Vec::new();
    let mut current: Option<usize> = None;
    let mut sub: Option<String> = None;
    for line in raw.lines() {
        let line = strip_toml_comment(line).trim().to_owned();
        if line.is_empty() {
            continue;
        }
        if let Some(h) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let h = h.trim().trim_matches('[').trim_matches(']');
            current = None;
            sub = None;
            if let Some(rest) = h.strip_prefix("mcp_servers.") {
                let parts = split_dotted(rest);
                if let Some(name) = parts.first() {
                    let idx = match out.iter().position(|(n, _)| n == name) {
                        Some(i) => i,
                        None => {
                            out.push((name.clone(), serde_json::Map::new()));
                            out.len() - 1
                        }
                    };
                    current = Some(idx);
                    sub = parts.get(1).cloned();
                }
            }
            continue;
        }
        let Some(i) = current else { continue };
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = unquote(k.trim());
        let val = toml_value(v.trim());
        match &sub {
            None => {
                out[i].1.insert(key, val);
            }
            Some(s) => {
                let t = out[i]
                    .1
                    .entry(s.clone())
                    .or_insert_with(|| Value::Object(Default::default()));
                if let Some(o) = t.as_object_mut() {
                    o.insert(key, val);
                }
            }
        }
    }
    out.into_iter()
        .map(|(n, m)| (n, Value::Object(m)))
        .collect()
}

pub(crate) fn strip_toml_comment(line: &str) -> &str {
    let mut in_str: Option<char> = None;
    for (i, c) in line.char_indices() {
        match (in_str, c) {
            (None, '"' | '\'') => in_str = Some(c),
            (Some(q), c) if c == q => in_str = None,
            (None, '#') => return &line[..i],
            _ => {}
        }
    }
    line
}

pub(crate) fn split_dotted(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '.') => parts.push(std::mem::take(&mut cur).trim().to_owned()),
            _ => cur.push(c),
        }
    }
    parts.push(cur.trim().to_owned());
    parts
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].replace("\\\"", "\"")
    } else {
        s.to_owned()
    }
}

fn toml_value(v: &str) -> Value {
    if v.starts_with('[') && v.ends_with(']') {
        let inner = &v[1..v.len() - 1];
        return Value::Array(
            split_top(inner, ',')
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .map(|s| Value::String(unquote(&s)))
                .collect(),
        );
    }
    if v.starts_with('{') && v.ends_with('}') {
        let inner = &v[1..v.len() - 1];
        let mut m = serde_json::Map::new();
        for pair in split_top(inner, ',') {
            if let Some((k, val)) = pair.split_once('=') {
                m.insert(unquote(k), Value::String(unquote(val)));
            }
        }
        return Value::Object(m);
    }
    Value::String(unquote(v))
}

fn split_top(s: &str, sep: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                cur.push(c);
            }
            (Some(q), c) if c == q => {
                quote = None;
                cur.push(c);
            }
            (None, c) if c == sep => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    parts
}

/// A name that fits `^[a-zA-Z0-9_-]{1,40}$`.
pub fn sanitize_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    s = s.trim_matches('-').to_owned();
    if s.is_empty() {
        s = "server".to_owned();
    }
    s.chars().take(40).collect()
}

/// Expands `${NAME}` / `$NAME` from `env`; unknown names stay as written.
pub fn expand_vars(s: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name, len) = if let Some(b) = after.strip_prefix('{') {
            match b.find('}') {
                Some(j) => (&b[..j], j + 2),
                None => ("", 0),
            }
        } else {
            let n = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (&after[..n], n)
        };
        let name = name.split(":-").next().unwrap_or(name);
        match (len, env(name)) {
            (0, _) => {
                out.push('$');
                rest = after;
            }
            (_, Some(v)) => {
                out.push_str(&v);
                rest = &after[len..];
            }
            (_, None) => {
                out.push_str(&rest[i..i + 1 + len]);
                rest = &after[len..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    #[test]
    fn scans_every_source() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let repo = h.join("code/app");
        write(
            &h.join(".claude.json"),
            r#"{"mcpServers": {
                "linear": {"type": "http", "url": "https://mcp.linear.app/mcp"},
                "fs": {"command": "npx", "args": ["-y", "fs"]}
              },
              "projects": {"/x": {"mcpServers": {"local-one": {"type": "sse", "url": "https://l.example/sse"}}}}}"#,
        );
        write(
            &repo.join(".mcp.json"),
            r#"{"mcpServers": {"proj": {"url": "https://p.example/mcp", "headers": {"Authorization": "Bearer ${TOKEN}"}}}}"#,
        );
        let plugin = h.join(".claude/plugins/cache/acme/tools/1.0");
        write(
            &h.join(".claude/plugins/installed_plugins.json"),
            &format!(
                r#"{{"version": 2, "plugins": {{"tools@acme": [{{"installPath": "{}"}}]}}}}"#,
                plugin.display()
            ),
        );
        write(
            &plugin.join(".mcp.json"),
            r#"{"mcpServers": {"plug": {"type": "http", "url": "https://plug.example/mcp"}}}"#,
        );
        write(
            &h.join("Library/Application Support/Claude/claude_desktop_config.json"),
            r#"{"mcpServers": {"desk": {"command": "node", "args": ["x.js"]}}}"#,
        );
        write(
            &h.join(".cursor/mcp.json"),
            r#"{"mcpServers": {"cur": {"url": "http://example.com/mcp"}, "loc": {"url": "http://localhost:3000/mcp"}}}"#,
        );
        write(
            &h.join(".codex/config.toml"),
            "model = \"o3\"\n\n[mcp_servers.docs]\nurl = \"https://docs.example/mcp\" # remote\n\n[mcp_servers.\"shell\"]\ncommand = \"npx\"\nargs = [\"-y\", \"x\"]\n[mcp_servers.shell.env]\nA = \"1\"\n",
        );
        write(
            &h.join(".config/opencode/opencode.jsonc"),
            "{\n // comment\n \"mcp\": {\"oc\": {\"type\": \"remote\", \"url\": \"https://oc.example/mcp\", \"enabled\": true}, \"ocl\": {\"type\": \"local\", \"command\": [\"x\"]}}}",
        );

        let found = scan(h, std::slice::from_ref(&repo));
        let by = |n: &str| {
            found
                .iter()
                .find(|f| f.candidate.name == n)
                .unwrap_or_else(|| panic!("{n} missing: {found:#?}"))
        };
        let linear = &by("linear").candidate;
        assert!(linear.supported && linear.already_loaded);
        assert_eq!(linear.source_kind, McpImportSourceKind::ClaudeCode);
        let fs = &by("fs").candidate;
        assert!(!fs.supported);
        assert_eq!(fs.reason.as_deref(), Some(STDIO_REASON));
        assert_eq!(fs.transport, McpImportTransport::Stdio);
        let local = &by("local-one").candidate;
        assert_eq!(local.transport, McpImportTransport::Sse);
        assert!(!local.already_loaded);
        let proj = by("proj");
        assert!(proj.candidate.already_loaded);
        assert_eq!(proj.headers["Authorization"], "Bearer ${TOKEN}");
        assert_eq!(
            by("plug").candidate.source_kind,
            McpImportSourceKind::ClaudeCodePlugin
        );
        assert!(!by("desk").candidate.supported);
        assert!(!by("cur").candidate.supported);
        assert_eq!(by("cur").candidate.reason.as_deref(), Some(HTTP_REASON));
        assert!(by("loc").candidate.supported);
        let docs = &by("docs").candidate;
        assert_eq!(docs.source_kind, McpImportSourceKind::Codex);
        assert_eq!(docs.url.as_deref(), Some("https://docs.example/mcp"));
        assert!(docs.supported);
        assert!(!by("shell").candidate.supported);
        assert!(by("oc").candidate.supported);
        assert!(!by("ocl").candidate.supported);
        // Keys are unique.
        let mut keys: Vec<_> = found.iter().map(|f| f.candidate.key.clone()).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), found.len());
    }

    #[test]
    fn missing_and_malformed_files_are_skipped() {
        let home = tempfile::tempdir().unwrap();
        write(&home.path().join(".claude.json"), "{not json");
        write(&home.path().join(".codex/config.toml"), "[[[");
        assert!(scan(home.path(), &[]).is_empty());
    }

    #[test]
    fn names_and_vars() {
        assert_eq!(sanitize_name("My Server!"), "My-Server");
        assert_eq!(sanitize_name("***"), "server");
        assert_eq!(sanitize_name(&"x".repeat(50)).len(), 40);
        let env = |k: &str| (k == "TOKEN").then(|| "abc".to_owned());
        assert_eq!(expand_vars("Bearer ${TOKEN}", &env), "Bearer abc");
        assert_eq!(expand_vars("Bearer $TOKEN!", &env), "Bearer abc!");
        assert_eq!(expand_vars("${NOPE} $5", &env), "${NOPE} $5");
        assert!(url_allowed("https://x.example/mcp"));
        assert!(url_allowed("http://127.0.0.1:8080/mcp"));
        assert!(!url_allowed("http://x.example/mcp"));
        assert!(!url_allowed("file:///x"));
    }
}
