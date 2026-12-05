//! `agent.syncConfigs` (protocols.md §6.4.5): copies MCP servers, skills
//! and commands from one harness's config to the other's.
//!
//! - MCP servers: `~/.claude.json` `mcpServers` ↔ Codex `config.toml`
//!   `[mcp_servers.<name>]` (stdio and streamable HTTP; Codex has no SSE).
//! - Skills: `~/.claude/skills/<name>/` ↔ `<codex home>/skills/<name>/`.
//! - Commands: `~/.claude/commands/<name>.md` ↔ `<codex home>/prompts/<name>.md`.
//!
//! Every item is `add` (the target lacks it), `update` (the target has a
//! different one) or `skip` (the same already, or it can't be copied, with
//! a reason). A dry run only lists them; the real run is a job that writes
//! exactly the `add` and `update` changes and leaves everything else in
//! both configs as it was (other keys of `~/.claude.json`, comments and
//! other tables of `config.toml`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mx_proto::ErrorReason;
use mx_proto::m4::AgentKind;
use mx_proto::m4::agent::{AgentSyncConfigsParams, SyncAction, SyncChange, SyncChanges, SyncItem};
use mx_proto::m4::shared::job_kinds;
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::m3::agent::import;

/// Where the two harnesses keep their configs.
#[derive(Debug, Clone)]
pub struct Homes {
    /// `~/.claude.json`.
    pub claude_json: PathBuf,
    /// `~/.claude`.
    pub claude_dir: PathBuf,
    /// `$CODEX_HOME` or `~/.codex`.
    pub codex_dir: PathBuf,
}

impl Homes {
    pub fn new(home: &Path, codex_dir: PathBuf) -> Homes {
        Homes {
            claude_json: home.join(".claude.json"),
            claude_dir: home.join(".claude"),
            codex_dir,
        }
    }

    fn codex_toml(&self) -> PathBuf {
        self.codex_dir.join("config.toml")
    }
}

// ---- MCP servers in a common shape ----------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Canon {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
    },
    Sse,
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn string_map(v: Option<&Value>) -> BTreeMap<String, String> {
    v.and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn claude_canon(v: &Value) -> Option<Canon> {
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    let command = v.get("command").and_then(Value::as_str);
    let url = v.get("url").and_then(Value::as_str);
    match (ty, command, url) {
        ("sse", _, _) => Some(Canon::Sse),
        ("stdio" | "", Some(c), _) => Some(Canon::Stdio {
            command: c.to_owned(),
            args: strings(v.get("args")),
            env: string_map(v.get("env")),
        }),
        ("http" | "streamable-http" | "", None, Some(u)) => Some(Canon::Http {
            url: u.to_owned(),
            headers: string_map(v.get("headers")),
        }),
        _ => None,
    }
}

fn codex_canon(v: &Value) -> Option<Canon> {
    if let Some(c) = v.get("command").and_then(Value::as_str) {
        let mut env = string_map(v.get("env"));
        // `env_vars` passes variables through from Codex's environment,
        // which is Claude Code's `"VAR": "${VAR}"`.
        for var in strings(v.get("env_vars")) {
            env.entry(var.clone())
                .or_insert_with(|| format!("${{{var}}}"));
        }
        return Some(Canon::Stdio {
            command: c.to_owned(),
            args: strings(v.get("args")),
            env,
        });
    }
    let url = v.get("url").and_then(Value::as_str)?;
    let mut headers = string_map(v.get("http_headers"));
    for (h, var) in string_map(v.get("env_http_headers")) {
        headers.insert(h, format!("${{{var}}}"));
    }
    if let Some(var) = v.get("bearer_token_env_var").and_then(Value::as_str) {
        headers.insert("Authorization".to_owned(), format!("Bearer ${{{var}}}"));
    }
    Some(Canon::Http {
        url: url.to_owned(),
        headers,
    })
}

fn canon_to_claude(c: &Canon) -> Value {
    let mut o = serde_json::Map::new();
    match c {
        Canon::Stdio { command, args, env } => {
            o.insert("type".into(), "stdio".into());
            o.insert("command".into(), command.clone().into());
            if !args.is_empty() {
                o.insert("args".into(), args.clone().into());
            }
            if !env.is_empty() {
                o.insert("env".into(), serde_json::to_value(env).unwrap_or_default());
            }
        }
        Canon::Http { url, headers } => {
            o.insert("type".into(), "http".into());
            o.insert("url".into(), url.clone().into());
            if !headers.is_empty() {
                o.insert(
                    "headers".into(),
                    serde_json::to_value(headers).unwrap_or_default(),
                );
            }
        }
        Canon::Sse => {}
    }
    Value::Object(o)
}

fn toml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned())
}

fn toml_key(k: &str) -> String {
    if !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        k.to_owned()
    } else {
        toml_str(k)
    }
}

