#!/usr/bin/env python3
"""Third scenario: parallel agents, send while waiting for permission, a
middle-turn rollback, PTY attach/close, setup failure + retry, archive with
branch deletion + restore, protocol mismatch. Starts its own daemon."""
import base64, json, os, subprocess, sys, time, uuid

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mxlib import *  # noqa: F401,F403
from mxlib import FAILS

make_repo()
daemon = Daemon()
daemon.proc = subprocess.Popen([BIN, "serve", "--data-dir", DATA], env=ENV, stdout=open(f"{T}/daemon.out", "a"), stderr=subprocess.STDOUT)
until("socket", lambda: os.path.exists(f"{DATA}/multiplexd.sock"), 10, 0.05)

bad = Conn(f"{DATA}/multiplexd.sock")
try:
    bad.call("state.get")
    check(False, "a request before hello is refused")
except RpcError as e:
    check(e.reason == "INVALID_STATE", f"request before hello -> {e.reason}")
try:
    bad.call("hello", {"protocol": "mx-local-v2", "client": {"kind": "test", "version": "0", "name": "x"}})
    check(False, "hello with mx-local-v2 refused")
except RpcError as e:
    check(True, f"hello with mx-local-v2 refused ({e.err.get('message')})")

c = Conn(f"{DATA}/multiplexd.sock")
c.call("hello", {"protocol": "mx-local-v1", "client": {"kind": "test", "version": "0.1.0", "name": "e2e-parallel"}})
c.call("subscribe", {"topics": ["state", "notifications"]})
c.call("settings.update", {"workspacesRoot": WSROOT, "defaultModel": MODEL, "defaultPermissionMode": "acceptEdits"})
repo = c.call("repo.add", {"path": REPO})


def state():
    return c.call("state.get")


def ws_by(wid):
    return next(w for w in state()["workspaces"] if w["id"] == wid)


def sess(sid):
    return next(s for s in state()["sessions"] if s["id"] == sid)


def items(sid):
    return c.call("session.items", {"sessionId": sid, "limit": 2000})["items"]


def turns(sid):
    return [i for i in items(sid) if i["kind"] == "turn"]


def pending(sid):
    return [i for i in items(sid) if i["kind"] == "interaction" and i["status"] == "pending"]


def idle_after(sid, n):
    def f():
        t = turns(sid)
        s = sess(sid)
        return (len(t) >= n and s["status"] in ("idle", "error")) and (t, s)
    return f


def wait_ready(wid, states=("ready", "failed")):
    return until(f"workspace {wid} settled", lambda: (lambda w: w if w["state"] in states else None)(ws_by(wid)), 90)


# ---- three agents in parallel --------------------------------------------------
names = ["one", "two", "three"]
wss = [c.call("workspace.create", {"repoId": repo["id"], "task": f"Use the Write tool to create {n}.txt containing exactly: {n}. Then reply done."}) for n in names]
t0 = time.time()
sids = []
for w in wss:
    w = wait_ready(w["id"])
    sids.append(until("session", lambda: ws_by(w["id"]).get("activeSessionId"), 30))
working = until("all three working at once", lambda: (lambda st: st if sum(1 for s in st if s in ("working", "needsPermission")) >= 2 else None)([sess(s)["status"] for s in sids]), 60, 0.2)
check(True, f"agents overlapped ({working})")
for w, sid, n in zip(wss, sids, names):
    t, s = until(f"{n} done", idle_after(sid, 1), 180)
    w = ws_by(w["id"])
    check(t[0]["outcome"] == "success" and os.path.exists(os.path.join(w["path"], f"{n}.txt")), f"agent {n} wrote {n}.txt in its own worktree")
    others = [x for x in names if x != n and os.path.exists(os.path.join(w["path"], f"{x}.txt"))]
    check(not others, f"worktree {n} has no other agent's files ({others})")
log("  parallel turns took", round(time.time() - t0, 1), "s")
ports = [ws_by(w["id"])["portBase"] for w in wss]
check(len(set(ports)) == 3, f"distinct port bases {ports}")

# ---- send while a permission is pending -> queued; middle-turn rollback ----------
wid, sid = wss[0]["id"], sids[0]
c.call("subscribe", {"topics": [f"session:{sid}"]})
c.call("session.setConfig", {"sessionId": sid, "permissionMode": "default"})
r = c.call("session.send", {"sessionId": sid, "clientMessageId": str(uuid.uuid4()), "text": "Run this exact bash command: touch made-by-bash.txt. Then reply done."})
p = until("bash permission", lambda: pending(sid) or (idle_after(sid, 2)() and "ended"), 120)
if check(p != "ended", "Bash touch asked for permission"):
    r2 = c.call("session.send", {"sessionId": sid, "clientMessageId": str(uuid.uuid4()), "mode": "auto", "text": "Then use the Write tool to create after.txt containing exactly: after."})
    check(r2["delivery"] == "queued", f"auto send with a pending permission -> queued ({r2['delivery']})")
    c.call("session.resolve", {"sessionId": sid, "interactionId": p[0]["id"], "decision": "allowSession"})
    def drive():
        for q in pending(sid):
            c.call("session.resolve", {"sessionId": sid, "interactionId": q["id"], "decision": "allow"})
        return idle_after(sid, 3)()
    t, s = until("both turns", drive, 180)
