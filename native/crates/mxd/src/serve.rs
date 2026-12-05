//! `multiplexd serve [--detach] [--data-dir DIR]`.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::daemon::Daemon;
use crate::paths::Paths;

/// Exit code when another daemon already owns the data dir.
pub const EXIT_ALREADY_RUNNING: i32 = 3;

/// The single-instance lock: an exclusive `flock` on `multiplexd.pid`, held
/// for the life of the process, with our pid written in it.
pub struct PidLock {
    _file: File,
    path: PathBuf,
}

impl PidLock {
    pub fn acquire(path: &Path) -> Result<PidLock, String> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let mut other = String::new();
            let _ = file.read_to_string(&mut other);
            return Err(format!(
                "multiplexd is already running (pid {})",
                other.trim()
            ));
        }
        file.set_len(0).map_err(|e| e.to_string())?;
        file.rewind().map_err(|e| e.to_string())?;
        writeln!(file, "{}", std::process::id()).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        Ok(PidLock {
            _file: file,
            path: path.to_path_buf(),
        })
    }
}

impl Drop for PidLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Whether a daemon answers `hello` on the socket.
pub async fn ping(socket: &Path) -> bool {
    let attempt = async {
        let c = crate::client::Client::connect(socket).await.ok()?;
        c.hello(mx_proto::local::ClientKind::Cli, "ping").await.ok()
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(3), attempt).await,
        Ok(Some(_))
    )
}

/// `--detach`: if no daemon answers, start one in its own session (stdio to
/// /dev/null; it logs to `logs/`) and wait until it answers.
pub fn detach(paths: &Paths) -> i32 {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("multiplexd: {e}");
            return 1;
        }
    };
    let socket = paths.socket();
    if rt.block_on(ping(&socket)) {
        println!("multiplexd is already running ({})", socket.display());
        return 0;
    }
    if let Err(e) = paths.ensure() {
        eprintln!(
            "multiplexd: cannot create {}: {e}",
            paths.data_dir.display()
        );
        return 1;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("multiplexd: {e}");
            return 1;
        }
    };
    let mut cmd = Command::new(exe);
    cmd.arg("serve")
        .arg("--data-dir")
        .arg(&paths.data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("multiplexd: could not start the daemon: {e}");
            return 1;
        }
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            if status.code() == Some(EXIT_ALREADY_RUNNING) && rt.block_on(ping(&socket)) {
                return 0;
            }
            eprintln!(
                "multiplexd: the daemon exited ({status}); see {}",
                paths.logs().join("multiplexd.log").display()
            );
            return 1;
        }
        if rt.block_on(ping(&socket)) {
            println!("multiplexd started ({})", socket.display());
            return 0;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("multiplexd: the daemon did not answer within 20 s");
    1
}

/// Runs the daemon in the foreground until SIGTERM/SIGINT or idle exit.
pub fn run(paths: Paths) -> i32 {
    if let Err(e) = paths.ensure() {
        eprintln!(
            "multiplexd: cannot create {}: {e}",
            paths.data_dir.display()
        );
        return 1;
    }
    let _lock = match PidLock::acquire(&paths.pidfile()) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("multiplexd: {e}");
            return EXIT_ALREADY_RUNNING;
        }
    };
    if let Err(e) = crate::logging::init(&paths.logs()) {
        eprintln!("multiplexd: logging unavailable: {e}");
    }
    link_cli(&paths);
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("multiplexd: {e}");
            return 1;
        }
    };
    let code = rt.block_on(async move {
        tracing::info!(
            "multiplexd {} starting (data dir {})",
            crate::VERSION,
            paths.data_dir.display()
        );
        let d = match Daemon::start(paths.clone()).await {
            Ok(d) => d,
            Err(e) => {
                tracing::error!("could not start: {}", e.message());
                return 1;
            }
        };
        let listener = match crate::server::bind(&paths.socket()) {
            Ok(l) => l,
            Err(e) => {
                tracing::error!("cannot listen on {}: {e}", paths.socket().display());
                return 1;
            }
        };
        tracing::info!("listening on {}", paths.socket().display());
        let server = tokio::spawn(crate::server::serve(d.clone(), listener));
        let mut shutdown = d.shutdown_signal();
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let mut int = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
        tokio::select! {
            _ = async { if let Some(t) = term.as_mut() { t.recv().await; } else { std::future::pending::<()>().await } } => {
                tracing::info!("SIGTERM; shutting down");
            }
            _ = async { if let Some(i) = int.as_mut() { i.recv().await; } else { std::future::pending::<()>().await } } => {
                tracing::info!("SIGINT; shutting down");
            }
            _ = async { while !*shutdown.borrow_and_update() { if shutdown.changed().await.is_err() { break; } } } => {}
        }
        d.request_shutdown();
        let _ = std::fs::remove_file(paths.socket());
        server.abort();
        d.shutdown().await;
        tracing::info!("stopped");
        0
    });
    // Background tasks are not awaited past this point.
    rt.shutdown_timeout(Duration::from_secs(2));
    code
}

/// `bin/multiplex` → this executable, so the CLI works as `multiplex`.
fn link_cli(paths: &Paths) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let link = paths.bin().join("multiplex");
    match std::fs::read_link(&link) {
        Ok(target) if target == exe => return,
        Ok(_) => {
            let _ = std::fs::remove_file(&link);
        }
        Err(_) if link.exists() => return,
        Err(_) => {}
    }
    let _ = std::os::unix::fs::symlink(&exe, &link);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_lock_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.pid");
        let a = PidLock::acquire(&p).unwrap();
        let contents = std::fs::read_to_string(&p).unwrap();
        assert_eq!(contents.trim(), std::process::id().to_string());
        // flock locks are per open file description: a second open conflicts.
        let err = PidLock::acquire(&p).err().unwrap();
        assert!(err.contains("already running"), "{err}");
        drop(a);
        assert!(!p.exists());
        let _b = PidLock::acquire(&p).unwrap();
    }
}