/// `${VAR}` → `VAR` when the whole value is one variable.
fn whole_var(v: &str) -> Option<&str> {
    let inner = v.strip_prefix("${")?.strip_suffix('}')?;
    (!inner.is_empty() && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some(inner)
}

/// Why a stdio server can't be written to Codex as is: Claude Code expands
/// `${VAR}` in `env` and `args`, Codex takes them literally. An env value
/// that is exactly its own variable (`TOKEN = "${TOKEN}"`) becomes Codex's
/// `env_vars` passthrough; any other `${…}` can't be copied.
fn codex_unsupported(c: &Canon) -> Option<&'static str> {
    let Canon::Stdio { args, env, .. } = c else {
        return None;
    };
    let env_bad = env
        .iter()
        .any(|(k, v)| v.contains("${") && whole_var(v) != Some(k.as_str()));
    (env_bad || args.iter().any(|a| a.contains("${")))
        .then_some("Uses ${VAR}, which Codex doesn't expand.")
}

/// The `[mcp_servers.<name>]` table(s) of a server.
fn canon_to_toml(name: &str, c: &Canon) -> String {
    let key = toml_key(name);
    let mut s = format!("[mcp_servers.{key}]\n");
    match c {
        Canon::Stdio { command, args, env } => {
            s.push_str(&format!("command = {}\n", toml_str(command)));
            if !args.is_empty() {
                let a: Vec<String> = args.iter().map(|x| toml_str(x)).collect();
                s.push_str(&format!("args = [{}]\n", a.join(", ")));
            }
            let (pass, literal): (Vec<_>, Vec<_>) = env
                .iter()
                .partition(|(k, v)| whole_var(v) == Some(k.as_str()));
            if !pass.is_empty() {
                let a: Vec<String> = pass.iter().map(|(k, _)| toml_str(k)).collect();
                s.push_str(&format!("env_vars = [{}]\n", a.join(", ")));
            }
            if !literal.is_empty() {
                s.push_str(&format!("\n[mcp_servers.{key}.env]\n"));
                for (k, v) in literal {
                    s.push_str(&format!("{} = {}\n", toml_key(k), toml_str(v)));
                }
            }
        }
        Canon::Http { url, headers } => {
            s.push_str(&format!("url = {}\n", toml_str(url)));
            let mut literal = Vec::new();
            let mut from_env = Vec::new();
            for (h, v) in headers {
                if h.eq_ignore_ascii_case("authorization")
                    && let Some(var) = v.strip_prefix("Bearer ").and_then(whole_var)
                {
                    s.push_str(&format!("bearer_token_env_var = {}\n", toml_str(var)));
                } else if let Some(var) = whole_var(v) {
                    from_env.push(format!("{} = {}", toml_str(h), toml_str(var)));
                } else {
                    literal.push(format!("{} = {}", toml_str(h), toml_str(v)));
                }
            }
            if !literal.is_empty() {
                s.push_str(&format!("http_headers = {{ {} }}\n", literal.join(", ")));
            }
            if !from_env.is_empty() {
                s.push_str(&format!(
                    "env_http_headers = {{ {} }}\n",
                    from_env.join(", ")
                ));
            }
        }
        Canon::Sse => {}
    }
    s
}

/// The server names a `config.toml` defines through `[mcp_servers.<name>]`
/// headers, and whether it also uses a form this module can't edit
/// (`[mcp_servers]`, dotted `mcp_servers.x = …` keys).
fn toml_server_headers(raw: &str) -> (BTreeSet<String>, bool) {
    let mut names = BTreeSet::new();
    let mut odd = false;
    for line in raw.lines() {
        let t = import::strip_toml_comment(line).trim();
        if let Some(h) = t.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let h = h.trim();
            if h.starts_with('[') {
                continue;
            }
            let parts = import::split_dotted(h);
            if parts.first().map(String::as_str) == Some("mcp_servers") {
                match parts.get(1) {
                    Some(n) => {
                        names.insert(n.clone());
                    }
                    None => odd = true,
                }
            }
        } else if t.starts_with("mcp_servers") && t.contains('=') {
            odd = true;
        }
    }
    (names, odd)
}

/// `raw` without the tables of the named servers (and their sub-tables).
fn remove_toml_servers(raw: &str, names: &BTreeSet<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut skipping = false;
    for line in raw.split_inclusive('\n') {
        let t = import::strip_toml_comment(line).trim();
        if let Some(h) = t.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let parts = import::split_dotted(h.trim());
            skipping = !h.trim().starts_with('[')
                && parts.first().map(String::as_str) == Some("mcp_servers")
                && parts.get(1).is_some_and(|n| names.contains(n));
        }
        if !skipping {
            out.push_str(line);
        }
    }
    out
}

// ---- ~/.claude.json with its key order kept -------------------------------------------

/// A JSON value whose objects keep their key order at every level, so a
/// rewrite of `~/.claude.json` changes only what the sync changes
/// (`serde_json::Value` sorts object keys).
#[derive(Debug, Clone, PartialEq)]
enum OJson {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<OJson>),
    Object(Vec<(String, OJson)>),
}

