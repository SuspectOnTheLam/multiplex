#!/usr/bin/env python3
"""Live scenario 1: setup script and files to copy, a permission approval,
diffs (branch, uncommitted, per turn), a steer mid-turn, rollback with file
restore, resume after rollback, PTYs, archive and restore, cost accounting."""
import base64, json, os, sys, time, uuid

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mxlib import *  # noqa: F401,F403
from mxlib import FAILS

make_repo("printf '.env\\ndeps/\\n' > .gitignore && echo SECRET=1 > .env")
daemon = Daemon()
c = daemon.start("e2e-basic")
hello = json.load(open(os.path.join(CAP, "hello.json")))
check(hello["sidecar"]["ok"], f"hello: sidecar ok {hello['sidecar']}")
c.call("settings.update", {"workspacesRoot": WSROOT})

settings = c.call("settings.update", {"defaultModel": MODEL, "defaultPermissionMode": "default", "followUpBehavior": "steer"})
save("settings.json", settings)
check(settings["defaultModel"] == MODEL, "settings.update defaultModel")

repo = c.call("repo.add", {"path": REPO})
repo = c.call("repo.update", {"id": repo["id"], "settings": {
    "setupScript": "echo setup-start; mkdir -p deps && echo installed > deps/marker; echo port=$MULTIPLEX_PORT name=$MULTIPLEX_WORKSPACE_NAME",
    "archiveScript": "echo archiving $MULTIPLEX_WORKSPACE_NAME",
}})
save("repo.json", repo)
branches = c.call("repo.branches", {"id": repo["id"]})
save("repo_branches.json", branches)
check(branches["default"] == "main", f"repo.branches default {branches}")

# ---- workspace + first turn with a permission request --------------------
ws = c.call("workspace.create", {
    "repoId": repo["id"],
    "task": "Use the Write tool to create notes.txt containing exactly one line: alpha. Do nothing else, then reply with the single word done.",
})
save("workspace_create.json", ws)
wid = ws["id"]
log("workspace", wid, ws["dirName"], ws["state"])

def state():
    return c.call("state.get")

def workspace():
    return next(w for w in state()["workspaces"] if w["id"] == wid)

w = until("workspace ready", lambda: (lambda w: w if w["state"] in ("ready", "failed") else None)(workspace()), 120)
check(w["state"] == "ready", f"workspace ready ({w.get('failure')})")
wpath = w["path"]
check(os.path.exists(os.path.join(wpath, "deps/marker")), "setup script ran in the worktree")
check(os.path.exists(os.path.join(wpath, ".env")), ".env copied from the main checkout")
check(os.path.exists(os.path.join(wpath, ".multiplex/todos.md")), ".multiplex/todos.md seeded")
sid = until("active session", lambda: workspace().get("activeSessionId"), 60)
c.call("subscribe", {"topics": [f"session:{sid}"]})

def items():
    out, before = [], None
    r = c.call("session.items", {"sessionId": sid, "limit": 2000})
    return r["items"]

def session():
    return next(s for s in state()["sessions"] if s["id"] == sid)

def pending():
    return [i for i in items() if i["kind"] == "interaction" and i["status"] == "pending"]

def turns():
    return [i for i in items() if i["kind"] == "turn"]

def resolve_pending(decision="allow"):
    n = 0
    for p in pending():
        log("  resolving", p["interaction"].get("toolName"), p["interaction"].get("summary"), "->", decision)
        try:
            c.call("session.resolve", {"sessionId": sid, "interactionId": p["id"], "decision": decision})
            n += 1
        except RpcError as e:
            log("  resolve error", e)
    return n

