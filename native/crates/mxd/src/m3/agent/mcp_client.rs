//! A minimal MCP client for `mcp.test` and the MCP status preview:
//! `initialize`, `notifications/initialized` and `tools/list` over
//! Streamable HTTP, the older HTTP+SSE transport, or a local (stdio) server
//! process. It only counts tools; sessions talk to servers through the SDK.

use std::collections::BTreeMap;
use std::time::Duration;

use mx_proto::m3::agent::McpTransport;
use serde_json::{Value, json};

const PROTOCOL_VERSION: &str = "2025-06-18";
const TIMEOUT: Duration = Duration::from_secs(20);
/// `tools/list` pages followed at most.
const MAX_PAGES: usize = 20;

/// Why a probe failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    /// 401: the server wants (new) credentials. `resource_metadata` is the
    /// `WWW-Authenticate` hint, when given.
    Unauthorized {
        resource_metadata: Option<String>,
    },
    Failed(String),
}

impl ProbeError {
    pub fn message(&self) -> String {
        match self {
            ProbeError::Unauthorized { .. } => "The server asked to sign in again.".to_owned(),
            ProbeError::Failed(m) => m.clone(),
        }
    }
}

/// Connects, lists the tools and returns how many there are.
pub async fn probe(
    url: &str,
    transport: McpTransport,
    headers: &BTreeMap<String, String>,
) -> Result<u32, ProbeError> {
    let client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| ProbeError::Failed(e.to_string()))?;
    let fut = async {
        match transport {
            McpTransport::Http => probe_http(&client, url, headers).await,
            McpTransport::Sse => probe_sse(&client, url, headers).await,
        }
    };
    tokio::time::timeout(TIMEOUT, fut)
        .await
        .unwrap_or_else(|_| {
            Err(ProbeError::Failed(
                "The server didn't answer in time.".into(),
            ))
        })
}

fn initialize() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": {"name": "Multiplex", "version": crate::VERSION}
    }})
}

fn tools_list(id: u64, cursor: Option<&str>) -> Value {
    let params = match cursor {
        Some(c) => json!({"cursor": c}),
        None => json!({}),
    };
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/list", "params": params})
}

/// The `resource_metadata` parameter of a `WWW-Authenticate: Bearer` header.
pub fn resource_metadata_hint(www_authenticate: &str) -> Option<String> {
    let i = www_authenticate.find("resource_metadata=")?;
    let rest = &www_authenticate[i + "resource_metadata=".len()..];
    let v = if let Some(q) = rest.strip_prefix('"') {
        q.split('"').next()?
    } else {
        rest.split([',', ' ']).next()?
    };
    (!v.is_empty()).then(|| v.to_owned())
}

fn unauthorized(r: &reqwest::Response) -> ProbeError {
    ProbeError::Unauthorized {
        resource_metadata: r
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .and_then(resource_metadata_hint),
    }
}

fn with_headers(
    mut req: reqwest::RequestBuilder,
    headers: &BTreeMap<String, String>,
) -> reqwest::RequestBuilder {
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    req
}

/// The JSON-RPC answer with `id` in a body that is JSON or an SSE stream.
fn answer_in(body: &str, content_type: &str, id: u64) -> Option<Value> {
    if content_type.contains("text/event-stream") {
        for data in sse_data(body) {
            if let Ok(v) = serde_json::from_str::<Value>(&data)
                && v.get("id").and_then(Value::as_u64) == Some(id)
            {
                return Some(v);
            }
        }
        None
    } else {
        let v: Value = serde_json::from_str(body).ok()?;
        match v {
            Value::Array(items) => items
                .into_iter()
                .find(|m| m.get("id").and_then(Value::as_u64) == Some(id)),
            v => Some(v),
        }
    }
}

/// The `data` payloads of the events of an SSE body.
fn sse_data(body: &str) -> Vec<String> {
    sse_events(body)
        .into_iter()
        .filter(|(event, _)| event.is_empty() || event == "message")
        .map(|(_, d)| d)
        .collect()
}

/// `(event, data)` of each complete event in an SSE body.
fn sse_events(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut event = String::new();
    let mut data: Vec<&str> = Vec::new();
    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                out.push((std::mem::take(&mut event), data.join("\n")));
            }
            event.clear();
            data.clear();
        } else if let Some(v) = line.strip_prefix("data:") {
            data.push(v.strip_prefix(' ').unwrap_or(v));
        } else if let Some(v) = line.strip_prefix("event:") {
            event = v.trim().to_owned();
        }
    }
    out
}

fn rpc_result(v: Value) -> Result<Value, ProbeError> {
    if let Some(e) = v.get("error") {
        let msg = e
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(ProbeError::Failed(format!("The server answered: {msg}")));
    }
    v.get("result")
        .cloned()
        .ok_or_else(|| ProbeError::Failed("The server sent no result.".into()))
}