impl<'de> Deserialize<'de> for OJson {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OJson;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_unit<E>(self) -> Result<OJson, E> {
                Ok(OJson::Null)
            }
            fn visit_none<E>(self) -> Result<OJson, E> {
                Ok(OJson::Null)
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<OJson, D::Error> {
                OJson::deserialize(d)
            }
            fn visit_bool<E>(self, b: bool) -> Result<OJson, E> {
                Ok(OJson::Bool(b))
            }
            fn visit_i64<E>(self, n: i64) -> Result<OJson, E> {
                Ok(OJson::Number(n.into()))
            }
            fn visit_u64<E>(self, n: u64) -> Result<OJson, E> {
                Ok(OJson::Number(n.into()))
            }
            fn visit_f64<E: serde::de::Error>(self, n: f64) -> Result<OJson, E> {
                serde_json::Number::from_f64(n)
                    .map(OJson::Number)
                    .ok_or_else(|| E::custom("not a JSON number"))
            }
            fn visit_str<E>(self, s: &str) -> Result<OJson, E> {
                Ok(OJson::String(s.to_owned()))
            }
            fn visit_string<E>(self, s: String) -> Result<OJson, E> {
                Ok(OJson::String(s))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<OJson, A::Error> {
                let mut out = Vec::new();
                while let Some(v) = a.next_element::<OJson>()? {
                    out.push(v);
                }
                Ok(OJson::Array(out))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<OJson, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = m.next_entry::<String, OJson>()? {
                    out.push((k, v));
                }
                Ok(OJson::Object(out))
            }
        }
        de.deserialize_any(V)
    }
}

impl Serialize for OJson {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            OJson::Null => s.serialize_unit(),
            OJson::Bool(b) => s.serialize_bool(*b),
            OJson::Number(n) => n.serialize(s),
            OJson::String(v) => s.serialize_str(v),
            OJson::Array(items) => {
                let mut seq = s.serialize_seq(Some(items.len()))?;
                for v in items {
                    seq.serialize_element(v)?;
                }
                seq.end()
            }
            OJson::Object(entries) => {
                let mut m = s.serialize_map(Some(entries.len()))?;
                for (k, v) in entries {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
        }
    }
}

impl OJson {
    fn from_value(v: &Value) -> OJson {
        match v {
            Value::Null => OJson::Null,
            Value::Bool(b) => OJson::Bool(*b),
            Value::Number(n) => OJson::Number(n.clone()),
            Value::String(s) => OJson::String(s.clone()),
            Value::Array(a) => OJson::Array(a.iter().map(OJson::from_value).collect()),
            Value::Object(o) => OJson::Object(
                o.iter()
                    .map(|(k, v)| (k.clone(), OJson::from_value(v)))
                    .collect(),
            ),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            OJson::Null => Value::Null,
            OJson::Bool(b) => Value::Bool(*b),
            OJson::Number(n) => Value::Number(n.clone()),
            OJson::String(s) => Value::String(s.clone()),
            OJson::Array(a) => Value::Array(a.iter().map(OJson::to_value).collect()),
            OJson::Object(o) => {
                Value::Object(o.iter().map(|(k, v)| (k.clone(), v.to_value())).collect())
            }
        }
    }

    fn get(&self, k: &str) -> Option<&OJson> {
        match self {
            OJson::Object(o) => o.iter().find(|(key, _)| key == k).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The object's entry `k`, added at the end when missing. `None` when
    /// this isn't an object.
    fn entry_or_insert(&mut self, k: &str, default: OJson) -> Option<&mut OJson> {
        let OJson::Object(o) = self else { return None };
        let i = match o.iter().position(|(key, _)| key == k) {
            Some(i) => i,
            None => {
                o.push((k.to_owned(), default));
                o.len() - 1
            }
        };
        Some(&mut o[i].1)
    }

    /// Sets the object's entry `k` in place (a new key goes at the end).
    fn set(&mut self, k: &str, v: OJson) -> bool {
        match self.entry_or_insert(k, OJson::Null) {
            Some(slot) => {
                *slot = v;
                true
            }
            None => false,
        }
    }
}

fn claude_servers(homes: &Homes) -> Option<Vec<(String, Value)>> {
    let raw = std::fs::read_to_string(&homes.claude_json).ok()?;
    let doc: OJson = serde_json::from_str(&raw).ok()?;
    Some(match doc.get("mcpServers") {
        Some(OJson::Object(o)) => o.iter().map(|(k, v)| (k.clone(), v.to_value())).collect(),
        _ => Vec::new(),
    })
}

/// `~/.claude.json` with `servers` set in `mcpServers`: every other key, at
/// every level, keeps its place.
fn claude_json_with(raw: &str, servers: &[(&String, &Value)]) -> Result<Vec<u8>, String> {
    let raw = if raw.trim().is_empty() { "{}" } else { raw };
    let mut doc: OJson = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    if !matches!(doc, OJson::Object(_)) {
        return Err("it isn't a JSON object".to_owned());
    }
    let list = doc
        .entry_or_insert("mcpServers", OJson::Object(Vec::new()))
        .ok_or("it isn't a JSON object")?;
    if !matches!(list, OJson::Object(_)) {
        return Err("mcpServers isn't an object".to_owned());
    }
    for (n, v) in servers {
        list.set(n, OJson::from_value(v));
    }
    serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string())
}

// ---- planning --------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Op {
    None,
    McpToClaude(String, Value),
    McpToCodex(String, String),
    CopyDir(PathBuf, PathBuf),
    CopyFile(PathBuf, PathBuf),
}