# Wait for the permission request (Write in default mode).
p = until("permission request or turn end", lambda: pending() or (turns() and "ended"), 180)
saw_permission = p != "ended"
check(saw_permission, "turn 1 asked for permission (Write in default mode)")
if saw_permission:
    s = session()
    check(s["status"] == "needsPermission", f"session status needsPermission (got {s['status']})")
    save("items_with_pending_permission.json", items())
    resolve_pending("allow")
    # A second resolve of the same interaction must answer ALREADY_RESOLVED.
    try:
        c.call("session.resolve", {"sessionId": sid, "interactionId": p[0]["id"], "decision": "deny"})
        check(False, "second resolve refused")
    except RpcError as e:
        check(e.reason == "ALREADY_RESOLVED", f"second resolve -> ALREADY_RESOLVED ({e.reason}, data={e.err.get('data')})")

def idle_after(n):
    def f():
        resolve_pending("allow")
        t = turns()
        s = session()
        return (len(t) >= n and s["status"] in ("idle", "error")) and (t, s)
    return f

t, s = until("turn 1 end", idle_after(1), 240)
check(t[0]["outcome"] == "success", f"turn 1 outcome success ({t[0].get('outcome')} {t[0].get('error')})")
check(os.path.exists(os.path.join(wpath, "notes.txt")) and open(os.path.join(wpath, "notes.txt")).read().strip() == "alpha", "notes.txt = alpha")
check(t[0]["stats"]["files"] >= 1, f"turn 1 stats {t[0]['stats']}")
check(s.get("sdkSessionId") is not None and s["costUsd"] > 0, f"session sdkSessionId/cost {s.get('sdkSessionId')} {s['costUsd']}")
check(s.get("model") in (None, MODEL), f"session model {s.get('model')}")
save("items_after_turn1.json", items())
save("session_after_turn1.json", s)

d_branch = c.call("workspace.diff", {"id": wid, "scope": "branch"})
d_unc = c.call("workspace.diff", {"id": wid, "scope": "uncommitted"})
save("diff_branch.json", d_branch)
save("diff_uncommitted.json", d_unc)
check(any(f["path"] == "notes.txt" for f in d_branch["files"]), "branch diff has notes.txt")
check(any(f["path"] == "notes.txt" for f in d_unc["files"]), "uncommitted diff has notes.txt")
check(not any(f["path"].startswith(".multiplex") or f["path"].startswith("deps") or f["path"] == ".env" for f in d_branch["files"]), f"diff excludes scratch/ignored files {[f['path'] for f in d_branch['files']]}")
dt = c.call("workspace.diffTurn", {"sessionId": sid, "turnId": t[0]["id"]})
save("diff_turn1.json", dt)
check([f["path"] for f in dt["files"]] == ["notes.txt"], f"turn 1 diff = notes.txt ({[f['path'] for f in dt['files']]})")
w = workspace()
check((w.get("stats") or {}).get("files", 0) >= 1, f"workspace stats {w.get('stats')}")

# ---- second turn with a steer mid-turn -------------------------------------
ev_mark = len(c.events)
r = c.call("session.send", {"sessionId": sid, "clientMessageId": str(uuid.uuid4()), "mode": "auto",
    "text": "Run this exact bash command: sleep 12. After it finishes, use the Write tool to create b.txt containing exactly: beta. Then reply done."})
save("send_started.json", r)
check(r["delivery"] == "started", f"send -> started ({r})")
# Approve the Bash permission, then steer while sleep runs.
def bash_running():
    resolve_pending("allow")
    return any(i["kind"] == "tool" and i["name"] == "Bash" and i["status"] == "running" for i in items())
until("Bash running", bash_running, 120)
time.sleep(1)
steer_cid = str(uuid.uuid4())
r2 = c.call("session.send", {"sessionId": sid, "clientMessageId": steer_cid, "mode": "steer",
    "text": "Also use the Write tool to create c.txt containing exactly: gamma."})
save("send_steer.json", r2)
check(r2["delivery"] == "steer", f"steer delivered as steer ({r2})")
# idempotent re-send
r2b = c.call("session.send", {"sessionId": sid, "clientMessageId": steer_cid, "mode": "steer",
    "text": "Also use the Write tool to create c.txt containing exactly: gamma."})
