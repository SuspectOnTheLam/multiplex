//! A lean PTY with node-pty semantics, for bb's `TerminalPtyAdapter`.
//!
//! [`RawPty`] is the process half of bb's terminal stack: bb's
//! `TerminalManager` keeps its own batching, scrollback, sequence numbers and
//! flow control, so this type only spawns, reads, writes, resizes, pauses and
//! reports the exit, the way node-pty 1.2 does on macOS:
//!
//! - **Spawn**: `posix_spawn` with `POSIX_SPAWN_SETSID` and an `open` file
//!   action for the slave, so the child is a session leader that owns the
//!   terminal as its controlling tty (no helper binary, no `fork` of the
//!   host process). Same termios as node-pty (`IUTF8`, 38400 baud, the
//!   `c_cc` table), all signals reset to default with an empty mask, every
//!   other descriptor closed (`POSIX_SPAWN_CLOEXEC_DEFAULT` on macOS).
//!   `argv[0]` is the file as given; it is looked up in the child's `PATH`
//!   like `execvp`.
//! - **Output**: one I/O thread polls the master, reads up to 64 KiB at a
//!   time and appends the bytes, sanitized like `StringDecoder('utf8')`
//!   ([`crate::utf8`]), to a pending buffer. The owner is told through the
//!   `notify` callback (at most one outstanding notification) and pulls the
//!   bytes with [`RawPty::take_output`]. Notifications follow bb's output
//!   batching rule: right away after a quiet period or once 64 KiB are
//!   pending, otherwise at most every [`NOTIFY_INTERVAL`], so a stream of
//!   ~1 KiB tty reads costs one JS wakeup per batch instead of one per read.
//!   Reading stops while paused or while 1 MiB waits to be taken, which
//!   back-pressures the program through the kernel's tty buffer.
//! - **Exit**: a waiter thread reaps the child. The exit is ready once the
//!   master reports end of file, or 200 ms after the child was reaped (some
//!   background job may keep the terminal open), as node-pty's socket close
//!   timeout does; the master is closed then. [`RawPty::take_exit`] hands it
//!   out only after all output was taken. Exit codes follow node-pty:
//!   `exit_code` is the exit status (0 when killed), `signal` the
//!   terminating signal (0 when it exited).
//! - **Input**: written from the caller's thread when the kernel buffer has
//!   room, the rest queued and written by the I/O thread, in order.
//!
//! Unix only.

use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::{PtyError, Result};
use crate::pty::{SPAWN_LOCK, lock, validate_size};
use crate::utf8::{Utf8Sanitizer, char_boundary_near};

/// Bytes per `read` from the master.
pub const READ_CHUNK_BYTES: usize = 64 * 1024;
/// Reading stops while this much output waits to be taken.
pub const MAX_PENDING_BYTES: usize = 1024 * 1024;
/// After the child was reaped, how long to keep reading before the exit is
/// reported without end of file (node-pty `DESTROY_SOCKET_TIMEOUT_MS`).
pub const EXIT_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);
/// Minimum time between two output notifications while output streams
/// (bb's `DEFAULT_OUTPUT_BATCH_DELAY_MS`).
pub const NOTIFY_INTERVAL: Duration = Duration::from_millis(4);
/// Notify without waiting for [`NOTIFY_INTERVAL`] once this much is pending
/// (bb's `MAX_OUTPUT_CHUNK_BYTES`, which flushes a batch right away).
pub const NOTIFY_NOW_BYTES: usize = 64 * 1024;
/// `execvp`'s search path when the environment has no `PATH`.
const DEFAULT_SEARCH_PATH: &str = "/usr/bin:/bin";

#[cfg(target_os = "macos")]
const POSIX_SPAWN_SETSID: libc::c_int = 0x0400;
#[cfg(target_os = "linux")]
const POSIX_SPAWN_SETSID: libc::c_int = libc::POSIX_SPAWN_SETSID as libc::c_int;
#[cfg(target_os = "macos")]
const TIOCPTYGNAME: libc::c_ulong = 0x4080_7453;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn posix_spawn_file_actions_addchdir_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        path: *const libc::c_char,
    ) -> libc::c_int;
}
#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "musl")))]
use libc::posix_spawn_file_actions_addchdir_np;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn qos_class_self() -> libc::c_uint;
    fn pthread_set_qos_class_self_np(
        qos_class: libc::c_uint,
        relative_priority: libc::c_int,
    ) -> libc::c_int;
}

/// The calling thread's scheduling class. node-pty reads on the host's
/// event-loop thread; the I/O thread runs at that thread's QoS so it is not
/// pushed to efficiency cores under load.
#[cfg(target_os = "macos")]
fn current_qos() -> Option<libc::c_uint> {
    // SAFETY: no preconditions.
    Some(unsafe { qos_class_self() })
}

#[cfg(not(target_os = "macos"))]
fn current_qos() -> Option<libc::c_uint> {
    None
}

#[cfg(target_os = "macos")]
fn apply_qos(qos: Option<libc::c_uint>) {
    if let Some(qos) = qos {
        // SAFETY: changes only the calling thread's QoS class.
        unsafe { pthread_set_qos_class_self_np(qos, 0) };
    }
}