#[derive(Debug, Clone)]
struct Planned {
    change: SyncChange,
    op: Op,
}

fn change(item: SyncItem, name: &str, action: SyncAction, reason: Option<&str>) -> SyncChange {
    SyncChange {
        item,
        name: name.to_owned(),
        action,
        reason: reason.map(str::to_owned),
    }
}

fn skip(item: SyncItem, name: &str, reason: &str) -> Planned {
    Planned {
        change: change(item, name, SyncAction::Skip, Some(reason)),
        op: Op::None,
    }
}

const SAME: &str = "Already the same.";

fn plan_mcp(homes: &Homes, from: &AgentKind) -> Vec<Planned> {
    let codex_raw = std::fs::read_to_string(homes.codex_toml()).unwrap_or_default();
    let codex: Vec<(String, Value)> = import::codex_servers(&codex_raw);
    let claude = claude_servers(homes).unwrap_or_default();
    let mut out = Vec::new();
    match from {
        AgentKind::Codex => {
            for (name, v) in &codex {
                let Some(c) = codex_canon(v) else {
                    out.push(skip(
                        SyncItem::Mcp,
                        name,
                        "It has neither a command nor a URL.",
                    ));
                    continue;
                };
                let existing = claude.iter().find(|(n, _)| n == name).map(|(_, v)| v);
                out.push(match existing {
                    Some(e) if claude_canon(e).as_ref() == Some(&c) => {
                        skip(SyncItem::Mcp, name, SAME)
                    }
                    Some(_) => Planned {
                        change: change(SyncItem::Mcp, name, SyncAction::Update, None),
                        op: Op::McpToClaude(name.clone(), canon_to_claude(&c)),
                    },
                    None => Planned {
                        change: change(SyncItem::Mcp, name, SyncAction::Add, None),
                        op: Op::McpToClaude(name.clone(), canon_to_claude(&c)),
                    },
                });
            }
        }
        _ => {
            let (headers, odd) = toml_server_headers(&codex_raw);
            for (name, v) in &claude {
                let Some(c) = claude_canon(v) else {
                    out.push(skip(
                        SyncItem::Mcp,
                        name,
                        "Multiplex doesn't know this kind of server.",
                    ));
                    continue;
                };
                if c == Canon::Sse {
                    out.push(skip(SyncItem::Mcp, name, "Codex can't use SSE servers."));
                    continue;
                }
                if let Some(why) = codex_unsupported(&c) {
                    out.push(skip(SyncItem::Mcp, name, why));
                    continue;
                }
                let existing = codex.iter().find(|(n, _)| n == name).map(|(_, v)| v);
                if odd || (existing.is_some() && !headers.contains(name)) {
                    out.push(skip(
                        SyncItem::Mcp,
                        name,
                        "Codex's config.toml lists MCP servers in a form Multiplex can't edit.",
                    ));
                    continue;
                }
                let block = canon_to_toml(name, &c);
                out.push(match existing {
                    Some(e) if codex_canon(e).as_ref() == Some(&c) => {
                        skip(SyncItem::Mcp, name, SAME)
                    }
                    Some(_) => Planned {
                        change: change(SyncItem::Mcp, name, SyncAction::Update, None),
                        op: Op::McpToCodex(name.clone(), block),
                    },
                    None => Planned {
                        change: change(SyncItem::Mcp, name, SyncAction::Add, None),
                        op: Op::McpToCodex(name.clone(), block),
                    },
                });
            }
        }
    }
    out
}

/// Whether two folders hold the same files with the same bytes.
fn same_tree(a: &Path, b: &Path) -> bool {
    fn files(root: &Path) -> Option<BTreeMap<PathBuf, Vec<u8>>> {
        let mut out = BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).ok()? {
                let e = e.ok()?;
                let p = e.path();
                let ft = std::fs::metadata(&p).ok()?;
                if ft.is_dir() {
                    stack.push(p);
                } else {
                    out.insert(
                        p.strip_prefix(root).ok()?.to_path_buf(),
                        std::fs::read(&p).ok()?,
                    );
                }
            }
        }
        Some(out)
    }
    match (files(a), files(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

fn plan_skills(homes: &Homes, from: &AgentKind) -> Vec<Planned> {
    let (src, dst) = match from {
        AgentKind::Codex => (
            homes.codex_dir.join("skills"),
            homes.claude_dir.join("skills"),
        ),
        _ => (
            homes.claude_dir.join("skills"),
            homes.codex_dir.join("skills"),
        ),
    };
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&src) else {
        return out;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir()))
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    for name in names {
        let s = src.join(&name);
        if !s.join("SKILL.md").is_file() {
            out.push(skip(SyncItem::Skills, &name, "It has no SKILL.md."));
            continue;
        }
        let d = dst.join(&name);
        out.push(if !d.exists() {
            Planned {
                change: change(SyncItem::Skills, &name, SyncAction::Add, None),
                op: Op::CopyDir(s, d),
            }
        } else if same_tree(&s, &d) {
            skip(SyncItem::Skills, &name, SAME)
        } else {
            Planned {
                change: change(SyncItem::Skills, &name, SyncAction::Update, None),
                op: Op::CopyDir(s, d),
            }
        });
    }
    out
}