check(r2b["messageId"] == r2["messageId"], f"clientMessageId idempotent ({r2b})")
t, s = until("turn 2 end (and any steer turn)", lambda: (lambda x: x and not any(i["kind"] == "interaction" and i["status"] == "pending" for i in items()) and x)(idle_after(2)()), 300)
time.sleep(3)
t, s = idle_after(2)()
save("items_after_turn2.json", items())
log("  turns:", [(x["index"], x["outcome"], x["stats"]) for x in t])
check(os.path.exists(os.path.join(wpath, "b.txt")), "b.txt created")
check(os.path.exists(os.path.join(wpath, "c.txt")), "c.txt created (steer honoured)")
users = [i for i in items() if i["kind"] == "user"]
check(any(u["delivery"] == "steer" for u in users), f"steer item shown {[ (u['delivery'], u['text'][:30]) for u in users]}")

# ---- rollback the last turn with file restore -----------------------------
last = turns()[-1]
first_of_t2 = turns()[1]
ev_mark = len(c.events)
c.call("session.rollback", {"sessionId": sid, "turnId": first_of_t2["id"], "restoreFiles": True})
c.wait_event(lambda e: e["topic"] == f"session:{sid}" and e["type"] == "reset", 30, "reset", ev_mark)
check(True, "rollback emitted reset")
check(not os.path.exists(os.path.join(wpath, "b.txt")) and not os.path.exists(os.path.join(wpath, "c.txt")), "rollback removed b.txt/c.txt")
check(os.path.exists(os.path.join(wpath, "notes.txt")), "rollback kept notes.txt")
it = items()
save("items_after_rollback.json", it)
check(len([i for i in it if i["kind"] == "turn"]) == 1, f"one turn left after rollback ({[i['index'] for i in it if i['kind']=='turn']})")
check(not any(i["kind"] == "user" and "sleep 12" in i["text"] for i in it), "rolled-back prompt gone")
check(session()["status"] == "idle", "idle after rollback")

# ---- third turn after rollback: resumes the forked SDK session ------------
r3 = c.call("session.send", {"sessionId": sid, "clientMessageId": str(uuid.uuid4()),
    "text": "What is the exact content of notes.txt? Answer from memory of what you wrote, in one word, without using tools."})
t, s = until("turn 3 end", idle_after(2), 240)
it = items()
save("items_after_turn3.json", it)
check(t[-1]["outcome"] == "success", f"turn after rollback succeeded ({t[-1].get('error')})")
last_asst = [i for i in it if i["kind"] == "assistant"]
check(last_asst and "alpha" in last_asst[-1]["text"].lower(), f"resumed session remembers turn 1 ({last_asst[-1]['text'][:80] if last_asst else None})")

