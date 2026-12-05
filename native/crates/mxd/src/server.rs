//! The local API server (§2): a 0600 Unix socket with a peer-UID check,
//! newline-delimited JSON-RPC, `hello` first, every §2.5 method, and
//! subscriptions.
//!
//! M3 (m3-parity §4.3): a thin router. Methods owned by a workstream live in
//! its module (`m3::<area>`, `session::api`, `workspace`); anything this
//! file does not route falls through to [`crate::m3::dispatch`], then
//! [`crate::m4::dispatch`], then -32601.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use mx_proto::local::*;
use mx_proto::rpc::FrameDecoder;
use mx_proto::{ErrorObject, Id, Message, Request, SettingsPatch, Topic};
use mx_store::Queries;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::hub::Client;
use crate::workspace;

/// Binds the socket (mode 0600). A stale socket file is replaced; the caller
/// holds the pidfile lock, so no other daemon owns it.
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if fs::symlink_metadata(path).is_ok() {
        fs::remove_file(path)?;
    }
    // Create it with a restrictive umask so it is never briefly world-usable.
    let old = unsafe { libc::umask(0o177) };
    let listener = UnixListener::bind(path);
    unsafe { libc::umask(old) };
    let listener = listener?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Accepts connections until shutdown.
pub async fn serve(d: Arc<Daemon>, listener: UnixListener) {
    let mut shutdown = d.shutdown_signal();
    loop {
        tokio::select! {
            r = listener.accept() => match r {
                Ok((stream, _)) => {
                    let d = d.clone();
                    tokio::spawn(async move { connection(d, stream).await });
                }
                Err(e) => {
                    tracing::warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            _ = shutdown.changed() => {
                if *shutdown.borrow() { return; }
            }
        }
    }
}

async fn connection(d: Arc<Daemon>, stream: UnixStream) {
    // Auth: the peer must run as our user (getpeereid).
    let me = unsafe { libc::geteuid() };
    match stream.peer_cred() {
        Ok(cred) if cred.uid() == me => {}
        Ok(cred) => {
            tracing::warn!("rejected a connection from uid {}", cred.uid());
            return;
        }
        Err(e) => {
            tracing::warn!("could not read peer credentials: {e}");
            return;
        }
    }
    serve_stream(d, stream).await;
}

/// The lane of a `session.*` call: its session (calls without a sessionId
/// share one lane of their own).
fn lane_key(req: &Request) -> String {
    req.params
        .as_ref()
        .and_then(|p| p.get("sessionId"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Serves one already-authenticated local-API connection (the Unix socket,
/// or a bridged relay connection) until it closes.
pub async fn serve_stream<S>(d: Arc<Daemon>, stream: S)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut rd, mut wr) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::unbounded_channel::<Arc<[u8]>>();
    let client = d.hub.register(tx);
    let writer = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if wr.write_all(&frame).await.is_err() {
                break;
            }
        }
        let _ = wr.shutdown().await;
    });
    // `session.*` calls run in order per session, each session on a lane of
    // its own: an interrupt never overtakes the send before it, but a slow
    // call (a send that has to start the agent) never holds up another
    // session's calls, nor keystrokes.
    let mut lanes: HashMap<String, mpsc::UnboundedSender<Request>> = HashMap::new();
    let mut lane_tasks = tokio::task::JoinSet::new();
    let mut dec = FrameDecoder::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut hello_done = false;
    'outer: loop {
        while let Some(line) = dec.next_line() {
            let msg = match line.map(|l| mx_proto::decode_frame(&l)) {
                Ok(Ok(m)) => m,
                Ok(Err(e)) => {
                    send_response(&client, e.id().cloned(), Err(e.to_error_object()));
                    continue;
                }
                Err(e) => {
                    send_response(&client, None, Err(e.to_error_object()));
                    continue;
                }
            };
            match msg {
                Message::Request(req) => {
                    if !hello_done {
                        if req.method != "hello" {
                            send_response(
                                &client,
                                Some(req.id.clone()),
                                Err(ApiError::invalid_state("send hello first").0),
                            );
                            continue;
                        }
                        let r = hello(&d, &client, &req).await;
                        hello_done = r.is_ok();
                        send_response(&client, Some(req.id), r.map_err(|e| e.0));
                        continue;
                    }
                    if req.method.starts_with("session.") && req.method != "session.items" {
                        let lane = lanes.entry(lane_key(&req)).or_insert_with(|| {
                            let (lane_tx, mut lane_rx) = mpsc::unbounded_channel::<Request>();
                            let (d, client) = (d.clone(), client.clone());
                            lane_tasks.spawn(async move {
                                while let Some(req) = lane_rx.recv().await {
                                    let id = req.id.clone();
                                    let r = dispatch(&d, &client, &req).await;
                                    send_response(&client, Some(id), r.map_err(|e| e.0));
                                }
                            });
                            lane_tx
                        });
                        let _ = lane.send(req);
                    } else if is_ordered(&req.method) {
                        // Keystrokes and subscriptions keep their order.
                        let id = req.id.clone();
                        let r = dispatch(&d, &client, &req).await;
                        send_response(&client, Some(id), r.map_err(|e| e.0));
                    } else {
                        let (d, client) = (d.clone(), client.clone());
                        tokio::spawn(async move {
                            let id = req.id.clone();
                            let r = dispatch(&d, &client, &req).await;
                            send_response(&client, Some(id), r.map_err(|e| e.0));
                        });
                    }
                }
                Message::Notification(_) => {}
                Message::Response(_) => {}
            }
        }
        match rd.read(&mut buf).await {
            Ok(0) | Err(_) => break 'outer,
            Ok(n) => dec.push(&buf[..n]),
        }
    }
    drop(lanes);
    // Calls already queued still finish (their effects matter even if the
    // answer cannot be delivered).
    while lane_tasks.join_next().await.is_some() {}
    crate::m3::unsubscribed(&d, &client, &client.topics());
    crate::m4::unsubscribed(&d, &client, &client.topics());
    d.hub.unregister(client.id);
    drop(client);
    writer.abort();
}