#[cfg(not(target_os = "macos"))]
fn apply_qos(_qos: Option<libc::c_uint>) {}

/// What to start.
#[derive(Debug, Clone)]
pub struct RawSpawnOptions {
    /// Program, absolute or looked up in the `PATH` of `env`.
    pub file: String,
    /// Arguments after `argv[0]` (which is `file`).
    pub args: Vec<String>,
    /// The complete environment, as `KEY=VALUE` strings.
    pub env: Vec<String>,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
}

/// How the child ended, in node-pty's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawExit {
    /// Exit status when the child exited, else 0.
    pub exit_code: i32,
    /// Terminating signal when the child was killed, else 0.
    pub signal: i32,
}

/// Called from the I/O thread when output or the exit is ready. At most one
/// call is outstanding: the next one comes after [`RawPty::take_output`]
/// returned `None`.
pub type Notify = Box<dyn Fn() + Send + Sync>;

struct WriteQueue {
    chunks: VecDeque<Vec<u8>>,
    offset: usize,
}

struct State {
    master: Option<OwnedFd>,
    pending: Vec<u8>,
    pending_offset: usize,
    sanitizer: Utf8Sanitizer,
    notified: bool,
    /// The last notification closed a batch interval: a partial chunk may
    /// be taken. After a size-triggered notification only full chunks go
    /// out until the interval ends (bb flushes a partial batch after 4 ms).
    batch_due: bool,
    last_notify: Option<Instant>,
    notify_at: Option<Instant>,
    paused: bool,
    eof: bool,
    reaped: Option<(RawExit, Instant)>,
    io_done: bool,
    exit_taken: bool,
    closed: bool,
    writes: WriteQueue,
}

impl State {
    fn pending_len(&self) -> usize {
        self.pending.len() - self.pending_offset
    }

    /// When new output should be announced: now, or at the end of the
    /// current batch interval.
    fn output_notify_at(&self, now: Instant) -> Option<Instant> {
        if self.notified || self.pending_len() == 0 {
            return None;
        }
        match self.last_notify {
            Some(last) if self.pending_len() < NOTIFY_NOW_BYTES => {
                Some((last + NOTIFY_INTERVAL).max(now))
            }
            _ => Some(now),
        }
    }

    fn interval_elapsed(&self, now: Instant) -> bool {
        self.last_notify
            .is_none_or(|last| now.saturating_duration_since(last) >= NOTIFY_INTERVAL)
    }

    fn partial_take_allowed(&self, now: Instant) -> bool {
        self.batch_due || self.eof || self.io_done || self.interval_elapsed(now)
    }
}

struct Shared {
    pid: libc::pid_t,
    state: Mutex<State>,
    notify: Mutex<Option<Notify>>,
    reaped: AtomicBool,
    wake_read: OwnedFd,
    wake_write: OwnedFd,
}

impl Shared {
    fn wake(&self) {
        let byte = 1u8;
        // SAFETY: writes one byte from a valid buffer to our own pipe. A
        // full pipe (EAGAIN) already guarantees a wakeup.
        unsafe { libc::write(self.wake_write.as_raw_fd(), (&byte as *const u8).cast(), 1) };
    }

    fn drain_wake(&self) {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: reads into a valid buffer from our own non-blocking pipe.
            let n = unsafe {
                libc::read(
                    self.wake_read.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n <= 0 {
                return;
            }
        }
    }

    /// Calls `notify` unless a call is outstanding. Takes the state lock
    /// guard by value so the callback runs without it.
    fn notify_locked(&self, mut st: std::sync::MutexGuard<'_, State>) {
        if st.notified {
            return;
        }
        let now = Instant::now();
        st.batch_due = st.eof || st.io_done || st.interval_elapsed(now);
        st.notified = true;
        st.notify_at = None;
        st.last_notify = Some(now);
        drop(st);
        if let Some(notify) = lock(&self.notify).as_ref() {
            notify();
        }
    }
}

/// A running (or finished) PTY. Dropping it closes it like [`RawPty::close`].
pub struct RawPty {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for RawPty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawPty")
            .field("pid", &self.shared.pid)
            .finish_non_exhaustive()
    }
}

fn last_error(what: &str) -> PtyError {
    let e = io::Error::last_os_error();
    PtyError::Spawn(format!("{what}: {e}"))
}

fn cstring(value: &str, what: &str) -> Result<CString> {
    CString::new(value).map_err(|_| PtyError::Spawn(format!("{what} contains a NUL byte")))
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor we own.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags == -1 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor we own.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags == -1 || libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn wake_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has room for the two descriptors pipe returns.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe returned two fresh descriptors that we now own.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [&read, &write] {
        set_cloexec(fd.as_raw_fd())?;
        set_nonblocking(fd.as_raw_fd())?;
    }
    Ok((read, write))
}