async fn post(
    client: &reqwest::Client,
    url: &str,
    headers: &BTreeMap<String, String>,
    session: Option<&str>,
    body: &Value,
    id: Option<u64>,
) -> Result<(Option<Value>, Option<String>), ProbeError> {
    let mut req = with_headers(client.post(url), headers)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .json(body);
    if let Some(s) = session {
        req = req.header("mcp-session-id", s);
    }
    let r = req
        .send()
        .await
        .map_err(|e| ProbeError::Failed(connect_error(&e)))?;
    if r.status().as_u16() == 401 {
        return Err(unauthorized(&r));
    }
    if !r.status().is_success() {
        return Err(ProbeError::Failed(format!(
            "The server answered {}.",
            r.status()
        )));
    }
    let session = r
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let Some(id) = id else {
        return Ok((None, session));
    };
    let ct = r
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = read_until_answer(r, &ct, id).await?;
    let answer = answer_in(&body, &ct, id)
        .ok_or_else(|| ProbeError::Failed("The server's answer wasn't MCP.".into()))?;
    Ok((Some(rpc_result(answer)?), session))
}

/// Reads a body; an SSE body only until the answer arrives (the stream may
/// stay open).
async fn read_until_answer(
    mut r: reqwest::Response,
    ct: &str,
    id: u64,
) -> Result<String, ProbeError> {
    let mut buf = Vec::new();
    while let Some(chunk) = r
        .chunk()
        .await
        .map_err(|e| ProbeError::Failed(connect_error(&e)))?
    {
        buf.extend_from_slice(&chunk);
        if buf.len() > 8 * 1024 * 1024 {
            return Err(ProbeError::Failed(
                "The server's answer is too large.".into(),
            ));
        }
        if ct.contains("text/event-stream")
            && answer_in(&String::from_utf8_lossy(&buf), ct, id).is_some()
        {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn connect_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "The server didn't answer in time.".to_owned()
    } else if e.is_connect() {
        "Couldn't connect to the server.".to_owned()
    } else {
        format!("The request failed: {e}")
    }
}

fn count_tools(result: &Value) -> (u32, Option<String>) {
    let n = result
        .get("tools")
        .and_then(Value::as_array)
        .map_or(0, |t| t.len() as u32);
    let next = result
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (n, next)
}

async fn probe_http(
    client: &reqwest::Client,
    url: &str,
    headers: &BTreeMap<String, String>,
) -> Result<u32, ProbeError> {
    let (_, session) = post(client, url, headers, None, &initialize(), Some(1)).await?;
    let s = session.as_deref();
    let _ = post(
        client,
        url,
        headers,
        s,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        None,
    )
    .await;
    let mut total = 0;
    let mut cursor: Option<String> = None;
    for page in 0..MAX_PAGES {
        let id = 2 + page as u64;
        let (result, _) = post(
            client,
            url,
            headers,
            s,
            &tools_list(id, cursor.as_deref()),
            Some(id),
        )
        .await?;
        let (n, next) = count_tools(&result.unwrap_or_default());
        total += n;
        match next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    if let Some(s) = s {
        let _ = with_headers(client.delete(url), headers)
            .header("mcp-session-id", s)
            .send()
            .await;
    }
    Ok(total)
}

/// Events of an open SSE response, one at a time.
struct SseReader {
    resp: reqwest::Response,
    buf: String,
    seen: usize,
}

impl SseReader {
    async fn next(&mut self) -> Result<(String, String), ProbeError> {
        loop {
            let events = sse_events(&self.buf);
            if events.len() > self.seen {
                self.seen += 1;
                return Ok(events[self.seen - 1].clone());
            }
            match self
                .resp
                .chunk()
                .await
                .map_err(|e| ProbeError::Failed(connect_error(&e)))?
            {
                Some(c) => self.buf.push_str(&String::from_utf8_lossy(&c)),
                None => return Err(ProbeError::Failed("The server closed the stream.".into())),
            }
        }
    }
}

/// The older HTTP+SSE transport: a GET event stream announces the POST
/// endpoint (`event: endpoint`), and answers arrive on the stream.
async fn probe_sse(
    client: &reqwest::Client,
    url: &str,
    headers: &BTreeMap<String, String>,
) -> Result<u32, ProbeError> {
    let resp = with_headers(client.get(url), headers)
        .header("accept", "text/event-stream")
        .send()
        .await
        .map_err(|e| ProbeError::Failed(connect_error(&e)))?;
    if resp.status().as_u16() == 401 {
        return Err(unauthorized(&resp));
    }
    if !resp.status().is_success() {
        return Err(ProbeError::Failed(format!(
            "The server answered {}.",
            resp.status()
        )));
    }
    let base = url::Url::parse(url).map_err(|e| ProbeError::Failed(e.to_string()))?;
    let mut stream = SseReader {
        resp,
        buf: String::new(),
        seen: 0,
    };
    let endpoint = loop {
        let (event, data) = stream.next().await?;
        if event == "endpoint" {
            break base
                .join(data.trim())
                .map_err(|e| ProbeError::Failed(e.to_string()))?;
        }
    };
    let send = |body: Value| {
        with_headers(client.post(endpoint.clone()), headers)
            .header("content-type", "application/json")
            .json(&body)
            .send()
    };
    let check = |r: Result<reqwest::Response, reqwest::Error>| -> Result<(), ProbeError> {
        let r = r.map_err(|e| ProbeError::Failed(connect_error(&e)))?;
        if r.status().as_u16() == 401 {
            return Err(unauthorized(&r));
        }
        if !r.status().is_success() {
            return Err(ProbeError::Failed(format!(
                "The server answered {}.",
                r.status()
            )));
        }
        Ok(())
    };
    check(send(initialize()).await)?;
    loop {
        let (_, data) = stream.next().await?;
        if let Ok(v) = serde_json::from_str::<Value>(&data)
            && v.get("id").and_then(Value::as_u64) == Some(1)
        {
            rpc_result(v)?;
            break;
        }
    }
    check(send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await)?;
    let mut total = 0;
    let mut cursor: Option<String> = None;
    for page in 0..MAX_PAGES {
        let id = 2 + page as u64;
        check(send(tools_list(id, cursor.as_deref())).await)?;
        let result = loop {
            let (_, data) = stream.next().await?;
            if let Ok(v) = serde_json::from_str::<Value>(&data)
                && v.get("id").and_then(Value::as_u64) == Some(id)
            {
                break rpc_result(v)?;
            }
        };
        let (n, next) = count_tools(&result);
        total += n;
        match next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    Ok(total)
}

// ---- stdio ---------------------------------------------------------------------------

/// The last line a stdio server wrote to stderr, for the error message.
const STDERR_KEEP: usize = 4096;

/// Starts a local (stdio) MCP server, lists its tools, and stops it (with
/// its process group). `env` is the whole environment of the process.
pub async fn probe_stdio(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    cwd: &std::path::Path,
) -> Result<u32, ProbeError> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    let mut child = cmd.spawn().map_err(|e| {
        ProbeError::Failed(if e.kind() == std::io::ErrorKind::NotFound {
            format!("{command} wasn't found.")
        } else {
            format!("{command} couldn't start: {e}")
        })
    })?;
    let pid = child.id();
    let stderr = child.stderr.take().map(|mut err| {
        tokio::spawn(async move {
            let mut kept: Vec<u8> = Vec::new();
            let mut buf = [0u8; 1024];
            while let Ok(n) = err.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                kept.extend_from_slice(&buf[..n]);
                if kept.len() > STDERR_KEEP {
                    kept.drain(..kept.len() - STDERR_KEEP);
                }
            }
            kept
        })
    });
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(ProbeError::Failed(
            "The server's pipes weren't open.".into(),
        ));
    };
    let mut talk = StdioTalk {
        stdin,
        lines: tokio::io::BufReader::new(stdout),
    };
    let r = tokio::time::timeout(TIMEOUT, talk.count()).await;
    drop(talk);
    // Stop the server and anything it started (npx, uvx, …).
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        // SAFETY: signals our own child's process group.
        unsafe {
            libc::killpg(pid, libc::SIGTERM);
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        // SAFETY: as above; a no-op when the group is gone.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
    match r {
        Ok(Ok(n)) => Ok(n),
        Err(_) => Err(ProbeError::Failed(
            "The server didn't answer in time.".into(),
        )),
        Ok(Err(StdioError::Closed)) => {
            let said = match stderr {
                Some(t) => tokio::time::timeout(Duration::from_secs(1), t)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            Err(ProbeError::Failed(exited_message(&said)))
        }
        Ok(Err(StdioError::Probe(e))) => Err(e),
    }
}

enum StdioError {
    /// The server closed its output (it exited).
    Closed,
    Probe(ProbeError),
}

impl From<ProbeError> for StdioError {
    fn from(e: ProbeError) -> Self {
        StdioError::Probe(e)
    }
}

struct StdioTalk {
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::BufReader<tokio::process::ChildStdout>,
}

impl StdioTalk {
    async fn send(&mut self, v: &Value) -> Result<(), StdioError> {
        use tokio::io::AsyncWriteExt;
        let mut line = v.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|_| StdioError::Closed)?;
        self.stdin.flush().await.map_err(|_| StdioError::Closed)
    }

    /// Reads messages until the answer to `id`, answering the server's own
    /// requests (`ping`; anything else is "method not found").
    async fn answer(&mut self, id: u64) -> Result<Value, StdioError> {
        use tokio::io::AsyncBufReadExt;
        loop {
            let mut line = String::new();
            let n = self
                .lines
                .read_line(&mut line)
                .await
                .map_err(|_| StdioError::Closed)?;
            if n == 0 {
                return Err(StdioError::Closed);
            }
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue; // a log line on stdout
            };
            if let (Some(method), Some(req_id)) =
                (v.get("method").and_then(Value::as_str), v.get("id"))
            {
                let reply = if method == "ping" {
                    json!({"jsonrpc": "2.0", "id": req_id, "result": {}})
                } else {
                    json!({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": "Method not found"}})
                };
                self.send(&reply).await?;
                continue;
            }
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                return Ok(rpc_result(v)?);
            }
        }
    }

    async fn count(&mut self) -> Result<u32, StdioError> {
        self.send(&initialize()).await?;
        self.answer(1).await?;
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await?;
        let mut total = 0;
        let mut cursor: Option<String> = None;
        for page in 0..MAX_PAGES {
            let id = 2 + page as u64;
            self.send(&tools_list(id, cursor.as_deref())).await?;
            let (n, next) = count_tools(&self.answer(id).await?);
            total += n;
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        Ok(total)
    }
}

/// "The server exited", with the last thing it wrote to stderr.
fn exited_message(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    match text.lines().map(str::trim).rfind(|l| !l.is_empty()) {
        Some(last) => {
            let last: String = last.chars().take(200).collect();
            format!("The server exited: {last}")
        }
        None => "The server exited before it answered.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn www_authenticate_hint() {
        assert_eq!(
            resource_metadata_hint(
                r#"Bearer realm="x", resource_metadata="https://a.example/.well-known/oauth-protected-resource""#
            )
            .as_deref(),
            Some("https://a.example/.well-known/oauth-protected-resource")
        );
        assert_eq!(
            resource_metadata_hint("Bearer resource_metadata=https://b.example/m, error=x")
                .as_deref(),
            Some("https://b.example/m")
        );
        assert_eq!(resource_metadata_hint("Bearer realm=x"), None);
    }

    #[test]
    fn answers_in_json_and_sse() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"tools\":[{},{}]}}\n\n";
        let v = answer_in(sse, "text/event-stream", 3).unwrap();
        assert_eq!(count_tools(&rpc_result(v).unwrap()).0, 2);
        assert!(answer_in(sse, "text/event-stream", 4).is_none());
        let json = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        assert!(answer_in(json, "application/json", 1).is_some());
        let err = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"nope"}}"#;
        assert!(rpc_result(answer_in(err, "application/json", 1).unwrap()).is_err());
    }

    #[test]
    fn sse_parsing() {
        let body =
            "event: endpoint\r\ndata: /messages?s=1\r\n\r\n: comment\ndata: a\ndata: b\n\npartial";
        let ev = sse_events(body);
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0], ("endpoint".into(), "/messages?s=1".into()));
        assert_eq!(ev[1], ("".into(), "a\nb".into()));
    }

    #[test]
    fn exit_messages() {
        assert_eq!(
            exited_message(b"starting\nError: missing API key\n\n"),
            "The server exited: Error: missing API key"
        );
        assert_eq!(exited_message(b""), "The server exited before it answered.");
    }

    fn script(dir: &std::path::Path, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("server.sh");
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn path_env() -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        env
    }

    #[tokio::test]
    async fn stdio_counts_tools_across_pages() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = script(
            dir.path(),
            r#"#!/bin/sh
echo "not json: a log line"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"f","version":"1"}}}';;
    *'"cursor":"p2"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"tools\":[{\"name\":\"c\"}]}}";;
    *'"tools/list"'*) echo "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":99}"; echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"tools\":[{\"name\":\"a\"},{\"name\":\"b\"}],\"nextCursor\":\"p2\"}}";;
  esac
done
"#,
        );
        let n = probe_stdio(&cmd, &[], &path_env(), dir.path())
            .await
            .unwrap();
        assert_eq!(n, 3);
    }

    #[tokio::test]
    async fn stdio_failures_say_why() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = script(
            dir.path(),
            "#!/bin/sh\necho 'Error: no token set' >&2\nexit 1\n",
        );
        let e = probe_stdio(&cmd, &[], &path_env(), dir.path())
            .await
            .unwrap_err();
        assert_eq!(
            e,
            ProbeError::Failed("The server exited: Error: no token set".into())
        );
        let e = probe_stdio("/nonexistent/mx-mcp", &[], &path_env(), dir.path())
            .await
            .unwrap_err();
        assert_eq!(
            e,
            ProbeError::Failed("/nonexistent/mx-mcp wasn't found.".into())
        );
    }
}