w = ws_by(wid)
check(os.path.exists(os.path.join(w["path"], "made-by-bash.txt")) and os.path.exists(os.path.join(w["path"], "after.txt")), "turns 2 and 3 made their files")
t = turns(sid)
c.call("session.rollback", {"sessionId": sid, "turnId": t[1]["id"], "restoreFiles": True})
check(not os.path.exists(os.path.join(w["path"], "made-by-bash.txt")) and not os.path.exists(os.path.join(w["path"], "after.txt")), "rollback of a middle turn restores files before it (drops later turns too)")
check(os.path.exists(os.path.join(w["path"], "one.txt")), "turn 1 file kept")
check(len(turns(sid)) == 1, f"only turn 1 left ({len(turns(sid))})")
d = c.call("workspace.diff", {"id": wid, "scope": "uncommitted"})
check([f["path"] for f in d["files"]] == ["one.txt"], f"uncommitted diff after rollback {[f['path'] for f in d['files']]}")

# ---- PTY attach / list / close ---------------------------------------------------
po = c.call("pty.open", {"workspaceId": wid, "cols": 80, "rows": 24})
pid = po["ptyId"]
time.sleep(1)
c.call("pty.write", {"ptyId": pid, "dataB64": base64.b64encode(b"echo attach-marker-$((1+1))\n").decode()})
time.sleep(1)
c2 = Conn(f"{DATA}/multiplexd.sock")
c2.call("hello", {"protocol": "mx-local-v1", "client": {"kind": "app", "version": "0.1.0", "name": "second window"}})
at = c2.call("pty.attach", {"ptyId": pid})
snap = base64.b64decode(at["snapshotB64"])
check(b"attach-marker-2" in snap, f"pty.attach snapshot has earlier output ({len(snap)} bytes)")
pl = c.call("pty.list", {"workspaceId": wid})
check(any(x["ptyId"] == pid and x["running"] for x in pl["ptys"]), f"pty.list shows the running shell {pl}")
mark = len(c.events)
c.call("pty.close", {"ptyId": pid})
c.wait_event(lambda e: e["topic"] == f"pty:{pid}" and e["type"] == "exit", 10, "exit after close", mark)
check(True, "pty.close ends the shell with an exit event")
try:
    c.call("pty.write", {"ptyId": pid, "dataB64": "eA=="})
    pl = c.call("pty.list", {"workspaceId": wid})
    check(not any(x["ptyId"] == pid and x["running"] for x in pl["ptys"]), f"closed pty not running ({pl})")
except RpcError as e:
    check(e.reason in ("NOT_FOUND", "INVALID_STATE"), f"write to a closed pty -> {e.reason}")

# ---- setup failure + retry ----------------------------------------------------------
c.call("repo.update", {"id": repo["id"], "settings": {"setupScript": "echo failing on purpose; exit 7", "deleteBranchOnArchive": True}})
wf = c.call("workspace.create", {"repoId": repo["id"], "title": "Setup test"})
w = wait_ready(wf["id"])
check(w["state"] == "failed" and w["failure"]["code"] == "SETUP_SCRIPT_FAILED", f"setup failure ({w.get('failure')})")
logs = os.listdir(os.path.join(w["path"], ".multiplex", "tmp"))
check(any(l.startswith("setup-") for l in logs), f"setup log written {logs}")
c.call("repo.update", {"id": repo["id"], "settings": {"setupScript": "echo fixed > fixed.marker"}})
c.call("workspace.retry", {"id": wf["id"]})
w = wait_ready(wf["id"])
check(w["state"] == "ready" and os.path.exists(os.path.join(w["path"], "fixed.marker")), f"retry re-ran setup ({w['state']})")

# ---- archive with branch deletion, then restore -------------------------------------
wid2, sid2 = wss[1]["id"], sids[1]
w = ws_by(wid2)
git("add", "-A", cwd=w["path"]); git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "two", cwd=w["path"])
open(os.path.join(w["path"], "dirty.txt"), "w").write("dirty\n")
head = git("rev-parse", "HEAD", cwd=w["path"]).strip()
c.call("workspace.archive", {"id": wid2})
w = wait_ready(wid2, ("archived", "failed"))
check(w["state"] == "archived", f"archived ({w.get('failure')})")
check(git("branch", "--list", w["branch"], cwd=REPO).strip() == "", "branch deleted on archive (deleteBranchOnArchive)")
try:
    c.call("session.send", {"sessionId": sid2, "clientMessageId": str(uuid.uuid4()), "text": "hi"})
    check(False, "send to an archived workspace refused")
except RpcError as e:
    check(e.reason == "INVALID_STATE", f"send to archived workspace -> {e.reason}")
c.call("workspace.restore", {"id": wid2})
w = wait_ready(wid2)
check(w["state"] == "ready", f"restored ({w.get('failure')})")
check(git("rev-parse", "HEAD", cwd=w["path"]).strip() == head, "branch recreated at the archived head")
check(os.path.exists(os.path.join(w["path"], "dirty.txt")), "uncommitted file restored")
check(os.path.exists(os.path.join(w["path"], "fixed.marker")), "restore re-ran setup")
r = c.call("session.send", {"sessionId": sid2, "clientMessageId": str(uuid.uuid4()), "text": "What file did you create earlier? Answer with just the filename, no tools."})
t, s = until("turn after restore", idle_after(sid2, 2), 150)
asst = [i for i in items(sid2) if i["kind"] == "assistant"]
check(t[-1]["outcome"] == "success" and "two.txt" in asst[-1]["text"], f"agent resumes its conversation after restore ({asst[-1]['text'][:60]})")

# repo.remove after archiving everything
for w in state()["workspaces"]:
    if w["state"] != "archived":
        c.call("workspace.archive", {"id": w["id"]})
until("all archived", lambda: all(w["state"] == "archived" for w in state()["workspaces"]), 90)
c.call("repo.remove", {"id": repo["id"]})
check(not state()["repos"], "repo.remove after archiving")

finish(daemon, c)