/// The termios node-pty applies (`pty.cc` `PtyFork`, utf8 encoding).
fn node_pty_termios() -> libc::termios {
    // SAFETY: termios is plain old data; all-zero is a valid value.
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    t.c_iflag = libc::ICRNL | libc::IXON | libc::IXANY | libc::IMAXBEL | libc::BRKINT;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        t.c_iflag |= libc::IUTF8;
    }
    t.c_oflag = libc::OPOST | libc::ONLCR;
    t.c_cflag = libc::CREAD | libc::CS8 | libc::HUPCL;
    t.c_lflag = libc::ICANON
        | libc::ISIG
        | libc::IEXTEN
        | libc::ECHO
        | libc::ECHOE
        | libc::ECHOK
        | libc::ECHOKE
        | libc::ECHOCTL;
    t.c_cc[libc::VEOF] = 4;
    t.c_cc[libc::VEOL] = 0xff;
    t.c_cc[libc::VEOL2] = 0xff;
    t.c_cc[libc::VERASE] = 0x7f;
    t.c_cc[libc::VWERASE] = 23;
    t.c_cc[libc::VKILL] = 21;
    t.c_cc[libc::VREPRINT] = 18;
    t.c_cc[libc::VINTR] = 3;
    t.c_cc[libc::VQUIT] = 0x1c;
    t.c_cc[libc::VSUSP] = 26;
    t.c_cc[libc::VSTART] = 17;
    t.c_cc[libc::VSTOP] = 19;
    t.c_cc[libc::VLNEXT] = 22;
    t.c_cc[libc::VDISCARD] = 15;
    t.c_cc[libc::VMIN] = 1;
    t.c_cc[libc::VTIME] = 0;
    #[cfg(target_os = "macos")]
    {
        t.c_cc[libc::VDSUSP] = 25;
        t.c_cc[libc::VSTATUS] = 20;
    }
    // SAFETY: `t` is a valid termios.
    unsafe {
        libc::cfsetispeed(&mut t, libc::B38400);
        libc::cfsetospeed(&mut t, libc::B38400);
    }
    t
}

fn winsize(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: access only reads the NUL-terminated path.
    let executable = unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0;
    executable && path.is_file()
}

/// `execvp`'s lookup, with the child's `PATH`.
fn resolve_program(file: &str, env: &[String], cwd: &Path) -> Result<PathBuf> {
    if file.is_empty() {
        return Err(PtyError::Spawn("empty program".into()));
    }
    if file.contains('/') {
        let path = Path::new(file);
        let full = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        return if is_executable_file(&full) {
            Ok(full)
        } else {
            Err(PtyError::Spawn(format!("{file}: not an executable file")))
        };
    }
    let search = env
        .iter()
        .rev()
        .find_map(|entry| entry.strip_prefix("PATH="))
        .unwrap_or(DEFAULT_SEARCH_PATH);
    for dir in search.split(':') {
        let dir = if dir.is_empty() { "." } else { dir };
        let base = Path::new(dir);
        let base = if base.is_absolute() {
            base.to_path_buf()
        } else {
            cwd.join(base)
        };
        let candidate = base.join(file);
        if is_executable_file(&candidate) {
            return Ok(candidate);
        }
    }
    Err(PtyError::Spawn(format!("{file}: not found in PATH")))
}

struct SpawnAttrs {
    actions: libc::posix_spawn_file_actions_t,
    attrs: libc::posix_spawnattr_t,
}

impl SpawnAttrs {
    fn new() -> Result<Self> {
        // SAFETY: both are initialized by their init functions before use
        // and destroyed in Drop.
        unsafe {
            let mut actions: libc::posix_spawn_file_actions_t = std::mem::zeroed();
            let mut attrs: libc::posix_spawnattr_t = std::mem::zeroed();
            if libc::posix_spawn_file_actions_init(&mut actions) != 0 {
                return Err(last_error("posix_spawn_file_actions_init"));
            }
            if libc::posix_spawnattr_init(&mut attrs) != 0 {
                libc::posix_spawn_file_actions_destroy(&mut actions);
                return Err(last_error("posix_spawnattr_init"));
            }
            Ok(SpawnAttrs { actions, attrs })
        }
    }
}

impl Drop for SpawnAttrs {
    fn drop(&mut self) {
        // SAFETY: both were initialized in `new`.
        unsafe {
            libc::posix_spawn_file_actions_destroy(&mut self.actions);
            libc::posix_spawnattr_destroy(&mut self.attrs);
        }
    }
}

fn check(code: libc::c_int, what: &str) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(PtyError::Spawn(format!(
            "{what}: {}",
            io::Error::from_raw_os_error(code)
        )))
    }
}

fn open_master() -> Result<(OwnedFd, CString)> {
    // SAFETY: plain libc calls on a descriptor we own; the name buffer is
    // large enough for TIOCPTYGNAME (128 bytes) and ptsname_r.
    unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        if fd == -1 {
            return Err(last_error("posix_openpt"));
        }
        let master = OwnedFd::from_raw_fd(fd);
        if libc::grantpt(fd) == -1 {
            return Err(last_error("grantpt"));
        }
        if libc::unlockpt(fd) == -1 {
            return Err(last_error("unlockpt"));
        }
        let mut name = [0 as libc::c_char; 128];
        #[cfg(target_os = "macos")]
        let ok = libc::ioctl(fd, TIOCPTYGNAME, name.as_mut_ptr()) != -1;
        #[cfg(not(target_os = "macos"))]
        let ok = libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) == 0;
        if !ok {
            return Err(last_error("slave pty name"));
        }
        let name = CStr::from_ptr(name.as_ptr()).to_owned();
        Ok((master, name))
    }
}

