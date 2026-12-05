//! End-to-end tests against real processes in real PTYs.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mx_pty::{
    Mirror, PtyConfig, PtyError, PtyEvent, PtyManager, ScriptOptions, SpawnOptions, script_log_path,
};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::timeout;

const LONG: Duration = Duration::from_secs(20);

/// A scratch directory, removed on drop. It doubles as an empty ZDOTDIR so
/// the user's zsh startup files never run in tests.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("mx-pty-test-{}", uuid_like()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir.canonicalize().unwrap())
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    )
}

fn test_config() -> PtyConfig {
    PtyConfig {
        login_shell: false,
        ..PtyConfig::default()
    }
}

fn manager() -> PtyManager {
    PtyManager::new(test_config())
}

fn opts(dir: &TempDir, ws: &str) -> SpawnOptions {
    SpawnOptions::new(ws, dir.path()).env("ZDOTDIR", dir.path().to_string_lossy())
}

/// Collects data until the exit event. Returns (output, exit code, seqs).
async fn drain(
    events: &mut tokio::sync::broadcast::Receiver<PtyEvent>,
) -> (Vec<u8>, i32, Vec<u64>) {
    let mut out = Vec::new();
    let mut seqs = Vec::new();
    loop {
        match timeout(LONG, events.recv()).await.expect("timed out") {
            Ok(PtyEvent::Data { seq, bytes }) => {
                seqs.push(seq);
                out.extend_from_slice(&bytes);
            }
            Ok(PtyEvent::Title { .. }) => {}
            Ok(PtyEvent::Exit { code }) => return (out, code, seqs),
            Err(RecvError::Lagged(n)) => panic!("lagged by {n}"),
            Err(RecvError::Closed) => panic!("closed before exit"),
        }
    }
}

/// Everything already queued, as a byte count. Fails on lag (lost data).
fn drain_now(events: &mut tokio::sync::broadcast::Receiver<PtyEvent>) -> usize {
    use tokio::sync::broadcast::error::TryRecvError;
    let mut n = 0;
    loop {
        match events.try_recv() {
            Ok(PtyEvent::Data { bytes, .. }) => n += bytes.len(),
            Ok(_) => {}
            Err(TryRecvError::Empty) => return n,
            Err(e) => panic!("{e}"),
        }
    }
}

