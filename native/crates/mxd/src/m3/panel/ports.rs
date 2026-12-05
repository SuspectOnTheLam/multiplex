//! Listening ports, GUI apps and foreground programs of PTY process trees
//! (protocols §5.4.2 "URL detection"), and `workspace.ports`.
//!
//! A poller refreshes every running PTY of a workspace every 3 s while a
//! client subscribes to `workspace:<id>` (the app does while the workspace
//! is open), and every 30 s otherwise. Changes go out as `ptys` events and,
//! for the run's PTY, as `Workspace.run.ports`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mx_proto::Topic;
use mx_proto::m3::panel::{ListeningPort, PortsInfo, PreviewUrl, PtyApp};

use super::urls::expand_preview;
use crate::daemon::Daemon;
use crate::error::{ApiResult, blocking};

/// Refresh period while a client watches the workspace.
pub const FOCUSED_EVERY: Duration = Duration::from_secs(3);
/// Refresh period otherwise.
pub const BACKGROUND_EVERY: Duration = Duration::from_secs(30);
/// Processes looked at per PTY tree.
const MAX_TREE: usize = 256;

/// When each workspace was last scanned.
#[derive(Default)]
pub struct Scanner {
    last: Mutex<HashMap<String, Instant>>,
}

/// One process of a PTY's tree.
#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: i32,
    pub name: String,
    pub path: String,
}

/// The processes of the tree rooted at `root` (the PTY's shell), root
/// first, by parent links.
pub fn process_tree(root: i32) -> Vec<Proc> {
    use libproc::processes::{ProcFilter, pids_by_type};
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([root]);
    while let Some(pid) = queue.pop_front() {
        if pid <= 0 || !seen.insert(pid) || out.len() >= MAX_TREE {
            continue;
        }
        let path = libproc::libproc::proc_pid::pidpath(pid).unwrap_or_default();
        let name = libproc::libproc::proc_pid::name(pid)
            .ok()
            .filter(|n| !n.is_empty())
            .or_else(|| path.rsplit('/').next().map(str::to_owned))
            .unwrap_or_default();
        if path.is_empty() && name.is_empty() {
            // Gone already.
            continue;
        }
        out.push(Proc { pid, name, path });
        if let Ok(children) = pids_by_type(ProcFilter::ByParentProcess { ppid: pid as u32 }) {
            queue.extend(children.into_iter().map(|c| c as i32));
        }
    }
    out
}

/// TCP ports `pid` listens on.
pub fn listening_ports(pid: i32) -> Vec<u16> {
    use libproc::libproc::bsd_info::BSDInfo;
    use libproc::libproc::file_info::{ListFDs, ProcFDType, pidfdinfo};
    use libproc::libproc::net_info::{SocketFDInfo, SocketInfoKind, TcpSIState};
    use libproc::libproc::proc_pid::{listpidinfo, pidinfo};

    let Ok(info) = pidinfo::<BSDInfo>(pid, 0) else {
        return Vec::new();
    };
    let Ok(fds) = listpidinfo::<ListFDs>(pid, info.pbi_nfiles as usize) else {
        return Vec::new();
    };
    let mut ports = Vec::new();
    for fd in fds {
        if !matches!(ProcFDType::from(fd.proc_fdtype), ProcFDType::Socket) {
            continue;
        }
        let Ok(sock) = pidfdinfo::<SocketFDInfo>(pid, fd.proc_fd) else {
            continue;
        };
        let psi = sock.psi;
        if !matches!(SocketInfoKind::from(psi.soi_kind), SocketInfoKind::Tcp) {
            continue;
        }
        // SAFETY: `soi_kind` is TCP, so the TCP arm of the union is the one
        // the kernel filled in.
        let tcp = unsafe { psi.soi_proto.pri_tcp };
        if !matches!(TcpSIState::from(tcp.tcpsi_state), TcpSIState::Listen) {
            continue;
        }
        let port = u16::from_be(tcp.tcpsi_ini.insi_lport as u16);
        if port != 0 && !ports.contains(&port) {
            ports.push(port);
        }
    }
    ports.sort_unstable();
    ports
}

/// The `.app` bundle an executable lives in (`…/Foo.app/Contents/MacOS/x`).
pub fn app_name(path: &str) -> Option<String> {
    let i = path.find(".app/Contents/MacOS/")?;
    let bundle = &path[..i];
    // Helper apps inside frameworks or other bundles (Python.app in a
    // Python framework, browser helpers) are not apps the user launched.
    if bundle.contains(".framework/") || bundle.contains("/Contents/") {
        return None;
    }
    let name = bundle.rsplit('/').next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// What one PTY's tree is doing.
#[derive(Debug, Default, Clone)]
pub struct TreeScan {
    pub listening: Vec<(u16, Proc)>,
    pub apps: Vec<PtyApp>,
}

pub fn scan_tree(root: i32) -> TreeScan {
    let mut scan = TreeScan::default();
    for p in process_tree(root) {
        for port in listening_ports(p.pid) {
            if !scan.listening.iter().any(|(q, _)| *q == port) {
                scan.listening.push((port, p.clone()));
            }
        }
        if let Some(name) = app_name(&p.path)
            && !scan.apps.iter().any(|a| a.name == name)
        {
            scan.apps.push(PtyApp {
                name,
                bundle_id: None,
                pid: p.pid as u32,
            });
        }
    }
    scan.listening.sort_by_key(|(p, _)| *p);
    scan
}

/// Scans every running PTY of an owner key; publishes changes. Returns the
/// listening ports with their PTY.
pub async fn refresh(d: &Arc<Daemon>, key: &str) -> Vec<ListeningPort> {
    let infos: Vec<mx_pty::PtyInfo> = d.ptys.list(key).into_iter().filter(|i| i.running).collect();
    d.m3.panel
        .ports
        .last
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.to_owned(), Instant::now());
    if infos.is_empty() {
        return Vec::new();
    }
    let roots: Vec<(String, i32)> = infos.iter().map(|i| (i.pty_id.clone(), i.pid)).collect();
    let scans = blocking(move || -> ApiResult<Vec<(String, TreeScan)>> {
        Ok(roots
            .into_iter()
            .map(|(id, pid)| (id, scan_tree(pid)))
            .collect())
    })
    .await
    .unwrap_or_default();
    let mut changed = false;
    let mut run_changed = false;
    let mut listening = Vec::new();
    for (pty_id, scan) in scans {
        let ports: Vec<u16> = scan.listening.iter().map(|(p, _)| *p).collect();
        changed |=
            d.m3.panel
                .terms
                .set_ports(&pty_id, ports.clone(), scan.apps.clone());
        run_changed |= d.m3.panel.runs.update_ports(key, &pty_id, ports);
        for (port, p) in scan.listening {
            listening.push(ListeningPort {
                port,
                pid: p.pid as u32,
                process: p.name,
                pty_id: Some(pty_id.clone()),
            });
        }
    }
    for info in &infos {
        let program = super::terminals::foreground_program(d, info);
        changed |= d.m3.panel.terms.set_program(&info.pty_id, program);
    }
    if changed {
        super::terminals::publish(d, key);
    }
    if run_changed {
        super::publish_workspace(d, key).await;
    }
    listening.sort_by_key(|l| l.port);
    listening
}