fn decode_wait_status(status: libc::c_int) -> RawExit {
    let mut exit = RawExit {
        exit_code: 0,
        signal: 0,
    };
    if libc::WIFEXITED(status) {
        exit.exit_code = libc::WEXITSTATUS(status);
    }
    if libc::WIFSIGNALED(status) {
        exit.signal = libc::WTERMSIG(status);
    }
    exit
}

fn wait_for_exit(pid: libc::pid_t) -> RawExit {
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: status is a valid out-pointer; pid is our child.
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r == pid {
            return decode_wait_status(status);
        }
        if r == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return RawExit {
            exit_code: 0,
            signal: 0,
        };
    }
}

impl RawPty {
    /// Opens a PTY and starts `options.file` on it.
    pub fn spawn(options: RawSpawnOptions, notify: Notify) -> Result<RawPty> {
        validate_size(options.cols, options.rows)?;
        if !options.cwd.is_dir() {
            return Err(PtyError::InvalidCwd(options.cwd.clone()));
        }
        let program = resolve_program(&options.file, &options.env, &options.cwd)?;
        let program_c = cstring(&program.to_string_lossy(), "program")?;
        let cwd_c = CString::new(options.cwd.as_os_str().as_bytes())
            .map_err(|_| PtyError::Spawn("cwd contains a NUL byte".into()))?;
        let mut argv_c = vec![cstring(&options.file, "argv[0]")?];
        for arg in &options.args {
            argv_c.push(cstring(arg, "argument")?);
        }
        let env_c = options
            .env
            .iter()
            .map(|entry| cstring(entry, "environment entry"))
            .collect::<Result<Vec<_>>>()?;
        let mut argv: Vec<*mut libc::c_char> =
            argv_c.iter().map(|s| s.as_ptr().cast_mut()).collect();
        argv.push(std::ptr::null_mut());
        let mut envp: Vec<*mut libc::c_char> =
            env_c.iter().map(|s| s.as_ptr().cast_mut()).collect();
        envp.push(std::ptr::null_mut());

        let (wake_read, wake_write) =
            wake_pipe().map_err(|e| PtyError::Spawn(format!("wake pipe: {e}")))?;

        let (master, pid) = {
            let _guard = lock(&SPAWN_LOCK);
            let (master, slave_name) = open_master()?;
            // Our own slave descriptor carries the termios and size into the
            // child's open (a pty resets its settings on the first open), and
            // closes right after the spawn.
            // SAFETY: open/tcsetattr/ioctl on descriptors we own, with valid
            // pointers.
            let slave = unsafe {
                let fd = libc::open(
                    slave_name.as_ptr(),
                    libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
                );
                if fd == -1 {
                    return Err(last_error("open slave pty"));
                }
                OwnedFd::from_raw_fd(fd)
            };
            let termios = node_pty_termios();
            let size = winsize(options.cols, options.rows);
            // SAFETY: valid descriptor and pointers.
            unsafe {
                if libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &termios) == -1 {
                    return Err(last_error("tcsetattr"));
                }
                if libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &size) == -1 {
                    return Err(last_error("ioctl(TIOCSWINSZ)"));
                }
            }
            set_nonblocking(master.as_raw_fd())
                .map_err(|e| PtyError::Spawn(format!("non-blocking master: {e}")))?;