fn plan_commands(homes: &Homes, from: &AgentKind) -> Vec<Planned> {
    let (src, dst) = match from {
        AgentKind::Codex => (
            homes.codex_dir.join("prompts"),
            homes.claude_dir.join("commands"),
        ),
        _ => (
            homes.claude_dir.join("commands"),
            homes.codex_dir.join("prompts"),
        ),
    };
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&src) else {
        return out;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "md"))
        .collect();
    files.sort();
    for f in files {
        let Some(file_name) = f.file_name() else {
            continue;
        };
        let name = f
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        let d = dst.join(file_name);
        out.push(match std::fs::read(&d) {
            Err(_) => Planned {
                change: change(SyncItem::Commands, &name, SyncAction::Add, None),
                op: Op::CopyFile(f, d),
            },
            Ok(bytes) if std::fs::read(&f).ok().as_deref() == Some(bytes.as_slice()) => {
                skip(SyncItem::Commands, &name, SAME)
            }
            Ok(_) => Planned {
                change: change(SyncItem::Commands, &name, SyncAction::Update, None),
                op: Op::CopyFile(f, d),
            },
        });
    }
    out
}

fn config_missing(path: &Path, which: &str) -> ApiError {
    ApiError::kinded(
        ErrorReason::InvalidState,
        "configMissing",
        format!("{which} has no config yet ({} is missing).", path.display()),
    )
}

/// The changes of a sync (no writes).
fn plan(homes: &Homes, from: &AgentKind, items: &[SyncItem]) -> ApiResult<Vec<Planned>> {
    match from {
        AgentKind::Claude if !homes.claude_json.is_file() => {
            return Err(config_missing(&homes.claude_json, "Claude Code"));
        }
        AgentKind::Codex if !homes.codex_toml().is_file() => {
            return Err(config_missing(&homes.codex_toml(), "Codex"));
        }
        AgentKind::Other(o) => {
            return Err(ApiError::invalid_params(format!(
                "from: unknown harness {o}"
            )));
        }
        _ => {}
    }
    let mut out = Vec::new();
    for item in [SyncItem::Mcp, SyncItem::Skills, SyncItem::Commands] {
        if !items.contains(&item) {
            continue;
        }
        out.extend(match item {
            SyncItem::Mcp => plan_mcp(homes, from),
            SyncItem::Skills => plan_skills(homes, from),
            SyncItem::Commands => plan_commands(homes, from),
        });
    }
    Ok(out)
}

// ---- applying ----------------------------------------------------------------------------

fn write_failed(path: &Path, e: impl std::fmt::Display) -> ApiError {
    ApiError::kinded(
        ErrorReason::InvalidState,
        "writeFailed",
        format!("Couldn't write {}: {e}", path.display()),
    )
}

/// Writes a file through a temp file in the same folder, keeping its mode.
fn write_atomic(path: &Path, body: &[u8]) -> ApiResult<()> {
    match write_atomic_if(path, body, None)? {
        true => Ok(()),
        false => unreachable!("an unconditional write always happens"),
    }
}

/// What a file held when it was read: its bytes, or `None` when missing.
type Seen = Option<Vec<u8>>;

fn read_seen(path: &Path) -> ApiResult<Seen> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(write_failed(path, e)),
    }
}

/// [`write_atomic`], but with `expected` given only when the file still
/// holds it just before the rename (`Some(None)`: still missing). Answers
/// whether it wrote.
fn write_atomic_if(path: &Path, body: &[u8], expected: Option<&Seen>) -> ApiResult<bool> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path
        .parent()
        .ok_or_else(|| write_failed(path, "no folder"))?;
    std::fs::create_dir_all(dir).map_err(|e| write_failed(path, e))?;
    let mode = std::fs::metadata(path).map(|m| m.permissions().mode()).ok();
    let tmp = dir.join(format!(
        ".{}.multiplex-{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config"),
        crate::new_id()
    ));
    let r = (|| {
        std::fs::write(&tmp, body)?;
        if let Some(m) = mode {
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(m))?;
        }
        if let Some(want) = expected {
            let now = match std::fs::read(path) {
                Ok(b) => Some(b),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            if &now != want {
                let _ = std::fs::remove_file(&tmp);
                return Ok(false);
            }
        }
        std::fs::rename(&tmp, path).map(|()| true)
    })();
    match r {
        Ok(wrote) => Ok(wrote),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(write_failed(path, e))
        }
    }
}

