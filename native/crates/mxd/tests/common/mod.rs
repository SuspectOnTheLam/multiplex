//! Test harness: a real `multiplexd` process on a temp data dir, a temp git
//! repo, and the sidecar in scripted fake mode (`MX_AGENT_SCRIPT`).
#![allow(dead_code)]

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use mx_proto::local::{ClientKind, HelloResult, SessionSendResult, StateGetResult};
use mx_proto::{
    ChatItem, ErrorObject, Interaction, InteractionStatus, Session, SessionStatus, Workspace,
    WorkspaceState,
};
use mxd::client::{Client, ClientError};
use serde_json::{Value, json};

/// The scripted agent every test uses. Turns are picked by keywords in the
/// prompt (`t:<name>`), never anchored, because the first message carries
/// the system instruction.
pub const SCRIPT: &str = r##"{
  "complete": "Scripted title",
  "turns": [
    {"match": "t:plain", "steps": [
      {"thinking": "Let me think."},
      {"assistant": "Hello from the agent."},
      {"result": {"costUsd": 0.01}}
    ]},
    {"match": "t:bash", "steps": [
      {"assistant": "I'll run the tests."},
      {"tool": {"name": "Bash", "input": {"command": "npm test", "description": "Run tests"},
        "permission": "ask",
        "suggestions": [{"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "npm test:*"}], "behavior": "allow", "destination": "localSettings"}],
        "result": "12 passing",
        "ifAllowed": [{"assistant": "Tests pass."}],
        "ifDenied": [{"assistant": "Skipped the tests."}]}}
    ]},
    {"match": "t:edit", "steps": [
      {"tool": {"name": "Write", "input": {"file_path": "notes.txt", "content": "hi"}, "result": "written",
        "ifAllowed": [{"assistant": "Wrote notes."}],
        "ifDenied": [{"assistant": "Did not write."}]}}
    ]},
    {"match": "t:question", "steps": [
      {"tool": {"name": "AskUserQuestion", "input": {"questions": [{"question": "Which color?", "header": "Color", "multiSelect": false,
        "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}]}]},
        "ifAllowed": [{"assistant": "Noted your choice."}],
        "ifDenied": [{"assistant": "No answer."}]}}
    ]},
    {"match": "t:plan", "steps": [
      {"tool": {"name": "ExitPlanMode", "input": {"plan": "# Add a feature\n\n1. Write the code\n2. Test it"},
        "ifAllowed": [{"assistant": "Implementing the plan."}],
        "ifDenied": [{"assistant": "Plan dropped."}]}}
    ]},
    {"match": "t:steer", "steps": [
      {"assistant": "Working on it."},
      {"waitForSteer": {"timeoutMs": 15000}},
      {"assistant": "Got your follow-up."},
      {"result": {"text": "Done with the follow-up."}}
    ]},
    {"match": "t:slow", "steps": [
      {"assistant": "Starting a slow task."},
      {"sleep": 1500},
      {"assistant": "Slow task done."}
    ]},
    {"match": "t:hold", "steps": [
      {"assistant": "I need to build."},
      {"tool": {"name": "Bash", "input": {"command": "make build"}, "permission": "ask", "result": "built",
        "ifAllowed": [{"assistant": "Built."}],
        "ifDenied": [{"assistant": "Not built."}]}}
    ]},
    {"match": "t:crash", "steps": [{"assistant": "About to crash."}, {"fail": "scripted crash"}]},
    {"match": "t:fail", "steps": [{"result": {"subtype": "error_max_turns", "errors": ["Reached the turn limit"]}}]}
  ],
  "fallback": {"steps": [{"assistant": "OK"}]}
}"##;

pub const WAIT: Duration = Duration::from_secs(30);

pub fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_multiplexd"))
}

pub fn agent_path() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../sidecar/dist/mx-agent"
    ))
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A temp repo with one commit, an ignored `.env` and a `.gitignore`.
pub fn make_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("README.md"), "# demo\n\noriginal line\n").unwrap();
    std::fs::write(dir.join(".gitignore"), ".env\nout/\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
    std::fs::write(dir.join(".env"), "SECRET=42\n").unwrap();
}