            let mut sa = SpawnAttrs::new()?;
            let mut pid: libc::pid_t = 0;
            // SAFETY: every pointer is valid for the duration of the call;
            // argv and envp are NULL-terminated arrays of C strings that
            // outlive it.
            unsafe {
                let mut all: libc::sigset_t = std::mem::zeroed();
                let mut none: libc::sigset_t = std::mem::zeroed();
                libc::sigfillset(&mut all);
                libc::sigemptyset(&mut none);
                #[allow(unused_mut)]
                let mut flags =
                    libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSID;
                #[cfg(target_os = "macos")]
                {
                    flags |= libc::POSIX_SPAWN_CLOEXEC_DEFAULT;
                }
                check(
                    libc::posix_spawnattr_setflags(&mut sa.attrs, flags as libc::c_short),
                    "posix_spawnattr_setflags",
                )?;
                check(
                    libc::posix_spawnattr_setsigdefault(&mut sa.attrs, &all),
                    "posix_spawnattr_setsigdefault",
                )?;
                check(
                    libc::posix_spawnattr_setsigmask(&mut sa.attrs, &none),
                    "posix_spawnattr_setsigmask",
                )?;
                // Opening the slave as a session leader without a terminal
                // makes it the controlling terminal.
                check(
                    libc::posix_spawn_file_actions_addopen(
                        &mut sa.actions,
                        0,
                        slave_name.as_ptr(),
                        libc::O_RDWR,
                        0,
                    ),
                    "posix_spawn_file_actions_addopen",
                )?;
                check(
                    libc::posix_spawn_file_actions_adddup2(&mut sa.actions, 0, 1),
                    "posix_spawn_file_actions_adddup2",
                )?;
                check(
                    libc::posix_spawn_file_actions_adddup2(&mut sa.actions, 0, 2),
                    "posix_spawn_file_actions_adddup2",
                )?;
                check(
                    posix_spawn_file_actions_addchdir_np(&mut sa.actions, cwd_c.as_ptr()),
                    "posix_spawn_file_actions_addchdir_np",
                )?;
                let mut code;
                loop {
                    code = libc::posix_spawn(
                        &mut pid,
                        program_c.as_ptr(),
                        &sa.actions,
                        &sa.attrs,
                        argv.as_ptr(),
                        envp.as_ptr(),
                    );
                    if code != libc::EINTR {
                        break;
                    }
                }
                check(code, &format!("posix_spawn {}", program.display()))?;
            }
            drop(slave);
            (master, pid)
        };

        let shared = Arc::new(Shared {
            pid,
            state: Mutex::new(State {
                master: Some(master),
                pending: Vec::new(),
                pending_offset: 0,
                sanitizer: Utf8Sanitizer::new(),
                notified: false,
                batch_due: false,
                last_notify: None,
                notify_at: None,
                paused: false,
                eof: false,
                reaped: None,
                io_done: false,
                exit_taken: false,
                closed: false,
                writes: WriteQueue {
                    chunks: VecDeque::new(),
                    offset: 0,
                },
            }),
            notify: Mutex::new(Some(notify)),
            reaped: AtomicBool::new(false),
            wake_read,
            wake_write,
        });

        let short = pid.to_string();
        let qos = current_qos();
        let started = (|| -> io::Result<()> {
            let me = Arc::clone(&shared);
            std::thread::Builder::new()
                .name(format!("mx-rawpty-wait-{short}"))
                .stack_size(64 * 1024)
                .spawn(move || waiter_loop(me))?;
            let me = Arc::clone(&shared);
            std::thread::Builder::new()
                .name(format!("mx-rawpty-io-{short}"))
                .spawn(move || {
                    apply_qos(qos);
                    io_loop(me)
                })?;
            Ok(())
        })();
        if let Err(e) = started {
            // SAFETY: signals our own child's process group.
            unsafe { libc::killpg(pid, libc::SIGKILL) };
            if !shared.reaped.load(Ordering::SeqCst) {
                wait_for_exit(pid);
            }
            return Err(PtyError::Io(e));
        }
        Ok(RawPty { shared })
    }

    pub fn pid(&self) -> i32 {
        self.shared.pid
    }

    /// Up to about `max_bytes` of output (never splitting a UTF-8
    /// character), or `None` when nothing is ready. A chunk smaller than
    /// `max_bytes` is only handed out once its batch interval ended (or at
    /// end of file); until then `None`, and the notification comes back
    /// when it is ready. `None` also re-arms the notification.
    pub fn take_output(&self, max_bytes: usize) -> Option<Vec<u8>> {
        let mut st = lock(&self.shared.state);
        let available = st.pending_len();
        if available == 0 {
            st.notified = false;
            return None;
        }
        let now = Instant::now();
        if available < max_bytes && !st.partial_take_allowed(now) {
            st.notified = false;
            st.notify_at = st.last_notify.map(|last| last + NOTIFY_INTERVAL);
            drop(st);
            self.shared.wake();
            return None;
        }
        let was_full = available >= MAX_PENDING_BYTES;
        let start = st.pending_offset;
        let out = if start == 0 && available <= max_bytes {
            std::mem::take(&mut st.pending)
        } else {
            let n = char_boundary_near(&st.pending[start..], max_bytes.max(1));
            let out = st.pending[start..start + n].to_vec();
            st.pending_offset += n;
            if st.pending_offset == st.pending.len() {
                st.pending.clear();
                st.pending_offset = 0;
            } else if st.pending_offset >= MAX_PENDING_BYTES {
                let offset = st.pending_offset;
                st.pending.drain(..offset);
                st.pending_offset = 0;
            }
            out
        };
        drop(st);
        if was_full {
            self.shared.wake();
        }
        Some(out)
    }

    /// The exit, once: after end of file (or the drain timeout) and after
    /// every byte of output was taken.
    pub fn take_exit(&self) -> Option<RawExit> {
        let mut st = lock(&self.shared.state);
        if st.exit_taken || !st.io_done || st.closed || st.pending_len() > 0 {
            return None;
        }
        let (exit, _) = st.reaped?;
        st.exit_taken = true;
        drop(st);
        lock(&self.shared.notify).take();
        Some(exit)
    }

    /// Queues `data` for the terminal's input. Dropped once the PTY is
    /// closed or the master hung up.
    pub fn write(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut st = lock(&self.shared.state);
        let Some(fd) = st.master.as_ref().map(AsRawFd::as_raw_fd) else {
            return;
        };
        if st.closed {
            return;
        }
        let mut written = 0;
        if st.writes.chunks.is_empty() {
            match write_some(fd, data) {
                WriteResult::Wrote(n) => written = n,
                WriteResult::WouldBlock => {}
                WriteResult::Failed => return,
            }
        }
        if written < data.len() {
            st.writes.chunks.push_back(data[written..].to_vec());
            drop(st);
            self.shared.wake();
        }
    }

    /// Sets the terminal size (the kernel sends SIGWINCH). A no-op once the
    /// master is closed.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        validate_size(cols, rows)?;
        let st = lock(&self.shared.state);
        if let Some(master) = st.master.as_ref() {
            let size = winsize(cols, rows);
            // SAFETY: valid descriptor and pointer.
            if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) } == -1 {
                return Err(PtyError::Io(io::Error::last_os_error()));
            }
        }
        Ok(())
    }

    pub fn pause(&self) {
        lock(&self.shared.state).paused = true;
    }

    pub fn resume(&self) {
        let mut st = lock(&self.shared.state);
        if !st.paused {
            return;
        }
        st.paused = false;
        drop(st);
        self.shared.wake();
    }

    /// Whether the child was reaped.
    pub fn has_exited(&self) -> bool {
        self.shared.reaped.load(Ordering::SeqCst)
    }

    /// Sends `signal` to the child (not its group) unless it was reaped.
    pub fn kill(&self, signal: i32) -> bool {
        if self.has_exited() || self.shared.pid <= 1 {
            return false;
        }
        // SAFETY: signals our own, not yet reaped, child.
        unsafe { libc::kill(self.shared.pid, signal) == 0 }
    }

    /// node-pty `destroy()`: stop reading, close the master, send SIGHUP to
    /// the child if it still runs. No notifications afterwards. Idempotent.
    pub fn close(&self) {
        let mut st = lock(&self.shared.state);
        if st.closed {
            return;
        }
        st.closed = true;
        st.pending.clear();
        st.pending_offset = 0;
        st.writes.chunks.clear();
        drop(st);
        lock(&self.shared.notify).take();
        self.shared.wake();
        self.kill(libc::SIGHUP);
    }
}

