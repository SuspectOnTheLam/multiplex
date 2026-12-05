"""Shared helpers for the live end-to-end scenarios (see README.md here)."""
import atexit, base64, json, os, signal, socket, subprocess, sys, tempfile, threading, time, uuid

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", ".."))
MODEL = "claude-haiku-5-5"
TARGET = os.environ.get("CARGO_TARGET_DIR", os.path.expanduser("~/.cache/multiplex/cargo-target"))
BIN = os.environ.get("MX_DAEMON_BIN") or os.path.join(TARGET, os.environ.get("MXD_PROFILE", "debug"), "multiplexd")
AGENT = os.environ.get("MX_AGENT_PATH") or os.path.join(ROOT, "sidecar", "dist", "mx-agent")
# A short base dir: Unix socket paths are limited to 104 bytes.
T = tempfile.mkdtemp(prefix="mx-e2e.", dir="/tmp")
CAP = os.path.join(T, "capture")
DATA, REPO, WSROOT = f"{T}/data", f"{T}/repo", f"{T}/ws"
for _p in (CAP, DATA, REPO, WSROOT):
    os.makedirs(_p, exist_ok=True)
ENV = dict(os.environ, MULTIPLEX_DATA_DIR=DATA, MX_AGENT_PATH=AGENT, MULTIPLEX_IDLE_EXIT_SECS="3600")
ENV.pop("MX_AGENT_SCRIPT", None)
def log(*a):
    print(time.strftime("%H:%M:%S"), *a, flush=True)


class RpcError(Exception):
    def __init__(self, err):
        super().__init__(json.dumps(err))
        self.err = err

    @property
    def reason(self):
        return (self.err.get("data") or {}).get("reason")


class Conn:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.connect(path)
        self.lock = threading.Condition()
        self.next_id = 1
        self.responses = {}
        self.events = []
        self.frames = open(os.path.join(CAP, "frames.jsonl"), "a")
        self.t = threading.Thread(target=self._read, daemon=True)
        self.t.start()

    def _read(self):
        buf = b""
        while True:
            try:
                chunk = self.s.recv(65536)
            except OSError:
                break
            if not chunk:
                break
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                if not line.strip():
                    continue
                msg = json.loads(line)
                with self.lock:
                    self.frames.write(line.decode() + "\n")
                    self.frames.flush()
                    if "id" in msg and ("result" in msg or "error" in msg):
                        self.responses[msg["id"]] = msg
                    elif msg.get("method") == "event":
                        self.events.append(msg["params"])
                    self.lock.notify_all()
        with self.lock:
            self.closed = True
            self.lock.notify_all()

    def call(self, method, params=None, timeout=120):
        with self.lock:
            i = self.next_id
            self.next_id += 1
        req = {"jsonrpc": "2.0", "id": i, "method": method}
        if params is not None:
            req["params"] = params
        line = json.dumps(req)
        with self.lock:
            self.frames.write(">> " + line + "\n")
        self.s.sendall(line.encode() + b"\n")
        deadline = time.time() + timeout
        with self.lock:
            while i not in self.responses:
                left = deadline - time.time()
                if left <= 0:
                    raise TimeoutError(f"{method} timed out")
                self.lock.wait(left)
            r = self.responses.pop(i)
        if "error" in r:
            raise RpcError(r["error"])
        return r["result"]

    def wait_event(self, pred, timeout=120, what="event", start=0):
        deadline = time.time() + timeout
        with self.lock:
            while True:
                for e in self.events[start:]:
                    if pred(e):
                        return e
                left = deadline - time.time()
                if left <= 0:
                    raise TimeoutError(f"waiting for {what}")
                self.lock.wait(min(left, 1))


def save(name, value):
    with open(os.path.join(CAP, name), "w") as f:
        json.dump(value, f, indent=2, sort_keys=True)


def until(what, fn, timeout=180, every=0.5):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        last = fn()
        if last:
            return last
        time.sleep(every)
    raise TimeoutError(f"timed out: {what} (last={last!r})")


FAILS = []

def check(cond, what):
    if cond:
        log("  PASS", what)
    else:
        log("  FAIL", what)
        FAILS.append(what)
    return cond


def git(*args, cwd):
    return subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True).stdout




def make_repo(extra=""):
    """A one-commit repo on main (plus `extra` shell commands)."""
    subprocess.run(["sh", "-c", "git init -q -b main && printf 'demo\\n' > README.md && " + (extra + " && " if extra else "")
                    + "git add -A && git -c user.name=t -c user.email=t@t commit -q -m init"], cwd=REPO, check=True)


class Daemon:
    """The real multiplexd on the temp data dir, with the real sidecar."""

    def __init__(self):
        self.proc = None
        # A scenario that dies half-way must not leave a daemon behind.
        atexit.register(lambda: self.proc and self.proc.poll() is None and self.proc.kill())

    def start(self, name="e2e"):
        out = open(f"{T}/daemon.out", "a")
        self.proc = subprocess.Popen([BIN, "serve", "--data-dir", DATA], env=ENV, stdout=out, stderr=out)
        until("socket", lambda: os.path.exists(f"{DATA}/multiplexd.sock"), 10, 0.05)
        c = Conn(f"{DATA}/multiplexd.sock")
        h = c.call("hello", {"protocol": "mx-local-v1", "client": {"kind": "test", "version": "0.1.0", "name": name}})
        save("hello.json", h)
        c.call("subscribe", {"topics": ["state", "notifications"]})
        return c

    def stop(self):
        self.proc.send_signal(signal.SIGTERM)
        self.proc.wait(20)


def finish(daemon, c):
    save("events.json", c.events)
    daemon.stop()
    log("data:", T)
    log("FAILS:", FAILS)
    sys.exit(1 if FAILS else 0)