# ---- PTY --------------------------------------------------------------------
ev_mark = len(c.events)
po = c.call("pty.open", {"workspaceId": wid, "cols": 100, "rows": 30, "command": "echo hello-from-pty; pwd; ls"})
save("pty_open.json", po)
pid = po["ptyId"]
ex = c.wait_event(lambda e: e["topic"] == f"pty:{pid}" and e["type"] == "exit", 30, "pty exit", ev_mark)
data = b"".join(base64.b64decode(e["dataB64"]) for e in c.events[ev_mark:] if e["topic"] == f"pty:{pid}" and e["type"] == "data")
check(b"hello-from-pty" in data and wpath.encode() in data.replace(b"\r\n", b""), f"pty command output ({data[:200]!r})")
check(ex["code"] == 0, f"pty exit code 0 ({ex})")
# interactive shell
ev_mark = len(c.events)
po2 = c.call("pty.open", {"workspaceId": wid, "cols": 80, "rows": 24})
p2 = po2["ptyId"]
time.sleep(1.5)
c.call("pty.resize", {"ptyId": p2, "cols": 90, "rows": 25})
c.call("pty.write", {"ptyId": p2, "dataB64": base64.b64encode(b"echo $((6*7))-$MULTIPLEX_PORT; exit\n").decode()})
ex2 = c.wait_event(lambda e: e["topic"] == f"pty:{p2}" and e["type"] == "exit", 30, "shell exit", ev_mark)
data2 = b"".join(base64.b64decode(e["dataB64"]) for e in c.events[ev_mark:] if e["topic"] == f"pty:{p2}" and e["type"] == "data")
check(f"42-{w['portBase']}".encode() in data2, f"interactive shell ran a command with MULTIPLEX_PORT ({data2[-300:]!r})")
pl = c.call("pty.list", {"workspaceId": wid})
save("pty_list.json", pl)
total = sum(len(base64.b64decode(e["dataB64"])) for e in c.events if e["topic"].startswith("pty:") and e["type"] == "data")
c.call("pty.ack", {"ptyId": p2, "bytes": 10})
rs = c.call("workspace.runScript", {"id": wid, "which": "setup"})
ev_mark2 = len(c.events)
exs = c.wait_event(lambda e: e["topic"] == f"pty:{rs['ptyId']}" and e["type"] == "exit", 60, "setup script exit")
check(exs["code"] == 0, f"runScript setup exit 0 ({exs})")

# ---- archive + restore ------------------------------------------------------
with open(os.path.join(wpath, "uncommitted.txt"), "w") as f:
    f.write("keep me\n")
git("add", "notes.txt", cwd=wpath)
git("commit", "-q", "-m", "notes", cwd=wpath)
head_before = git("rev-parse", "HEAD", cwd=wpath).strip()
a = c.call("workspace.archive", {"id": wid})
w = until("archived", lambda: (lambda w: w if w["state"] in ("archived", "failed") else None)(workspace()), 120)
save("workspace_archived.json", w)
check(w["state"] == "archived", f"archived ({w.get('failure')})")
check(not os.path.exists(wpath), "worktree removed on archive")
check(git("rev-parse", "-q", "--verify", f"refs/multiplex/archive-heads/{wid}", cwd=REPO).strip() == head_before, "archive head ref recorded")
r = c.call("workspace.restore", {"id": wid})
w = until("restored", lambda: (lambda w: w if w["state"] in ("ready", "failed") else None)(workspace()), 120)
save("workspace_restored.json", w)
check(w["state"] == "ready", f"restored ready ({w.get('failure')})")
check(os.path.exists(os.path.join(wpath, "uncommitted.txt")) and os.path.exists(os.path.join(wpath, "notes.txt")), "restore brought back committed + uncommitted files")
check(git("rev-parse", "HEAD", cwd=wpath).strip() == head_before, "restore on the original branch tip")
check(git("branch", "--show-current", cwd=wpath).strip() == w["branch"], "restore on the original branch")

# Session still works after restore.
r4 = c.call("session.send", {"sessionId": sid, "clientMessageId": str(uuid.uuid4()),
    "text": "Reply with the single word ok. Do not use tools."})
t, s = until("turn after restore", idle_after(3), 240)
check(t[-1]["outcome"] == "success", f"turn after restore succeeded ({t[-1].get('error')})")

final = state()
save("state_final.json", final)
save("items_final.json", items())
# Cost: the session total equals the last cumulative CLI total (resumed runs
# restore earlier costs; they must not be counted twice).
import sqlite3
db = sqlite3.connect(f"{DATA}/multiplex.db")
last_total = db.execute("SELECT json_extract(payload,'$.message.total_cost_usd') FROM session_events WHERE type='sdk' AND json_extract(payload,'$.message.type')='result' ORDER BY idx DESC LIMIT 1").fetchone()[0]
check(abs(s["costUsd"] - last_total) < 1e-6, f"session cost {s['costUsd']:.5f} == last cumulative total {last_total:.5f}")
finish(daemon, c)