impl Drop for RawPty {
    fn drop(&mut self) {
        self.close();
    }
}

enum WriteResult {
    Wrote(usize),
    WouldBlock,
    Failed,
}

fn write_some(fd: RawFd, data: &[u8]) -> WriteResult {
    loop {
        // SAFETY: writes from a valid buffer to a descriptor we own.
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if n >= 0 {
            return WriteResult::Wrote(n as usize);
        }
        match io::Error::last_os_error().kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => return WriteResult::WouldBlock,
            _ => return WriteResult::Failed,
        }
    }
}

fn flush_writes(fd: RawFd, writes: &mut WriteQueue) {
    while let Some(front) = writes.chunks.front() {
        match write_some(fd, &front[writes.offset..]) {
            WriteResult::Wrote(n) => {
                writes.offset += n;
                if writes.offset >= front.len() {
                    writes.chunks.pop_front();
                    writes.offset = 0;
                }
            }
            WriteResult::WouldBlock => return,
            WriteResult::Failed => {
                writes.chunks.clear();
                writes.offset = 0;
                return;
            }
        }
    }
}

fn waiter_loop(shared: Arc<Shared>) {
    let exit = wait_for_exit(shared.pid);
    shared.reaped.store(true, Ordering::SeqCst);
    lock(&shared.state).reaped = Some((exit, Instant::now()));
    shared.wake();
}

/// Reads what the master has (up to one buffer; a short read means the
/// kernel queue is drained, as libuv assumes), then appends it under one
/// lock and announces it by the batching rule.
fn read_available(shared: &Shared, master_fd: RawFd, buf: &mut [u8]) {
    let mut filled = 0;
    let mut eof = false;
    while filled < buf.len() {
        // SAFETY: reads into the unfilled part of our buffer from the
        // master, which only this thread closes.
        let n = unsafe {
            libc::read(
                master_fd,
                buf[filled..].as_mut_ptr().cast(),
                buf.len() - filled,
            )
        };
        if n > 0 {
            let requested = buf.len() - filled;
            filled += n as usize;
            if (n as usize) < requested {
                break;
            }
            continue;
        }
        if n < 0 {
            match io::Error::last_os_error().kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => break,
                _ => {}
            }
        }
        // 0 or EIO: every holder of the slave closed it.
        eof = true;
        break;
    }
    let mut st = lock(&shared.state);
    if st.closed {
        return;
    }
    let State {
        sanitizer, pending, ..
    } = &mut *st;
    if filled > 0 {
        sanitizer.push(&buf[..filled], pending);
    }
    if eof {
        sanitizer.finish(pending);
        st.eof = true;
        if st.pending_len() > 0 {
            shared.notify_locked(st);
        }
        return;
    }
    let now = Instant::now();
    match st.output_notify_at(now) {
        Some(at) if at <= now => shared.notify_locked(st),
        Some(at) => st.notify_at = Some(at),
        None => {}
    }
}