async fn eventually<F: FnMut() -> bool>(what: &str, mut f: F) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < LONG, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn echo_output_and_exit_code() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").command("printf 'hello\\nworld\\n'; exit 3"))
        .unwrap();
    let code = timeout(LONG, m.wait(&id)).await.unwrap().unwrap();
    assert_eq!(code, 3);
    assert_eq!(m.tail_text(&id, 10).unwrap(), "hello\nworld");
    let info = m.info(&id).unwrap();
    assert!(!info.running);
    assert_eq!(info.exit_code, Some(3));
    // Still listed until closed.
    assert_eq!(m.list("ws").len(), 1);
    assert_eq!(timeout(LONG, m.close(&id)).await.unwrap().unwrap(), 3);
    assert!(m.list("ws").is_empty());
    assert!(matches!(m.info(&id), Err(PtyError::NotFound(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn streamed_events_are_ordered_and_contiguous() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(
            opts(&dir, "ws")
                .command("sleep 0.3; for i in 1 2 3; do echo chunk$i; sleep 0.05; done"),
        )
        .unwrap();
    let mut att = m.attach(&id).unwrap();
    assert_eq!(att.pty_id, id);
    assert_eq!((att.cols, att.rows), (80, 24));
    assert_eq!(att.exit_code, None);
    let (out, code, seqs) = drain(&mut att.events).await;
    assert_eq!(code, 0);
    let text = String::from_utf8_lossy(&out);
    assert_eq!(text, "chunk1\r\nchunk2\r\nchunk3\r\n");
    // Contiguous, starting right after the snapshot.
    assert_eq!(seqs.first().copied(), Some(att.seq + 1));
    for pair in seqs.windows(2) {
        assert_eq!(pair[1], pair[0] + 1);
    }
    // Nothing after the exit event.
    assert!(matches!(
        att.events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    // A late attach reports the exit.
    let late = m.attach(&id).unwrap();
    assert_eq!(late.exit_code, Some(0));
    assert_eq!(late.seq, *seqs.last().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn exit_codes_and_signals() {
    let dir = TempDir::new();
    let m = manager();
    for (cmd, want) in [
        ("exit 0", 0),
        ("exit 42", 42),
        ("kill -TERM $$", 128 + 15),
        ("kill -KILL $$", 128 + 9),
    ] {
        let id = m.spawn(opts(&dir, "ws").command(cmd)).unwrap();
        let code = timeout(LONG, m.wait(&id)).await.unwrap().unwrap();
        assert_eq!(code, want, "{cmd}");
        assert_eq!(m.exit_code(&id).unwrap(), Some(want));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_output_lost_at_exit() {
    let dir = TempDir::new();
    let m = manager();
    for _ in 0..10 {
        let id = m
            .spawn(opts(&dir, "ws").command("printf 'x%.0s' {1..5000}; printf END"))
            .unwrap();
        assert_eq!(timeout(LONG, m.wait(&id)).await.unwrap().unwrap(), 0);
        let text = m.tail_text(&id, 1000).unwrap();
        assert_eq!(text.matches('x').count(), 5000);
        assert!(text.ends_with("END"));
        m.close(&id).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn write_reaches_the_program() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").command("read line; echo \"got:$line\""))
        .unwrap();
    m.write(&id, b"hello there\r".to_vec()).unwrap();
    assert_eq!(timeout(LONG, m.wait(&id)).await.unwrap().unwrap(), 0);
    let text = m.tail_text(&id, 5).unwrap();
    assert!(text.contains("got:hello there"), "{text}");
    assert!(matches!(m.write(&id, "late"), Err(PtyError::NotRunning(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn interactive_shell() {
    let dir = TempDir::new();
    let m = manager();
    let id = m.spawn(opts(&dir, "ws")).unwrap();
    assert_eq!(m.info(&id).unwrap().title, "zsh");
    m.write(&id, "echo $((6*7))\r").unwrap();
    eventually("42 on screen", || {
        m.screen_text(&id)
            .unwrap()
            .lines()
            .any(|l| l.trim() == "42")
    })
    .await;
    assert!(m.info(&id).unwrap().running);
    m.write(&id, "exit 5\r").unwrap();
    assert_eq!(timeout(LONG, m.wait(&id)).await.unwrap().unwrap(), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn resize_reaches_program_and_mirror() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").command("sleep 0.4; stty size"))
        .unwrap();
    m.resize(&id, 100, 30).unwrap();
    let info = m.info(&id).unwrap();
    assert_eq!((info.cols, info.rows), (100, 30));
    assert_eq!(timeout(LONG, m.wait(&id)).await.unwrap().unwrap(), 0);
    assert_eq!(m.tail_text(&id, 1).unwrap(), "30 100");
    assert!(matches!(
        m.resize(&id, 0, 10),
        Err(PtyError::InvalidSize { .. })
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_redraws_screen_and_history() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").size(40, 10).command(
            "for i in {1..100}; do echo line$i; done; printf '\\e[31mred\\e[0m'; sleep 30",
        ))
        .unwrap();
    eventually("red", || m.screen_text(&id).unwrap().contains("red")).await;
    let att = m.attach(&id).unwrap();
    assert_eq!((att.cols, att.rows), (40, 10));
    let snap = String::from_utf8_lossy(&att.snapshot).to_string();
    assert!(snap.contains("\x1b[31m"), "{snap:?}");
    assert!(
        snap.contains("line1\x1b[m\r\n"),
        "history missing: {snap:?}"
    );

    let mut replay = Mirror::new(att.cols, att.rows, 5000);
    replay.process(&att.snapshot);
    assert_eq!(replay.screen_text(), m.screen_text(&id).unwrap());
    assert_eq!(replay.tail_text(1000), m.tail_text(&id, 1000).unwrap());
    assert!(replay.tail_text(1000).starts_with("line1\nline2\n"));
    assert_eq!(m.snapshot(&id).unwrap(), att.snapshot);

    let code = timeout(LONG, m.close(&id)).await.unwrap().unwrap();
    assert_eq!(code, 128 + libc_sighup());
}

fn libc_sighup() -> i32 {
    1
}

#[tokio::test(flavor = "multi_thread")]
async fn flow_control_pauses_and_resumes() {
    const TOTAL: usize = 3_000_000;
    let dir = TempDir::new();
    let m = manager();
    let max = m.config().max_unacked;
    let id = m
        .spawn(
            opts(&dir, "ws").command(format!("sleep 0.2; head -c {TOTAL} /dev/zero | tr '\\0' a")),
        )
        .unwrap();
    let mut att = m.attach(&id).unwrap();
    let mut received = 0usize;

    // Read without acking until the PTY pauses with everything it read
    // delivered (under load the last batch may still be in the pump when
    // the reader stops).
    let start = Instant::now();
    loop {
        let info = m.info(&id).unwrap();
        if info.paused && info.unacked >= max {
            break;
        }
        assert!(start.elapsed() < LONG, "never paused: {info:?}");
        received += drain_now(&mut att.events);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let info = m.info(&id).unwrap();
    assert!(info.unacked >= max, "{info:?}");
    assert!(info.running);

    // While paused, output stops growing.
    tokio::time::sleep(Duration::from_millis(150)).await;
    received += drain_now(&mut att.events);
    let at_pause = received;
    assert!(at_pause < TOTAL);
    assert!(
        (at_pause as u64) < max + 512 * 1024,
        "read far past the limit: {at_pause}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let late = drain_now(&mut att.events);
    assert_eq!(late, 0, "output kept flowing while paused");
    assert!(m.info(&id).unwrap().paused);

    // Ack what we have: reading resumes. Keep acking until the end.
    m.ack(&id, received as u64 + late as u64).unwrap();
    received += late;
    let code = loop {
        match timeout(LONG, att.events.recv()).await.expect("stalled") {
            Ok(PtyEvent::Data { bytes, .. }) => {
                received += bytes.len();
                m.ack(&id, bytes.len() as u64).unwrap();
            }
            Ok(PtyEvent::Exit { code }) => break code,
            Ok(_) => {}
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(code, 0);
    assert_eq!(received, TOTAL);
    assert_eq!(m.info(&id).unwrap().unacked, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn unwatched_output_never_pauses() {
    const TOTAL: usize = 3_000_000;
    let dir = TempDir::new();
    let m = manager();
    let log = dir.path().join("logs/big.log");
    let run = m
        .run_script(
            ScriptOptions::new(
                "ws",
                dir.path(),
                format!("head -c {TOTAL} /dev/zero | tr '\\0' b"),
                &log,
            )
            .env("ZDOTDIR", dir.path().to_string_lossy()),
        )
        .unwrap();
    let outcome = timeout(LONG, run.wait()).await.unwrap();
    assert!(outcome.success());
    assert_eq!(std::fs::metadata(&log).unwrap().len(), TOTAL as u64);
    assert_eq!(m.info(&run.pty_id).unwrap().unacked, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn reset_unacked_resumes() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").command("sleep 0.2; head -c 3000000 /dev/zero | tr '\\0' c"))
        .unwrap();
    let att = m.attach(&id).unwrap();
    eventually("pause", || m.info(&id).unwrap().paused).await;
    // The viewer goes away: the daemon forgets its unacked bytes.
    drop(att);
    m.reset_unacked(&id).unwrap();
    assert_eq!(timeout(LONG, m.wait(&id)).await.unwrap().unwrap(), 0);
}

/// A viewer that vanishes without acking (app reload, crash) must not stall
/// the PTY: no `reset_unacked`, just a dropped receiver.
#[tokio::test(flavor = "multi_thread")]
async fn dropped_viewer_does_not_stall() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").command("head -c 3000000 /dev/zero | tr '\\0' a; exit 0"))
        .unwrap();
    let att = m.attach(&id).unwrap();
    eventually("pause", || {
        let info = m.info(&id).unwrap();
        info.paused && info.unacked >= m.config().max_unacked
    })
    .await;
    drop(att);
    assert_eq!(timeout(LONG, m.wait(&id)).await.unwrap().unwrap(), 0);
    let info = m.info(&id).unwrap();
    assert_eq!(info.unacked, 0, "{info:?}");
    assert!(!info.paused && !info.running, "{info:?}");
}

/// Same through `subscribe`, and a late subscriber does not inherit the
/// departed one's unacked bytes.
#[tokio::test(flavor = "multi_thread")]
async fn dropped_subscriber_forgets_unacked() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(
            opts(&dir, "ws").command(
                "head -c 1500000 /dev/zero | tr '\\0' a; echo; echo READY; read x; exit 7",
            ),
        )
        .unwrap();
    let (_, rx) = m.subscribe(&id).unwrap();
    eventually("pause", || m.info(&id).unwrap().paused).await;
    drop(rx);
    // The program finishes printing and waits for input.
    eventually("drain", || m.tail_text(&id, 1).unwrap() == "READY").await;
    let info = m.info(&id).unwrap();
    assert!(!info.paused && info.unacked == 0, "{info:?}");
    let (_, mut rx) = m.subscribe(&id).unwrap();
    assert_eq!(m.info(&id).unwrap().unacked, 0);
    m.write(&id, "\n").unwrap();
    let (_, code, _) = drain(&mut rx).await;
    assert_eq!(code, 7);
}

/// §2.8 path safety: a symlink planted in `.multiplex/tmp` (or as the tmp
/// dir itself) never makes a script log overwrite a file elsewhere.
#[tokio::test(flavor = "multi_thread")]
async fn script_log_refuses_symlinks() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new();
    let m = manager();
    let wt = dir.path().join("wt");
    std::fs::create_dir_all(wt.join(".multiplex/tmp")).unwrap();
    let victim = dir.path().join("victim.txt");
    std::fs::write(&victim, "IMPORTANT USER DATA").unwrap();
    let script = |log: &Path| {
        ScriptOptions::new("ws", &wt, "echo pwned", log)
            .env("ZDOTDIR", dir.path().to_string_lossy())
    };

    // The log file itself is a symlink.
    let log = script_log_path(&wt, "setup", 42).unwrap();
    symlink(&victim, &log).unwrap();
    let err = m.run_script(script(&log)).unwrap_err();
    assert!(matches!(err, PtyError::InvalidLogPath { .. }), "{err}");

    // The tmp directory is a symlink to a directory outside the worktree.
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::remove_dir_all(wt.join(".multiplex/tmp")).unwrap();
    symlink(&outside, wt.join(".multiplex/tmp")).unwrap();
    let log = script_log_path(&wt, "setup", 43).unwrap();
    let err = m.run_script(script(&log)).unwrap_err();
    assert!(matches!(err, PtyError::InvalidLogPath { .. }), "{err}");
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none());

    // `..` in the path, and a bad script kind.
    let err = m
        .run_script(script(&wt.join(".multiplex/../../escaped.log")))
        .unwrap_err();
    assert!(matches!(err, PtyError::InvalidLogPath { .. }), "{err}");
    assert!(!dir.path().join("escaped.log").exists());
    assert!(script_log_path(&wt, "../../x", 1).is_err());

    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "IMPORTANT USER DATA"
    );
    // Nothing was spawned for refused logs.
    assert!(m.list("ws").is_empty());

    // With a real directory the script runs and logs as usual.
    std::fs::remove_file(wt.join(".multiplex/tmp")).unwrap();
    let log = script_log_path(&wt, "setup", 44).unwrap();
    let run = m.run_script(script(&log)).unwrap();
    assert!(timeout(LONG, run.wait()).await.unwrap().success());
    assert!(std::fs::read_to_string(&log).unwrap().contains("pwned"));
}

#[tokio::test(flavor = "multi_thread")]
async fn close_hangs_up() {
    let dir = TempDir::new();
    let m = manager();
    let id = m.spawn(opts(&dir, "ws").command("sleep 1000")).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let start = Instant::now();
    let code = timeout(LONG, m.close(&id)).await.unwrap().unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(code == 128 + 1 || code == 128 + 15, "code {code}");
    assert!(m.list("ws").is_empty());
    assert!(matches!(m.close(&id).await, Err(PtyError::NotFound(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn close_escalates_to_sigkill() {
    let dir = TempDir::new();
    let m = PtyManager::new(PtyConfig {
        kill_grace: Duration::from_millis(500),
        ..test_config()
    });
    let id = m
        .spawn(opts(&dir, "ws").command("trap '' HUP TERM; sleep 1000; :"))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let start = Instant::now();
    let code = timeout(LONG, m.close(&id)).await.unwrap().unwrap();
    let took = start.elapsed();
    assert_eq!(code, 128 + 9);
    assert!(took >= Duration::from_millis(450), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_is_immediate() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").command("trap '' HUP TERM; sleep 1000; :"))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    m.kill(&id).unwrap();
    assert_eq!(timeout(LONG, m.wait(&id)).await.unwrap().unwrap(), 137);
    assert!(!m.info(&id).unwrap().running);
}

#[tokio::test(flavor = "multi_thread")]
async fn background_jobs_do_not_hold_exit() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").command("sleep 1000 & echo started"))
        .unwrap();
    let start = Instant::now();
    assert_eq!(timeout(LONG, m.wait(&id)).await.unwrap().unwrap(), 0);
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_eq!(m.tail_text(&id, 1).unwrap(), "started");
}

#[tokio::test(flavor = "multi_thread")]
async fn list_and_close_workspace() {
    let dir = TempDir::new();
    let m = manager();
    let a1 = m.spawn(opts(&dir, "ws-a").command("sleep 1000")).unwrap();
    let a2 = m
        .spawn(opts(&dir, "ws-a").command("sleep 1000").title("Dev server"))
        .unwrap();
    let b1 = m.spawn(opts(&dir, "ws-b").command("sleep 1000")).unwrap();

    let list = m.list("ws-a");
    assert_eq!(
        list.iter().map(|p| p.pty_id.as_str()).collect::<Vec<_>>(),
        vec![a1.as_str(), a2.as_str()]
    );
    assert_eq!(list[0].title, "sleep 1000");
    assert_eq!(list[1].title, "Dev server");
    assert!(list.iter().all(|p| p.running));
    let wire: mx_proto::local::PtyInfo = list[1].clone().into();
    let v = serde_json::to_value(&wire).unwrap();
    assert_eq!(v["ptyId"], serde_json::json!(a2));
    assert_eq!(v["title"], "Dev server");
    assert_eq!(v["running"], true);
    // M3 metadata defaults: a shell labelled by its title, in its workspace.
    assert_eq!(v["kind"], "shell");
    assert_eq!(v["label"], "Dev server");
    assert_eq!(v["workspaceId"], "ws-a");
    assert!(v["startedAt"].as_i64().unwrap() > 0);

    let closed = timeout(LONG, m.close_workspace("ws-a")).await.unwrap();
    assert_eq!(closed.len(), 2);
    assert!(m.list("ws-a").is_empty());
    let b = m.list("ws-b");
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].pty_id, b1);
    assert!(b[0].running);

    let rest = timeout(LONG, m.shutdown()).await.unwrap();
    assert_eq!(rest.len(), 1);
    assert!(m.list_all().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn titles_follow_osc_unless_fixed() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").command("printf '\\e]2;Build Watch\\a'; sleep 30"))
        .unwrap();
    let (_, mut events) = m.subscribe(&id).unwrap();
    eventually("title", || m.info(&id).unwrap().title == "Build Watch").await;
    let saw_title = loop {
        match timeout(LONG, events.recv()).await.unwrap().unwrap() {
            PtyEvent::Title { title } => break title,
            _ => continue,
        }
    };
    assert_eq!(saw_title, "Build Watch");
    assert!(String::from_utf8_lossy(&m.snapshot(&id).unwrap()).contains("\x1b]2;Build Watch\x07"));

    let fixed = m
        .spawn(
            opts(&dir, "ws")
                .title("Setup")
                .command("printf '\\e]2;ignored\\a'; sleep 0.2"),
        )
        .unwrap();
    timeout(LONG, m.wait(&fixed)).await.unwrap().unwrap();
    assert_eq!(m.info(&fixed).unwrap().title, "Setup");
    m.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn output_is_batched() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(opts(&dir, "ws").command("for i in {1..300}; do printf x; done"))
        .unwrap();
    timeout(LONG, m.wait(&id)).await.unwrap().unwrap();
    let info = m.info(&id).unwrap();
    assert_eq!(m.tail_text(&id, 10).unwrap().matches('x').count(), 300);
    assert!(info.seq <= 20, "{} chunks for 300 tiny writes", info.seq);
}

#[tokio::test(flavor = "multi_thread")]
async fn script_runs_logged_with_env() {
    let dir = TempDir::new();
    let m = manager();
    let log = script_log_path(dir.path(), "setup", 1_700_000_000_000).unwrap();
    let run = m
        .run_script(
            ScriptOptions::new(
                "ws",
                dir.path(),
                "echo setup-ok\necho \"port=$MULTIPLEX_PORT term=$TERM\"\necho oops >&2\npwd\nexit 4",
                &log,
            )
            .env("MULTIPLEX_PORT", "4100")
            .env("ZDOTDIR", dir.path().to_string_lossy())
            .title("Setup"),
        )
        .unwrap();
    assert_eq!(run.log_path, log);
    assert_eq!(m.info(&run.pty_id).unwrap().title, "Setup");
    let outcome = timeout(LONG, run.wait()).await.unwrap();
    assert_eq!(outcome.code, 4);
    assert!(!outcome.success());
    assert_eq!(run.try_outcome(), Some(outcome.clone()));
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("setup-ok\r\n"), "{logged:?}");
    assert!(
        logged.contains("port=4100 term=xterm-256color"),
        "{logged:?}"
    );
    assert!(logged.contains("oops"), "{logged:?}");
    assert!(
        logged.contains(&dir.path().to_string_lossy().to_string()),
        "{logged:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn clean_environment() {
    let dir = TempDir::new();
    let m = manager();
    let id = m
        .spawn(
            opts(&dir, "ws")
                .inherit_env(false)
                .env("FOO", "bar")
                .command("echo \"[$FOO] [$TERM] [$LANG] [${CARGO_PKG_NAME:-unset}]\""),
        )
        .unwrap();
    timeout(LONG, m.wait(&id)).await.unwrap().unwrap();
    assert_eq!(
        m.tail_text(&id, 1).unwrap(),
        "[bar] [xterm-256color] [en_US.UTF-8] [unset]"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn login_shell_by_default() {
    let dir = TempDir::new();
    let m = PtyManager::default();
    assert!(m.config().login_shell);
    let id = m
        .spawn(opts(&dir, "ws").command("[[ -o login ]] && echo login-ok"))
        .unwrap();
    assert_eq!(timeout(LONG, m.wait(&id)).await.unwrap().unwrap(), 0);
    assert!(m.tail_text(&id, 50).unwrap().contains("login-ok"));
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_errors() {
    let dir = TempDir::new();
    let m = manager();
    let missing = dir.path().join("nope");
    assert!(matches!(
        m.spawn(SpawnOptions::new("ws", &missing)),
        Err(PtyError::InvalidCwd(_))
    ));
    assert!(matches!(
        m.spawn(opts(&dir, "ws").size(0, 24)),
        Err(PtyError::InvalidSize { .. })
    ));
    assert!(matches!(
        m.spawn(opts(&dir, "ws").shell("/nonexistent/shell")),
        Err(PtyError::Spawn(_))
    ));
    assert!(matches!(m.write("nope", "x"), Err(PtyError::NotFound(_))));
    assert!(matches!(m.ack("nope", 1), Err(PtyError::NotFound(_))));
    assert!(matches!(m.attach("nope"), Err(PtyError::NotFound(_))));
    assert!(m.list_all().is_empty());
}

#[test]
fn works_without_a_runtime() {
    let dir = TempDir::new();
    let m = manager();
    let id = m.spawn(opts(&dir, "ws").command("echo sync")).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    assert_eq!(rt.block_on(m.wait(&id)).unwrap(), 0);
    assert_eq!(m.tail_text(&id, 1).unwrap(), "sync");
}