pub struct TestEnv {
    pub tmp: tempfile::TempDir,
    pub data: PathBuf,
    pub repo: PathBuf,
    pub root: PathBuf,
    pub script: PathBuf,
    /// The real agent (no scripted fake).
    pub live: bool,
    pub extra_env: Vec<(String, String)>,
    child: Option<Child>,
    pub client: Client,
    pub hello: HelloResult,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            unsafe {
                libc::kill(c.id() as i32, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = c.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn spawn_daemon(
    data: &Path,
    script: Option<&Path>,
    tmp: &Path,
    extra: &[(String, String)],
) -> Child {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(tmp.join("daemon.stderr"))
        .unwrap();
    let mut cmd = Command::new(bin());
    cmd.arg("serve")
        .arg("--data-dir")
        .arg(data)
        .env("MX_AGENT_PATH", agent_path())
        .env("MULTIPLEX_INTERNAL_SKIP_SHELL_ENV", "1")
        .env("MULTIPLEX_INTERNAL_SECRETS_FILE", tmp.join("secrets.json"))
        .env("MULTIPLEX_IDLE_EXIT_SECS", "3600")
        .env("MULTIPLEX_API_URL", "http://127.0.0.1:9")
        .env("MULTIPLEX_LOG", "info,mxd=debug")
        // Never the user's real gh: tests that need one point this at a fake.
        .env("MULTIPLEX_GH_PATH", "/nonexistent/multiplex-test/gh")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    match script {
        Some(s) => {
            cmd.env("MX_AGENT_SCRIPT", s);
        }
        None => {
            cmd.env_remove("MX_AGENT_SCRIPT");
        }
    }
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd.spawn().expect("multiplexd starts")
}

async fn connect(data: &Path) -> (Client, HelloResult) {
    let socket = data.join("multiplexd.sock");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(c) = Client::connect(&socket).await
            && let Ok(h) = c.hello(ClientKind::Test, "integration test").await
        {
            return (c, h);
        }
        assert!(Instant::now() < deadline, "multiplexd did not come up");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl TestEnv {
    pub async fn start() -> TestEnv {
        Self::start_with(SCRIPT, Vec::new()).await
    }

    pub async fn start_with(script_json: &str, extra_env: Vec<(String, String)>) -> TestEnv {
        Self::start_full(script_json, extra_env, false).await
    }

    /// The real sidecar and Claude (costs money; `MX_LIVE=1` tests only).
    pub async fn start_live(extra_env: Vec<(String, String)>) -> TestEnv {
        Self::start_full("", extra_env, true).await
    }

    async fn start_full(
        script_json: &str,
        extra_env: Vec<(String, String)>,
        live: bool,
    ) -> TestEnv {
        assert!(
            agent_path().is_file(),
            "build the sidecar first: cd sidecar && bun run build ({})",
            agent_path().display()
        );
        // A short path: Unix socket paths are limited to 104 bytes.
        let tmp = tempfile::Builder::new()
            .prefix("mxd")
            .tempdir_in("/tmp")
            .unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let data = base.join("data");
        let repo = base.join("repos").join("demo");
        let root = base.join("ws");
        let script = base.join("script.json");
        std::fs::write(&script, script_json).unwrap();
        make_repo(&repo);
        let child = spawn_daemon(
            &data,
            (!live).then_some(script.as_path()),
            &base,
            &extra_env,
        );
        let (client, hello) = connect(&data).await;
        let env = TestEnv {
            tmp,
            data,
            repo,
            root,
            script,
            live,
            extra_env,
            child: Some(child),
            client,
            hello,
        };
        env.call(
            "settings.update",
            json!({"workspacesRoot": env.root.to_string_lossy()}),
        )
        .await;
        env
    }

    pub fn base(&self) -> PathBuf {
        std::fs::canonicalize(self.tmp.path()).unwrap()
    }

    /// Stops the daemon abruptly (SIGKILL), as a crash would.
    pub fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Waits up to `wait` for the daemon to exit on its own; true if it did.
    pub fn wait_exit(&mut self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            match self.child.as_mut().map(|c| c.try_wait()) {
                Some(Ok(Some(_))) | None => {
                    self.child = None;
                    return true;
                }
                _ => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        false
    }

    /// Stops the daemon cleanly (SIGTERM, as on logout or `kill`) and waits.
    pub fn terminate(&mut self) {
        if let Some(mut c) = self.child.take() {
            unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
            let _ = c.wait();
        }
    }

    /// Stops the daemon with SIGTERM, then starts it again and reconnects.
    pub async fn restart_graceful(&mut self) {
        self.terminate();
        self.restart().await;
    }

    /// Starts the daemon again and reconnects.
    pub async fn restart(&mut self) {
        self.kill();
        // The sidecar of the killed daemon exits on stdin EOF.
        let script = (!self.live).then(|| self.script.clone());
        let child = spawn_daemon(&self.data, script.as_deref(), &self.base(), &self.extra_env);
        self.child = Some(child);
        let (c, h) = connect(&self.data).await;
        self.client = c;
        self.hello = h;
    }

    pub fn daemon_log(&self) -> String {
        let a = std::fs::read_to_string(self.base().join("daemon.stderr")).unwrap_or_default();
        let tail: Vec<&str> = a.lines().rev().take(60).collect();
        tail.into_iter().rev().collect::<Vec<_>>().join("\n")
    }

    pub async fn call(&self, method: &str, params: Value) -> Value {
        match self.client.call_value(method, params.clone()).await {
            Ok(v) => v,
            Err(e) => panic!(
                "{method} {params} failed: {e:?}\n--- daemon log ---\n{}",
                self.daemon_log()
            ),
        }
    }

    pub async fn call_err(&self, method: &str, params: Value) -> ErrorObject {
        match self.client.call_value(method, params.clone()).await {
            Ok(v) => panic!("{method} {params} unexpectedly succeeded: {v}"),
            Err(ClientError::Rpc(e)) => e,
            Err(e) => panic!("{method}: {e:?}"),
        }
    }

    /// Polls `f` until it yields a value (30 s).
    pub async fn until<T, F, Fut>(&self, what: &str, f: F) -> T
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Option<T>>,
    {
        self.until_for(what, WAIT, f).await
    }

    pub async fn until_for<T, F, Fut>(&self, what: &str, wait: Duration, mut f: F) -> T
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Option<T>>,
    {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(v) = f().await {
                return v;
            }
            if Instant::now() > deadline {
                panic!(
                    "timed out waiting for {what}\n--- daemon log ---\n{}",
                    self.daemon_log()
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn state(&self) -> StateGetResult {
        serde_json::from_value(self.call("state.get", json!({})).await).unwrap()
    }

    pub async fn repo_id(&self) -> String {
        let v = self
            .call("repo.add", json!({"path": self.repo.to_string_lossy()}))
            .await;
        v["id"].as_str().unwrap().to_owned()
    }

    pub async fn workspace(&self, id: &str) -> Workspace {
        self.state()
            .await
            .workspaces
            .into_iter()
            .find(|w| w.id == id)
            .expect("workspace exists")
    }

    pub async fn session(&self, id: &str) -> Session {
        self.state()
            .await
            .sessions
            .into_iter()
            .find(|s| s.id == id)
            .expect("session exists")
    }

    pub async fn wait_ws_state(&self, id: &str, state: WorkspaceState) -> Workspace {
        self.until(&format!("workspace {id} {state:?}"), || async {
            let w = self.workspace(id).await;
            if w.state == WorkspaceState::Failed && state != WorkspaceState::Failed {
                panic!("workspace failed: {:?}\n{}", w.failure, self.daemon_log());
            }
            (w.state == state).then_some(w)
        })
        .await
    }

    /// A ready workspace (no task) and a session in it.
    pub async fn ready_session(&self) -> (Workspace, String) {
        let repo = self.repo_id().await;
        let ws = self.call("workspace.create", json!({"repoId": repo})).await;
        let wid = ws["id"].as_str().unwrap().to_owned();
        let ws = self.wait_ws_state(&wid, WorkspaceState::Ready).await;
        let s = self
            .call("session.create", json!({"workspaceId": wid}))
            .await;
        (ws, s["id"].as_str().unwrap().to_owned())
    }

    pub async fn send(&self, sid: &str, text: &str, mode: Option<&str>) -> SessionSendResult {
        let mut p = json!({"sessionId": sid, "text": text, "clientMessageId": mxd::new_id()});
        if let Some(m) = mode {
            p["mode"] = json!(m);
        }
        serde_json::from_value(self.call("session.send", p).await).unwrap()
    }

    pub async fn items(&self, sid: &str) -> Vec<ChatItem> {
        let v = self
            .call("session.items", json!({"sessionId": sid, "limit": 2000}))
            .await;
        serde_json::from_value(v["items"].clone()).unwrap()
    }

    pub async fn turns(&self, sid: &str) -> Vec<ChatItem> {
        self.items(sid)
            .await
            .into_iter()
            .filter(|i| matches!(i, ChatItem::Turn { .. }))
            .collect()
    }

    /// Waits until the session is `status` (and stays so for a moment).
    pub async fn wait_status(&self, sid: &str, status: SessionStatus) -> Session {
        self.until(&format!("session {sid} {status:?}"), || async {
            let s = self.session(sid).await;
            (s.status == status).then_some(s)
        })
        .await
    }

    /// Waits for `n` turn items and an idle session.
    pub async fn wait_turns(&self, sid: &str, n: usize) -> Vec<ChatItem> {
        self.until(&format!("{n} turn(s) in {sid}"), || async {
            let turns = self.turns(sid).await;
            let s = self.session(sid).await;
            (turns.len() >= n && matches!(s.status, SessionStatus::Idle | SessionStatus::Error))
                .then_some(turns)
        })
        .await
    }

    /// The newest pending interaction.
    pub async fn pending(&self, sid: &str) -> (String, Interaction) {
        self.until("a pending interaction", || async {
            self.items(sid)
                .await
                .into_iter()
                .rev()
                .find_map(|i| match i {
                    ChatItem::Interaction {
                        id,
                        interaction,
                        status: InteractionStatus::Pending,
                        ..
                    } => Some((id, interaction)),
                    _ => None,
                })
        })
        .await
    }

    pub async fn resolve(&self, sid: &str, iid: &str, decision: &str, extra: Value) -> Value {
        let mut p = json!({"sessionId": sid, "interactionId": iid, "decision": decision});
        if let Value::Object(m) = extra {
            for (k, v) in m {
                p[k] = v;
            }
        }
        self.call("session.resolve", p).await
    }

    pub fn assistant_texts(items: &[ChatItem]) -> Vec<String> {
        items
            .iter()
            .filter_map(|i| match i {
                ChatItem::Assistant { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }
}