fn io_loop(shared: Arc<Shared>) {
    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    loop {
        let (master_fd, events, timeout_ms) = {
            let mut st = lock(&shared.state);
            if st.closed {
                st.master = None;
                st.io_done = true;
                return;
            }
            let now = Instant::now();
            if st.notify_at.is_some_and(|at| at <= now) {
                st.notify_at = None;
                if !st.notified && st.pending_len() > 0 {
                    shared.notify_locked(st);
                    continue;
                }
            }
            let mut timeout_ms: libc::c_int = -1;
            if let Some((_, reaped_at)) = st.reaped {
                let waited = reaped_at.elapsed();
                if st.eof || waited >= EXIT_DRAIN_TIMEOUT {
                    if !st.eof {
                        st.sanitizer.discard();
                    }
                    st.master = None;
                    st.io_done = true;
                    shared.notify_locked(st);
                    return;
                }
                let left = EXIT_DRAIN_TIMEOUT - waited;
                timeout_ms = left.as_millis().clamp(1, 1_000) as libc::c_int;
            }
            let want_read = !st.eof && !st.paused && st.pending_len() < MAX_PENDING_BYTES;
            let want_write = !st.writes.chunks.is_empty();
            let mut events: libc::c_short = 0;
            if want_read {
                events |= libc::POLLIN;
            }
            if want_write {
                events |= libc::POLLOUT;
            }
            let fd = match (&st.master, events) {
                (Some(master), e) if e != 0 => master.as_raw_fd(),
                _ => -1,
            };
            if let Some(at) = st.notify_at {
                let left = at.saturating_duration_since(now);
                let left_ms = (left.as_micros().div_ceil(1000)).clamp(1, 1_000) as libc::c_int;
                timeout_ms = if timeout_ms < 0 {
                    left_ms
                } else {
                    timeout_ms.min(left_ms)
                };
            }
            (fd, events, timeout_ms)
        };

        let mut fds = [
            libc::pollfd {
                fd: shared.wake_read.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: master_fd,
                events,
                revents: 0,
            },
        ];
        // SAFETY: `fds` is a valid array of two pollfd; a negative fd is
        // ignored by poll.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) };
        if r == -1 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        if fds[0].revents != 0 {
            shared.drain_wake();
        }
        let revents = fds[1].revents;
        if master_fd < 0 || revents == 0 {
            continue;
        }
        let ready_for_read =
            revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0;
        if events & libc::POLLIN != 0 && ready_for_read {
            read_available(&shared, master_fd, &mut buf);
        }
        if events & libc::POLLOUT != 0 && revents != 0 {
            let mut st = lock(&shared.state);
            if let Some(fd) = st.master.as_ref().map(AsRawFd::as_raw_fd) {
                flush_writes(fd, &mut st.writes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn env() -> Vec<String> {
        vec![
            "PATH=/usr/bin:/bin".to_string(),
            "TERM=xterm-256color".to_string(),
            "LANG=en_US.UTF-8".to_string(),
        ]
    }

    struct Run {
        output: Vec<u8>,
        exit: RawExit,
    }

    fn spawn_with(file: &str, args: &[&str], cwd: &Path) -> (RawPty, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let pty = RawPty::spawn(
            RawSpawnOptions {
                file: file.into(),
                args: args.iter().map(|s| s.to_string()).collect(),
                env: env(),
                cwd: cwd.to_path_buf(),
                cols: 80,
                rows: 24,
            },
            Box::new(move || {
                let _ = lock(&tx).send(());
            }),
        )
        .expect("spawn");
        (pty, rx)
    }

    fn collect(pty: &RawPty, rx: &mpsc::Receiver<()>) -> Run {
        let mut output = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            while let Some(chunk) = pty.take_output(64 * 1024) {
                output.extend_from_slice(&chunk);
            }
            if let Some(exit) = pty.take_exit() {
                return Run { output, exit };
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out; output so far: {output:?}");
            let _ = rx.recv_timeout(left.min(Duration::from_millis(100)));
        }
    }

    fn run(script: &str) -> Run {
        let (pty, rx) = spawn_with("sh", &["-c", script], Path::new("/"));
        collect(&pty, &rx)
    }

    #[test]
    fn runs_a_command_and_reports_its_exit_code() {
        let r = run("printf 'hello\\n'; exit 3");
        assert_eq!(r.output, b"hello\r\n");
        assert_eq!(
            r.exit,
            RawExit {
                exit_code: 3,
                signal: 0
            }
        );
    }

    #[test]
    fn has_a_controlling_terminal_and_its_own_session() {
        let r = run("exec 3</dev/tty && echo ctty; stty size; ps -o pid=,pgid=,sess= -p $$");
        let text = String::from_utf8_lossy(&r.output).replace('\r', "");
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("ctty"));
        assert_eq!(lines.next(), Some("24 80"));
        let ids: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
        assert_eq!(ids[0], ids[1], "child leads its process group: {ids:?}");
    }

    #[test]
    fn signals_report_the_signal_and_exit_code_zero() {
        let (pty, rx) = spawn_with("sh", &["-c", "echo ready; sleep 30"], Path::new("/"));
        let mut seen = Vec::new();
        while !seen.ends_with(b"ready\r\n") {
            let _ = rx.recv_timeout(Duration::from_millis(100));
            while let Some(chunk) = pty.take_output(1024) {
                seen.extend_from_slice(&chunk);
            }
        }
        assert!(pty.kill(libc::SIGTERM));
        let r = collect(&pty, &rx);
        assert_eq!(
            r.exit,
            RawExit {
                exit_code: 0,
                signal: libc::SIGTERM
            }
        );
        assert!(pty.has_exited());
        assert!(!pty.kill(libc::SIGTERM), "no signals after reaping");
    }

    #[test]
    fn input_resize_cwd_and_environment() {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let (pty, rx) = spawn_with(
            "/bin/sh",
            &[
                "-c",
                "read line; stty size; printf '%s|%s|%s\\n' \"$line\" \"$(pwd -P)\" \"$TERM\"",
            ],
            &dir,
        );
        pty.resize(100, 30).unwrap();
        pty.write(b"typed\n");
        let r = collect(&pty, &rx);
        let text = String::from_utf8_lossy(&r.output).replace('\r', "");
        assert!(text.contains("30 100\n"), "{text}");
        assert!(
            text.contains(&format!("typed|{}|xterm-256color\n", dir.display())),
            "{text}"
        );
    }

    #[test]
    fn invalid_utf8_is_sanitized_and_splits_are_joined() {
        let r = run("printf 'a\\377b'; printf '\\360\\237'; sleep 0.05; printf '\\230\\200z'");
        assert_eq!(r.output, "a\u{FFFD}b😀z".as_bytes());
    }

    #[test]
    fn pause_back_pressures_and_resume_delivers_everything() {
        let (pty, rx) = spawn_with(
            "sh",
            &[
                "-c",
                "head -c 3000000 /dev/zero | tr '\\0' x; echo; echo END",
            ],
            Path::new("/"),
        );
        pty.pause();
        std::thread::sleep(Duration::from_millis(300));
        let mut total = 0;
        while let Some(chunk) = pty.take_output(64 * 1024) {
            total += chunk.len();
        }
        assert!(total <= MAX_PENDING_BYTES + READ_CHUNK_BYTES, "{total}");
        pty.resume();
        let r = collect(&pty, &rx);
        let all = total + r.output.len();
        assert_eq!(all, 3_000_000 + "\r\nEND\r\n".len());
        assert_eq!(r.exit.exit_code, 0);
    }

    #[test]
    fn exit_waits_for_output_to_be_taken() {
        let (pty, rx) = spawn_with("sh", &["-c", "echo done"], Path::new("/"));
        let _ = rx.recv_timeout(Duration::from_secs(5));
        while !lock(&pty.shared.state).io_done {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(pty.take_exit(), None, "output first");
        assert_eq!(pty.take_output(1024).as_deref(), Some(&b"done\r\n"[..]));
        assert!(pty.take_exit().is_some());
        assert_eq!(pty.take_exit(), None, "only once");
    }

    #[test]
    fn batches_tty_reads_into_few_chunks() {
        let (pty, rx) = spawn_with(
            "sh",
            &[
                "-c",
                "head -c 200000 /dev/zero | tr '\\0' x; sleep 0.3; printf tail",
            ],
            Path::new("/"),
        );
        let mut sizes = Vec::new();
        let mut output = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let exit = loop {
            while let Some(chunk) = pty.take_output(64 * 1024) {
                sizes.push(chunk.len());
                output.extend_from_slice(&chunk);
            }
            if let Some(exit) = pty.take_exit() {
                break exit;
            }
            assert!(Instant::now() < deadline, "{sizes:?}");
            let _ = rx.recv_timeout(Duration::from_millis(50));
        };
        assert_eq!(exit.exit_code, 0);
        assert_eq!(output.len(), 200_000 + 4);
        assert!(output.ends_with(b"tail"));
        assert!(sizes.iter().all(|&n| n <= 64 * 1024), "{sizes:?}");
        assert!(
            sizes.len() <= 200_000 / 4096,
            "one chunk per batch: {sizes:?}"
        );
        assert_eq!(sizes.last(), Some(&4), "{sizes:?}");
    }

    #[test]
    fn background_job_holding_the_terminal_does_not_delay_exit_long() {
        let started = Instant::now();
        let r = run("sleep 5 & echo bye");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(r.exit.exit_code, 0);
        assert!(r.output.starts_with(b"bye"));
    }

    #[test]
    fn close_hangs_up_a_running_child() {
        let (pty, _rx) = spawn_with("sh", &["-c", "sleep 30"], Path::new("/"));
        let pid = pty.pid();
        pty.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pty.has_exited() {
            assert!(Instant::now() < deadline, "child {pid} still running");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(pty.take_exit(), None);
        assert_eq!(pty.take_output(10), None);
    }

    #[test]
    fn missing_programs_and_cwds_fail_to_spawn() {
        let opts = |file: &str, cwd: &str| RawSpawnOptions {
            file: file.into(),
            args: vec![],
            env: env(),
            cwd: cwd.into(),
            cols: 80,
            rows: 24,
        };
        assert!(RawPty::spawn(opts("definitely-not-a-program-mx", "/"), Box::new(|| {})).is_err());
        assert!(RawPty::spawn(opts("sh", "/definitely/not/a/dir"), Box::new(|| {})).is_err());
    }

    #[test]
    fn program_lookup_uses_the_child_path() {
        let env = vec!["PATH=/nonexistent:/bin".to_string()];
        assert_eq!(
            resolve_program("sh", &env, Path::new("/")).unwrap(),
            PathBuf::from("/bin/sh")
        );
        assert!(resolve_program("sh", &["PATH=/nonexistent".to_string()], Path::new("/")).is_err());
        assert_eq!(
            resolve_program("/bin/sh", &[], Path::new("/")).unwrap(),
            PathBuf::from("/bin/sh")
        );
    }
}