/// Starts the poller.
pub fn start(d: &Arc<Daemon>) {
    let d = d.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if d.is_shutting_down() {
                return;
            }
            let keys: HashSet<String> = d
                .ptys
                .list_all()
                .into_iter()
                .filter(|i| i.running && !crate::m4::panel::is_login_owner(&i.workspace_id))
                .map(|i| i.workspace_id)
                .collect();
            for key in keys {
                let every = if d.hub.has_subscribers(&Topic::workspace(key.clone())) {
                    FOCUSED_EVERY
                } else {
                    BACKGROUND_EVERY
                };
                let due =
                    d.m3.panel
                        .ports
                        .last
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&key)
                        .is_none_or(|t| t.elapsed() >= every);
                if due {
                    refresh(&d, &key).await;
                }
            }
        }
    });
}

/// The default "Open" URL: the first preview URL, else the run's newest
/// detected URL, else `http://localhost:<base>`.
pub fn default_url(preview: &[PreviewUrl], run_urls: &[String], base: u16) -> String {
    preview
        .first()
        .map(|p| p.url.clone())
        .or_else(|| run_urls.first().cloned())
        .unwrap_or_else(|| format!("http://localhost:{base}"))
}

/// `workspace.ports`.
pub async fn workspace_ports(d: &Arc<Daemon>, ws_id: &str) -> ApiResult<PortsInfo> {
    let (ws, repo) = super::load(d, ws_id).await?;
    let listening = refresh(d, ws_id).await;
    let run = d.m3.panel.runs.get(ws_id);
    let run_urls = run.as_ref().map(|r| r.urls.clone()).unwrap_or_default();
    // Every PTY's URLs, the run's first; newest first within each.
    let mut detected: Vec<String> = run_urls.clone();
    let mut by_pty: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for p in super::terminals::list(d, ws_id) {
        if p.restored {
            continue;
        }
        by_pty.entry(-p.started_at).or_default().extend(p.urls);
    }
    for urls in by_pty.into_values() {
        for u in urls {
            if !detected.contains(&u) {
                detected.push(u);
            }
        }
    }
    let preview_urls: Vec<PreviewUrl> = repo
        .settings
        .preview_urls
        .iter()
        .filter(|p| !p.url.trim().is_empty())
        .map(|p| PreviewUrl {
            name: p.name.clone(),
            url: expand_preview(p.url.trim(), ws.port_base, &ws.dir_name),
        })
        .collect();
    Ok(PortsInfo {
        base: ws.port_base,
        count: 10,
        listening,
        default_url: default_url(&preview_urls, &run_urls, ws.port_base),
        detected_urls: detected,
        preview_urls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_names() {
        assert_eq!(
            app_name("/Applications/Simulator.app/Contents/MacOS/Simulator"),
            Some("Simulator".into())
        );
        assert_eq!(
            app_name("/tmp/build/My App.app/Contents/MacOS/My App"),
            Some("My App".into())
        );
        assert_eq!(app_name("/usr/bin/node"), None);
        assert_eq!(
            app_name(
                "/opt/homebrew/Frameworks/Python.framework/Versions/3.13/Resources/Python.app/Contents/MacOS/Python"
            ),
            None
        );
        assert_eq!(
            app_name(
                "/Applications/Chrome.app/Contents/Frameworks/Helper.app/Contents/MacOS/Helper"
            ),
            None
        );
    }

    #[test]
    fn default_url_order() {
        let p = vec![PreviewUrl {
            name: "App".into(),
            url: "http://localhost:4000/app".into(),
        }];
        let run = vec!["http://localhost:5173/".to_owned()];
        assert_eq!(default_url(&p, &run, 55000), "http://localhost:4000/app");
        assert_eq!(default_url(&[], &run, 55000), "http://localhost:5173/");
        assert_eq!(default_url(&[], &[], 55000), "http://localhost:55000");
    }

    #[test]
    fn sees_own_listening_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ports = listening_ports(std::process::id() as i32);
        assert!(ports.contains(&port), "{ports:?} lacks {port}");
        let tree = process_tree(std::process::id() as i32);
        assert_eq!(tree[0].pid, std::process::id() as i32);
    }
}