/// How often a config another program changed while we rewrote it is
/// read and rewritten again.
const REWRITE_ATTEMPTS: usize = 8;
/// How long [`ConfigLock`] waits for a lock someone else holds.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// A lock older than this is left over from a program that died (the
/// `proper-lockfile` convention Claude Code's config writes follow: the
/// holder refreshes it well within this).
const LOCK_STALE: std::time::Duration = std::time::Duration::from_secs(10);

/// The `<file>.lock` folder Claude Code takes around its own rewrites of
/// `~/.claude.json`; held (created) while we read, edit and rename, and
/// removed on drop.
struct ConfigLock(PathBuf);

impl ConfigLock {
    fn take(file: &Path) -> ApiResult<ConfigLock> {
        let mut name = file.as_os_str().to_owned();
        name.push(".lock");
        let lock = PathBuf::from(name);
        let start = std::time::Instant::now();
        loop {
            match std::fs::create_dir(&lock) {
                Ok(()) => return Ok(ConfigLock(lock)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&lock)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > LOCK_STALE);
                    if stale {
                        let _ = std::fs::remove_dir(&lock);
                        continue;
                    }
                    if start.elapsed() > LOCK_WAIT {
                        return Err(write_failed(
                            file,
                            "another program is writing it; try again in a moment",
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => return Err(write_failed(file, e)),
            }
        }
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// Rewrites `path` from its current text with `edit`, never losing a write
/// another program makes meanwhile (every Claude Code CLI rewrites
/// `~/.claude.json` often): with `lock`, under the file's `.lock` folder;
/// in any case the file is read again just before the rename, and when it
/// changed, the edit starts over from the new text.
fn rewrite_guarded(
    path: &Path,
    lock: bool,
    mut edit: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> ApiResult<()> {
    let _lock = if lock {
        Some(ConfigLock::take(path)?)
    } else {
        None
    };
    for _ in 0..REWRITE_ATTEMPTS {
        let seen = read_seen(path)?;
        let text = seen
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        let body = edit(&text).map_err(|e| write_failed(path, e))?;
        if write_atomic_if(path, &body, Some(&seen))? {
            return Ok(());
        }
    }
    Err(write_failed(
        path,
        "it kept changing while Multiplex wrote it; try again",
    ))
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let from = e.path();
        let to = dst.join(e.file_name());
        if std::fs::metadata(&from)?.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Writes the planned `add`/`update` changes.
fn apply(homes: &Homes, planned: &[Planned]) -> ApiResult<()> {
    // MCP servers: one rewrite per config file.
    let to_claude: Vec<(&String, &Value)> = planned
        .iter()
        .filter_map(|p| match &p.op {
            Op::McpToClaude(n, v) => Some((n, v)),
            _ => None,
        })
        .collect();
    if !to_claude.is_empty() {
        rewrite_guarded(&homes.claude_json, true, |raw| {
            claude_json_with(raw, &to_claude)
        })?;
    }
    let to_codex: Vec<(&String, &String)> = planned
        .iter()
        .filter_map(|p| match &p.op {
            Op::McpToCodex(n, b) => Some((n, b)),
            _ => None,
        })
        .collect();
    if !to_codex.is_empty() {
        let names: BTreeSet<String> = to_codex.iter().map(|(n, _)| (*n).clone()).collect();
        rewrite_guarded(&homes.codex_toml(), false, |raw| {
            let mut body = remove_toml_servers(raw, &names);
            while body.ends_with("\n\n") {
                body.pop();
            }
            if !body.is_empty() && !body.ends_with('\n') {
                body.push('\n');
            }
            for (_, block) in &to_codex {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(block);
            }
            Ok(body.into_bytes())
        })?;
    }
    for p in planned {
        match &p.op {
            Op::CopyDir(src, dst) => {
                let r = (|| {
                    if dst.exists() {
                        std::fs::remove_dir_all(dst)?;
                    }
                    copy_dir(src, dst)
                })();
                r.map_err(|e| write_failed(dst, e))?;
            }
            Op::CopyFile(src, dst) => {
                let body = std::fs::read(src).map_err(|e| write_failed(dst, e))?;
                write_atomic(dst, &body)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// A dry run, or the sync itself (tests and the job).
pub fn run(
    homes: &Homes,
    from: &AgentKind,
    items: &[SyncItem],
    write: bool,
) -> ApiResult<SyncChanges> {
    let planned = plan(homes, from, items)?;
    if write {
        apply(homes, &planned)?;
    }
    Ok(SyncChanges {
        changes: planned.into_iter().map(|p| p.change).collect(),
    })
}

fn homes(d: &Daemon) -> Homes {
    Homes::new(
        &crate::paths::home_dir(),
        super::harness::current_codex_home(d),
    )
}

/// `agent.syncConfigs`.
pub async fn sync_configs(d: &Arc<Daemon>, p: AgentSyncConfigsParams) -> ApiResult<Value> {
    if p.items.is_empty() {
        return Err(ApiError::invalid_params(
            "items: choose at least one of mcp, skills, commands",
        ));
    }
    super::harness::refresh_shell_path(d).await;
    let homes = homes(d);
    let from = p.from.clone();
    let items = p.items.clone();
    if p.dry_run {
        let r = tokio::task::spawn_blocking(move || run(&homes, &from, &items, false)).await??;
        return Ok(serde_json::to_value(r)?);
    }
    // Refuse a missing source config at once rather than as a failed job.
    {
        let (h, f, i) = (homes.clone(), from.clone(), items.clone());
        tokio::task::spawn_blocking(move || plan(&h, &f, &i).map(|_| ())).await??;
    }
    let title = match from {
        AgentKind::Codex => "Copy Codex settings to Claude Code",
        _ => "Copy Claude Code settings to Codex",
    };
    let job = crate::m3::jobs::spawn(
        d,
        job_kinds::AGENT_CONFIG_SYNC,
        title,
        move |ctx| async move {
            ctx.progress("Copying…", None);
            let r = tokio::task::spawn_blocking(move || run(&homes, &from, &items, true)).await??;
            Ok(Some(serde_json::to_value(r)?))
        },
    );
    Ok(serde_json::to_value(job)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_round_trip_of_servers() {
        let stdio = Canon::Stdio {
            command: "npx".into(),
            args: vec!["-y".into(), "pkg".into()],
            env: [("TOKEN".to_owned(), "x".to_owned())].into(),
        };
        let http = Canon::Http {
            url: "https://h/mcp".into(),
            headers: [
                ("Authorization".to_owned(), "Bearer ${LINEAR}".to_owned()),
                ("X-Team".to_owned(), "${TEAM}".to_owned()),
                ("X-Plain".to_owned(), "a\"b".to_owned()),
            ]
            .into(),
        };
        let raw = format!(
            "{}\n{}",
            canon_to_toml("local", &stdio),
            canon_to_toml("my.remote", &http)
        );
        let parsed = import::codex_servers(&raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(codex_canon(&parsed[0].1), Some(stdio));
        assert_eq!(parsed[1].0, "my.remote");
        assert_eq!(codex_canon(&parsed[1].1), Some(http));
    }

    #[test]
    fn env_passthrough_round_trips_and_other_vars_are_refused() {
        let stdio = Canon::Stdio {
            command: "npx".into(),
            args: vec!["srv".into()],
            env: [
                ("TOKEN".to_owned(), "${TOKEN}".to_owned()),
                ("MODE".to_owned(), "fast".to_owned()),
            ]
            .into(),
        };
        assert_eq!(codex_unsupported(&stdio), None);
        let raw = canon_to_toml("s", &stdio);
        assert!(raw.contains("env_vars = [\"TOKEN\"]\n"), "{raw}");
        assert!(!raw.contains("${TOKEN}"), "{raw}");
        let parsed = import::codex_servers(&raw);
        assert_eq!(codex_canon(&parsed[0].1), Some(stdio.clone()));
        // Back to Claude Code: `${VAR}`, which it expands.
        let claude = canon_to_claude(&stdio);
        assert_eq!(claude["env"]["TOKEN"], "${TOKEN}");
        assert_eq!(claude_canon(&claude), Some(stdio));

        let renamed = Canon::Stdio {
            command: "x".into(),
            args: vec![],
            env: [("TOKEN".to_owned(), "${OTHER}".to_owned())].into(),
        };
        assert!(codex_unsupported(&renamed).is_some());
        let in_args = Canon::Stdio {
            command: "x".into(),
            args: vec!["--key=${KEY}".into()],
            env: BTreeMap::new(),
        };
        assert!(codex_unsupported(&in_args).is_some());
        let embedded = Canon::Stdio {
            command: "x".into(),
            args: vec![],
            env: [("URL".to_owned(), "https://${HOST}/x".to_owned())].into(),
        };
        assert!(codex_unsupported(&embedded).is_some());
    }

    #[test]
    fn claude_shapes() {
        let v: Value = serde_json::json!({"command": "x", "args": ["a"]});
        assert!(matches!(claude_canon(&v), Some(Canon::Stdio { .. })));
        let v: Value = serde_json::json!({"type": "http", "url": "https://u"});
        assert!(matches!(claude_canon(&v), Some(Canon::Http { .. })));
        let v: Value = serde_json::json!({"type": "sse", "url": "https://u"});
        assert_eq!(claude_canon(&v), Some(Canon::Sse));
        assert_eq!(claude_canon(&serde_json::json!({"type": "ws"})), None);
    }

    #[test]
    fn removing_tables_keeps_the_rest() {
        let raw = "# top\nmodel = \"m\"\n\n[mcp_servers.a]\ncommand = \"x\"\n\n[mcp_servers.a.env]\nK = \"v\"\n\n[mcp_servers.b]\nurl = \"u\" # keep\n\n[profiles.p]\nmodel = \"q\"\n";
        let out = remove_toml_servers(raw, &["a".to_owned()].into());
        assert_eq!(
            out,
            "# top\nmodel = \"m\"\n\n[mcp_servers.b]\nurl = \"u\" # keep\n\n[profiles.p]\nmodel = \"q\"\n"
        );
        assert_eq!(
            toml_server_headers(raw),
            (["a".to_owned(), "b".to_owned()].into(), false)
        );
        assert!(toml_server_headers("[mcp_servers]\nx = { url = \"u\" }\n").1);
        assert!(toml_server_headers("mcp_servers.x.url = \"u\"\n").1);
    }

    #[test]
    fn ordered_json_keeps_order_at_every_level() {
        let src = r#"{"z": 1, "a": {"y": 2, "b": [{"q": null, "c": 1.5}], "x": "s"}, "m": [], "t": true}"#;
        let doc: OJson = serde_json::from_str(src).unwrap();
        assert_eq!(
            serde_json::to_string(&doc).unwrap(),
            r#"{"z":1,"a":{"y":2,"b":[{"q":null,"c":1.5}],"x":"s"},"m":[],"t":true}"#
        );
    }

    #[test]
    fn claude_json_rewrite_changes_only_the_synced_servers() {
        let src = "{\n  \"zeta\": {\n    \"y\": 1,\n    \"b\": 2\n  },\n  \"mcpServers\": {\n    \"old\": {\n      \"url\": \"u\",\n      \"type\": \"http\"\n    },\n    \"keep\": {\n      \"type\": \"stdio\",\n      \"command\": \"c\"\n    }\n  },\n  \"alpha\": [\n    3,\n    1\n  ]\n}";
        let (old, new) = ("old".to_owned(), "new".to_owned());
        let (v1, v2) = (
            serde_json::json!({"type": "http", "url": "u2"}),
            serde_json::json!({"type": "stdio", "command": "n"}),
        );
        let out =
            String::from_utf8(claude_json_with(src, &[(&old, &v1), (&new, &v2)]).unwrap()).unwrap();
        // Same layout as the CLI's 2-space JSON; untouched parts byte for byte.
        assert!(out.starts_with("{\n  \"zeta\": {\n    \"y\": 1,\n    \"b\": 2\n  },\n  \"mcpServers\": {\n    \"old\": {"));
        assert!(
            out.contains(
                "\"keep\": {\n      \"type\": \"stdio\",\n      \"command\": \"c\"\n    }"
            )
        );
        assert!(out.ends_with("\"alpha\": [\n    3,\n    1\n  ]\n}"));
        let order: Vec<_> = ["\"old\"", "\"keep\"", "\"new\"", "\"alpha\""]
            .iter()
            .map(|k| out.find(k).unwrap())
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{out}");
        assert!(out.contains("\"u2\""));
        assert_eq!(
            String::from_utf8(claude_json_with("", &[(&new, &v2)]).unwrap()).unwrap(),
            "{\n  \"mcpServers\": {\n    \"new\": {\n      \"command\": \"n\",\n      \"type\": \"stdio\"\n    }\n  }\n}"
        );
        assert!(claude_json_with("[1]", &[]).is_err());
        assert!(claude_json_with(r#"{"mcpServers": 3}"#, &[]).is_err());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mx-sync-{tag}-{}", crate::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_write_made_while_rewriting_is_kept() {
        let dir = temp_dir("race");
        let path = dir.join("cfg.json");
        std::fs::write(&path, r#"{"a": 1}"#).unwrap();
        let mut calls = 0;
        rewrite_guarded(&path, true, |raw| {
            calls += 1;
            if calls == 1 {
                // Another program writes between our read and our rename.
                std::fs::write(&path, r#"{"a": 1, "cli": true}"#).unwrap();
            }
            let mut doc: OJson = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            doc.set("ours", OJson::Bool(true));
            serde_json::to_vec(&doc).map_err(|e| e.to_string())
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"a":1,"cli":true,"ours":true}"#
        );
        // The lock is released, and no temp file is left behind.
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("cfg.json")]);
        // A file that never stops changing is an error, not a lost write.
        let err = rewrite_guarded(&path, false, |raw| {
            std::fs::write(&path, format!("{raw} ")).unwrap();
            Ok(b"{}".to_vec())
        })
        .unwrap_err();
        assert!(err.message().contains("kept changing"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_lock_is_waited_for_and_a_stale_one_is_taken_over() {
        let dir = temp_dir("lock");
        let path = dir.join("cfg.json");
        let lock = dir.join("cfg.json.lock");
        // Held by someone else, released 300 ms later.
        std::fs::create_dir(&lock).unwrap();
        let l2 = lock.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            std::fs::remove_dir(&l2).unwrap();
        });
        let started = std::time::Instant::now();
        rewrite_guarded(&path, true, |_| Ok(b"{}".to_vec())).unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(250));
        t.join().unwrap();
        assert!(!lock.exists());
        // Left over from a program that died: taken over at once.
        std::fs::create_dir(&lock).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::open(&lock)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let started = std::time::Instant::now();
        rewrite_guarded(&path, true, |_| Ok(b"{\"b\":1}".to_vec())).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"b\":1}");
        assert!(!lock.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