fn is_ordered(method: &str) -> bool {
    matches!(
        method,
        "pty.write" | "pty.resize" | "pty.ack" | "subscribe" | "unsubscribe" | "pty.attach"
    )
}

fn send_response(client: &Client, id: Option<Id>, result: Result<Value, ErrorObject>) {
    let frame = match (&id, result) {
        (Some(id), Ok(v)) => mx_proto::encode_result(id, &v),
        (id, Err(e)) => mx_proto::encode_error(id.as_ref(), &e),
        (None, Ok(_)) => return,
    };
    match frame {
        Ok(f) => {
            client.send(Arc::from(f));
        }
        Err(e) => tracing::error!("could not encode a response: {e}"),
    }
}

async fn hello(d: &Daemon, client: &Client, req: &Request) -> ApiResult<Value> {
    let p: HelloParams = req.parse_params()?;
    if !mx_proto::protocol_compatible(&p.protocol, mx_proto::PROTOCOL_LOCAL) {
        return Err(ApiError::invalid_state(format!(
            "unsupported protocol {:?}; this daemon speaks {}",
            p.protocol,
            mx_proto::PROTOCOL_LOCAL
        )));
    }
    client.set_info(p.client);
    let sidecar = d.sidecar.health(Duration::from_secs(5)).await;
    to_value(HelloResult {
        protocol: mx_proto::PROTOCOL_LOCAL.to_owned(),
        daemon_version: crate::VERSION.to_owned(),
        data_dir: d.paths.data_dir.to_string_lossy().into_owned(),
        sidecar,
        features: features(d),
        build_id: Some(crate::BUILD_ID.to_owned()),
    })
}

/// `hello.features`: the M2 capabilities plus the M3 and M4 ones that work.
pub fn features(d: &Daemon) -> Vec<String> {
    let mut f = crate::m2::features();
    f.extend(crate::m3::features(d).into_iter().map(str::to_owned));
    f.extend(crate::m4::features(d).into_iter().map(str::to_owned));
    f
}

fn to_value<T: Serialize>(v: T) -> ApiResult<Value> {
    Ok(serde_json::to_value(v)?)
}

fn params<T: DeserializeOwned>(req: &Request) -> ApiResult<T> {
    Ok(req.parse_params()?)
}

/// Who resolves an interaction from this connection.
fn resolver(client: &Client) -> mx_proto::ResolvedBy {
    let info = client.info();
    mx_proto::ResolvedBy {
        client_kind: info
            .as_ref()
            .map(|i| i.kind.as_str().to_owned())
            .unwrap_or_else(|| "unknown".to_owned()),
        name: info.map(|i| i.name).unwrap_or_default(),
    }
}

/// Every method after `hello`.
pub async fn dispatch(d: &Arc<Daemon>, client: &Arc<Client>, req: &Request) -> ApiResult<Value> {
    match req.method.as_str() {
        "hello" => Err(ApiError::invalid_state("hello was already sent")),
        "state.get" => {
            let mut snapshot = d.store.read_async(|r| r.state_snapshot()).await?;
            // M3 panel: live-only Workspace.run / Workspace.spotlight.
            crate::m3::panel::decorate(d, &mut snapshot.workspaces);
            // M4 foundation: managed settings (cloud).
            crate::m4::cloud::apply_managed(d, &mut snapshot.settings);
            to_value(snapshot)
        }
        "settings.update" => {
            let patch: SettingsPatch = params(req)?;
            // M4 foundation: org-managed keys refuse changes (cloud).
            crate::m4::cloud::check_managed(d, &patch)?;
            if let Some(root) = &patch.workspaces_root {
                let p = crate::paths::expand_home(root);
                if !p.is_absolute() {
                    return Err(ApiError::invalid_params(
                        "workspacesRoot must be an absolute path",
                    ));
                }
            }
            let mut s = d
                .store
                .write_async(move |w| w.update_settings(&patch))
                .await?;
            d.state_changed();
            d.cloud.settings_changed();
            crate::m4::cloud::apply_managed(d, &mut s);
            to_value(s)
        }
        "workspace.create" => to_value(workspace::create(d, params(req)?).await?),
        "workspace.retry" => to_value(workspace::retry(d, &params::<IdParams>(req)?.id).await?),
        "workspace.archive" => to_value(crate::m3::lifecycle::archive(d, params(req)?).await?),
        "workspace.restore" => to_value(crate::m3::lifecycle::restore(d, params(req)?).await?),
        "session.items" => {
            let p: SessionItemsParams = params(req)?;
            let sid = p.session_id.clone();
            let items = d.store.read_async(move |r| r.session_items(&sid)).await?;
            to_value(mx_store::page_items(&items, p.before_index, p.limit))
        }
        "session.send" => {
            let p: SessionSendParams = params(req)?;
            let h = d.session(&p.session_id).await?;
            to_value(h.send(p).await?)
        }
        "session.cancelQueued" => {
            let p: SessionCancelQueuedParams = params(req)?;
            d.session(&p.session_id)
                .await?
                .cancel_queued(p.message_id)
                .await?;
            to_value(Empty {})
        }
        "session.interrupt" => {
            let p: SessionIdParams = params(req)?;
            d.session(&p.session_id).await?.interrupt().await?;
            to_value(Empty {})
        }
        "session.resolve" => {
            let p: SessionResolveParams = params(req)?;
            let h = d.session(&p.session_id).await?;
            // M3 chat: the result carries `handedOffSessionId`.
            to_value(h.resolve_m3(p, resolver(client)).await?)
        }
        "session.rollback" => {
            let p: SessionRollbackParams = params(req)?;
            let h = d.session(&p.session_id).await?;
            h.rollback(p.turn_id, p.restore_files).await?;
            to_value(Empty {})
        }
        "pty.open" => to_value(crate::pty::open(d, client, params(req)?).await?),
        "pty.attach" => {
            let p: PtyIdParams = params(req)?;
            to_value(crate::pty::attach(d, client, &p.pty_id)?)
        }
        "pty.list" => {
            let p: PtyListParams = params(req)?;
            to_value(crate::pty::list(d, &p))
        }
        "pty.write" => {
            let p: PtyWriteParams = params(req)?;
            crate::pty::write(d, &p)?;
            to_value(Empty {})
        }
        "pty.resize" => {
            let p: PtyResizeParams = params(req)?;
            d.ptys.resize(&p.pty_id, p.cols, p.rows)?;
            to_value(Empty {})
        }
        "pty.ack" => {
            let p: PtyAckParams = params(req)?;
            d.ptys.ack(&p.pty_id, p.bytes)?;
            to_value(Empty {})
        }
        "pty.close" => {
            let p: PtyIdParams = params(req)?;
            // M3 panel: also forgets restored terminals.
            crate::pty::close(d, client, &p.pty_id).await?;
            to_value(Empty {})
        }
        "subscribe" => {
            let p: TopicsParams = params(req)?;
            subscribe(d, client, &p.topics).await?;
            to_value(Empty {})
        }
        "unsubscribe" => {
            let p: TopicsParams = params(req)?;
            client.unsubscribe(&p.topics);
            for t in &p.topics {
                if let Topic::Pty(id) = t {
                    client.drop_pty_forwarder(id);
                }
            }
            crate::m3::unsubscribed(d, client, &p.topics);
            crate::m4::unsubscribed(d, client, &p.topics);
            to_value(Empty {})
        }
        "account.signInStart" => to_value(UrlResult {
            url: d.cloud.sign_in_start()?,
        }),
        "account.signInComplete" => {
            let p: SignInCompleteParams = params(req)?;
            to_value(d.cloud.sign_in_complete(&p.callback_url).await?)
        }
        "account.signOut" => {
            // M4 team: an offline heartbeat while the tokens still work.
            crate::m4::team::on_sign_out(d).await;
            d.cloud.sign_out().await?;
            to_value(Empty {})
        }
        // ---- M2 (§2.5 "M2 methods") ----
        "models.list" => {
            let p: ModelsListParams = params(req)?;
            to_value(crate::m2::models::list(d, p.refresh.unwrap_or(false)).await)
        }
        "workspace.files" => {
            let p: WorkspaceFilesParams = params(req)?;
            let (ws, path) = crate::m2::live_workspace(d, &p.id).await?;
            let index = match d.m2.files.get(&ws.id) {
                Some(i) => i,
                None => {
                    let target = ws.target_branch.clone();
                    let i = std::sync::Arc::new(
                        blocking(move || crate::m2::files::FileIndex::build(&path, &target))
                            .await?,
                    );
                    d.m2.files.put(&ws.id, i.clone());
                    i
                }
            };
            to_value(blocking(move || -> ApiResult<_> { Ok(index.query(&p)) }).await?)
        }
        "workspace.readFile" => {
            let p: WorkspaceReadFileParams = params(req)?;
            // M3 panel: archived workspaces read kept `.multiplex/` files.
            let path = crate::m3::panel::artifacts::read_root(d, &p.id, &p.path).await?;
            let as_b64 = p.as_base64.unwrap_or(false);
            to_value(
                blocking(move || crate::m2::files::read_file(&path, &p.path, p.max_bytes, as_b64))
                    .await?,
            )
        }
        "workspace.addAttachment" => {
            let p: WorkspaceAddAttachmentParams = params(req)?;
            let (ws, path) = crate::m2::live_workspace(d, &p.id).await?;
            let n = match p.source {
                AttachmentSource::Text { .. } => {
                    let mut m = d.m2.pasted.lock().unwrap_or_else(|e| e.into_inner());
                    let n = m.entry(ws.id.clone()).or_insert(0);
                    *n += 1;
                    *n
                }
                _ => 0,
            };
            let id = crate::new_id();
            to_value(
                blocking(move || {
                    // Older worktrees may predate the scratch exclude.
                    let _ = mx_git::worktree::exclude_scratch_dir(&path);
                    crate::m2::attachments::add(&path, &id, &p.name, &p.source, n)
                })
                .await?,
            )
        }
        "workspace.removeAttachment" => {
            let p: WorkspaceRemoveAttachmentParams = params(req)?;
            let (_ws, path) = crate::m2::live_workspace(d, &p.id).await?;
            blocking(move || crate::m2::attachments::remove(&path, &p.attachment_id)).await?;
            to_value(Empty {})
        }
        "workspace.commands" => {
            let p: IdParams = params(req)?;
            let (ws, path) = crate::m2::live_workspace(d, &p.id).await?;
            if let Some(sid) = &ws.active_session_id
                && let Some(commands) = d.session(sid).await?.commands().await?
            {
                return to_value(WorkspaceCommandsResult {
                    commands,
                    source: CommandsSource::Agent,
                });
            }
            let home = crate::paths::home_dir();
            let commands =
                blocking(move || -> ApiResult<_> { Ok(crate::m2::commands::scan(&path, &home)) })
                    .await?;
            to_value(WorkspaceCommandsResult {
                commands,
                source: CommandsSource::Scan,
            })
        }
        // M4 git: `repoId` picks a member of a project workspace.
        "workspace.gitStatus" => {
            let p: WorkspaceGitStatusParams = params(req)?;
            let (id, repo, fetch) = (&p.id, p.repo_id.as_deref(), p.fetch.unwrap_or(false));
            to_value(crate::m2::git::status(d, id, repo, fetch).await?)
        }
        "workspace.commit" => to_value(crate::m2::git::commit(d, params(req)?).await?),
        "workspace.push" => {
            let p: WorkspacePushParams = params(req)?;
            let (id, repo, lease) = (&p.id, p.repo_id.as_deref(), p.force_with_lease);
            to_value(crate::m2::git::push(d, id, repo, lease.unwrap_or(false)).await?)
        }
        "workspace.sync" => to_value(crate::m2::git::sync(d, params(req)?).await?),
        "workspace.prStatus" => {
            let p: WorkspacePrStatusParams = params(req)?;
            let (id, repo, refresh) = (&p.id, p.repo_id.as_deref(), p.refresh.unwrap_or(false));
            to_value(crate::m2::prs::status(d, id, repo, refresh).await?)
        }
        "workspace.mergePr" => to_value(WorkspaceMergePrResult {
            pr: crate::m2::prs::merge(d, params(req)?).await?,
        }),
        "session.contextUsage" => {
            let p: SessionIdParams = params(req)?;
            to_value(d.session(&p.session_id).await?.context_usage().await?)
        }
        "session.toolOutput" => {
            let p: SessionToolOutputParams = params(req)?;
            let (sid, tid) = (p.session_id.clone(), p.tool_use_id.clone());
            let out = d
                .store
                .read_async(move |r| {
                    r.get_session(&sid)?;
                    r.tool_output(&sid, &tid)
                })
                .await?
                .ok_or_else(|| {
                    ApiError::not_found(format!("no result for tool {}", p.tool_use_id))
                })?;
            to_value(tool_output_result(out))
        }
        "session.updateQueued" => {
            let p: SessionUpdateQueuedParams = params(req)?;
            if p.text.trim().is_empty() {
                return Err(ApiError::invalid_params("text must not be empty"));
            }
            d.session(&p.session_id)
                .await?
                .update_queued(p.message_id, p.text)
                .await?;
            to_value(Empty {})
        }
        "session.promoteQueued" => {
            let p: SessionPromoteQueuedParams = params(req)?;
            let delivery = d
                .session(&p.session_id)
                .await?
                .promote_queued(p.message_id)
                .await?;
            to_value(SessionPromoteQueuedResult { delivery })
        }
        "agent.status" => {
            let p: AgentStatusParams = params(req)?;
            to_value(crate::m2::agent::status(d, p.refresh.unwrap_or(false)).await)
        }
        "account.me" => to_value(d.cloud.me().await?),
        "daemon.shutdown" => {
            // Same path as SIGTERM, once this answer is on its way.
            let d = d.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                tracing::info!("daemon.shutdown requested by a client");
                d.request_shutdown();
            });
            to_value(Empty {})
        }
        other => match crate::m3::dispatch(d, client, other, &req.params).await {
            Some(r) => r,
            None => match crate::m4::dispatch(d, client, other, &req.params).await {
                Some(r) => r,
                None => Err(ApiError(ErrorObject::method_not_found(other))),
            },
        },
    }
}

/// The most `session.toolOutput` returns.
pub const MAX_TOOL_OUTPUT_BYTES: usize = 1024 * 1024;

fn tool_output_result(mut out: String) -> SessionToolOutputResult {
    let truncated = out.len() > MAX_TOOL_OUTPUT_BYTES;
    if truncated {
        let mut cut = MAX_TOOL_OUTPUT_BYTES;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    SessionToolOutputResult {
        output: out,
        truncated,
    }
}

/// `subscribe`: all-or-nothing; a session or PTY that does not exist is
/// `NOT_FOUND`.
async fn subscribe(d: &Arc<Daemon>, client: &Arc<Client>, topics: &[Topic]) -> ApiResult<()> {
    for t in topics {
        match t {
            Topic::Session(id) => {
                let sid = id.clone();
                if d.store
                    .read_async(move |r| r.find_session(&sid))
                    .await?
                    .is_none()
                {
                    return Err(ApiError::not_found(format!("session {id} not found")));
                }
            }
            Topic::Pty(id) => {
                d.ptys.info(id)?;
            }
            Topic::Workspace(id) => {
                let wid = id.clone();
                if d.store
                    .read_async(move |r| r.find_workspace(&wid))
                    .await?
                    .is_none()
                {
                    return Err(ApiError::not_found(format!("workspace {id} not found")));
                }
            }
            Topic::State | Topic::Notifications | Topic::Jobs | Topic::Usage | Topic::Remote => {}
            // M4: `browser` (panel's bridge) and `team` need no target.
            Topic::Browser | Topic::Team => {}
        }
    }
    client.subscribe(topics);
    for t in topics {
        if let Topic::Pty(id) = t {
            crate::pty::subscribe(d, client, id)?;
        }
    }
    crate::m3::subscribed(d, client, topics);
    crate::m4::subscribed(d, client, topics);
    Ok(())
}
