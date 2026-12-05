#!/usr/bin/env python3
"""Second scenario: queue, cancelQueued, interrupt, question, plan, setConfig,
rollback without restore, daemon restart with a pending interaction, CLI.
Starts its own daemon. Usage: e2e2.py [phase...]"""
import base64, json, os, subprocess, sys, time, uuid

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mxlib import *  # noqa: F401,F403
from mxlib import FAILS

PHASES = set(sys.argv[1:]) or {"queue", "interrupt", "question", "plan", "rollback", "restart", "cli"}
make_repo()
daemon = Daemon()
c = daemon.start("e2e-flows")
c.call("settings.update", {"workspacesRoot": WSROOT, "defaultModel": MODEL, "defaultPermissionMode": "default", "followUpBehavior": "steer"})
repo = c.call("repo.add", {"path": REPO})

# repo.remove refused while a workspace is open
ws = c.call("workspace.create", {"repoId": repo["id"], "title": "Second  workspace\nwith a newline", "permissionMode": "acceptEdits", "model": MODEL})
wid = ws["id"]
check(ws["title"] == "Second workspace with a newline", f"explicit title normalized ({ws['title']!r})")
try:
    c.call("repo.remove", {"id": repo["id"]})
    check(False, "repo.remove refused with an open workspace")
except RpcError as e:
    check(e.reason == "INVALID_STATE", f"repo.remove -> INVALID_STATE ({e.reason})")


def state():
    return c.call("state.get")


def workspace():
    return next(w for w in state()["workspaces"] if w["id"] == wid)


w = until("ready", lambda: (lambda w: w if w["state"] in ("ready", "failed") else None)(workspace()), 60)
check(w["state"] == "ready", "workspace without task is ready")
sid = until("idle session for the picked mode/model", lambda: workspace().get("activeSessionId"), 30)
extra = c.call("session.create", {"workspaceId": wid, "title": "Extra"})
save("session_create.json", extra)
check(workspace()["activeSessionId"] == sid, "session.create keeps the active session")
sess = next(s for s in state()["sessions"] if s["id"] == sid)
check(sess["permissionMode"] == "acceptEdits" and sess.get("model") == MODEL, f"session inherits workspace mode/model ({sess['permissionMode']}, {sess.get('model')})")
c.call("subscribe", {"topics": [f"session:{sid}"]})
wpath = w["path"]


def items():
    return c.call("session.items", {"sessionId": sid, "limit": 2000})["items"]


def session():
    return next(s for s in state()["sessions"] if s["id"] == sid)


def turns():
    return [i for i in items() if i["kind"] == "turn"]


def pending():
    return [i for i in items() if i["kind"] == "interaction" and i["status"] == "pending"]


def idle_after(n, auto=True):
    def f():
        if auto:
            for p in pending():
                if p["interaction"]["type"] == "permission":
                    try:
                        c.call("session.resolve", {"sessionId": sid, "interactionId": p["id"], "decision": "allow"})
                    except RpcError:
                        pass
        t = turns()
        s = session()
        return (len(t) >= n and s["status"] in ("idle", "error")) and (t, s)
    return f


def send(text, mode="auto", cid=None):
    return c.call("session.send", {"sessionId": sid, "clientMessageId": cid or str(uuid.uuid4()), "text": text, "mode": mode})


def bash_running():
    return any(i["kind"] == "tool" and i["name"] == "Bash" and i["status"] == "running" for i in items())


nturns = 0
# ---- queue + cancelQueued ---------------------------------------------------
if "queue" in PHASES:
    r = send("Run this exact bash command: sleep 6. Then reply with the single word slept.")
    check(r["delivery"] == "started", f"send started {r}")
    until("bash running", lambda: idle_after(0)() or bash_running(), 90)
    q1 = send("Reply with the single word first.", "queue")
    q2 = send("Reply with the single word second.", "queue")
    save("send_queued.json", q2)
    check(q1["delivery"] == "queued" and q2["delivery"] == "queued", f"queue mode -> queued ({q1['delivery']}, {q2['delivery']})")
    s = session()
    check(s["queuedCount"] == 2, f"queuedCount 2 ({s['queuedCount']})")
    it = items()
    tail = [i for i in it if i["kind"] == "user"][-2:]
    check([i.get("delivery") for i in tail] == ["queued", "queued"] and it[-1]["id"] == q2["messageId"], "queued items are the tail of session.items")
    save("items_with_queue.json", it)
    c.call("session.cancelQueued", {"sessionId": sid, "messageId": q1["messageId"]})
    check(session()["queuedCount"] == 1, "cancelQueued -> queuedCount 1")
    check(not any(i["id"] == q1["messageId"] for i in items()), "cancelled message gone from items")
    t, s = until("queue drained", idle_after(2), 180)
    nturns = 2
    texts = [i["text"].lower() for i in items() if i["kind"] == "assistant"]
    check(any("second" in x for x in texts) and not any(x.strip(" .") == "first" for x in texts), f"only the remaining queued message ran ({texts})")
    check(session()["queuedCount"] == 0, "queue empty")
    users = [i for i in items() if i["kind"] == "user"]
    check(users[-1]["delivery"] == "sent" and users[-1]["id"] == q2["messageId"], f"queued item became sent with the same id ({users[-1]['delivery']})")

# ---- interrupt ----------------------------------------------------------------
if "interrupt" in PHASES:
    send("Run this exact bash command in the foreground: for i in $(seq 1 20); do echo tick $i; sleep 2; done. Then reply with the single word slept.")
    until("bash running", lambda: bash_running(), 90)
    c.call("session.interrupt", {"sessionId": sid})
    t, s = until("interrupted turn", idle_after(nturns + 1), 60)
    nturns += 1
    check(t[-1]["outcome"] == "interrupted", f"interrupt -> outcome interrupted ({t[-1]['outcome']})")
    check(s["status"] == "idle", f"idle after interrupt ({s['status']})")
    save("items_after_interrupt.json", items())
    # the agent is usable after an interrupt
    send("Reply with the single word back.")
    t, s = until("turn after interrupt", idle_after(nturns + 1), 120)
    nturns += 1
    check(t[-1]["outcome"] == "success", f"turn after interrupt ok ({t[-1].get('error')})")

# ---- AskUserQuestion --------------------------------------------------------
if "question" in PHASES:
    send("Use the AskUserQuestion tool to ask me one question: 'Which color?' with header 'Color' and options red and blue (single select). Then use the Write tool to write my answer, lowercase, to color.txt.")
    p = until("question", lambda: [x for x in pending() if x["interaction"]["type"] == "question"] or (idle_after(nturns + 1, auto=False)() and "ended"), 120)
    if check(p != "ended", "AskUserQuestion produced a question interaction"):
        check(session()["status"] == "needsAnswer", f"status needsAnswer ({session()['status']})")
        save("items_with_question.json", items())
        q = p[0]["interaction"]["questions"][0]
        c.call("session.resolve", {"sessionId": sid, "interactionId": p[0]["id"], "decision": "answer", "answers": {q["question"]: "blue"}})
    t, s = until("question turn", idle_after(nturns + 1), 150)
    nturns += 1
    cp = os.path.join(wpath, "color.txt")
    check(os.path.exists(cp) and "blue" in open(cp).read(), "answer reached the agent (color.txt = blue)")

# ---- plan mode -----------------------------------------------------------------
if "plan" in PHASES:
    s2 = c.call("session.setConfig", {"sessionId": sid, "permissionMode": "plan"})
    save("session_setconfig.json", s2)
    check(s2["permissionMode"] == "plan", "setConfig plan")
    send("Task: create plan.txt containing exactly: planned. This is trivial: do not explore. Immediately call ExitPlanMode with a one-line plan titled '# Create plan.txt', then once approved, write the file.")
    p = until("plan", lambda: [x for x in pending() if x["interaction"]["type"] == "plan"] or (idle_after(nturns + 1, auto=False)() and "ended"), 150)
    if check(p != "ended", "ExitPlanMode produced a plan interaction"):
        check(session()["status"] == "needsPlanReview", f"status needsPlanReview ({session()['status']})")
        plan = p[0]["interaction"]
        check(os.path.exists(plan["planPath"]) and "/.multiplex/plans/" in plan["planPath"], f"plan written to {plan['planPath']}")
        save("items_with_plan.json", items())
        c.call("session.resolve", {"sessionId": sid, "interactionId": p[0]["id"], "decision": "approvePlan"})
    t, s = until("plan turn", idle_after(nturns + 1), 150)
    nturns += 1
    check(session()["permissionMode"] == "acceptEdits", f"approvePlan switched to acceptEdits ({session()['permissionMode']})")
    check(os.path.exists(os.path.join(wpath, "plan.txt")), "plan executed (plan.txt)")

# ---- rollback without file restore ----------------------------------------------
if "rollback" in PHASES:
    send("Use the Write tool to create keep.txt containing exactly: kept. Then reply done.")
    t, s = until("keep turn", idle_after(nturns + 1), 120)
    c.call("session.rollback", {"sessionId": sid, "turnId": t[-1]["id"], "restoreFiles": False})
    check(os.path.exists(os.path.join(wpath, "keep.txt")), "rollback without restore keeps files")
    check(len(turns()) == nturns, f"turn removed from items ({len(turns())} vs {nturns})")
    try:
        c.call("session.rollback", {"sessionId": sid, "turnId": t[-1]["id"], "restoreFiles": False})
        check(False, "second rollback of the same turn refused")
    except RpcError as e:
        check(e.reason in ("NOT_FOUND", "INVALID_STATE"), f"rollback of a reverted turn -> {e.reason}")
    save("items_after_rollback_norestore.json", items())

# ---- daemon restart with a pending interaction -----------------------------------
if "restart" in PHASES:
    c.call("session.setConfig", {"sessionId": sid, "permissionMode": "default"})
    send("Run this exact bash command: touch restart-marker.txt && echo made. Then reply done.")
    p = until("bash permission", lambda: pending() or (idle_after(nturns + 1, auto=False)() and "ended"), 120)
    if check(p != "ended", "Bash touch asked for permission"):
        daemon.stop()
        c = daemon.start("e2e-flows")
        c.call("subscribe", {"topics": [f"session:{sid}"]})
        it = items()
        inter = next(i for i in it if i["id"] == p[0]["id"])
        check(inter["status"] == "cancelled" and inter["resolution"]["decision"] == "deny" and inter["resolution"].get("message") == "Multiplex restarted",
              f"pending interaction denied on restart ({inter['status']}, {inter.get('resolution')})")
        s = session()
        check(s["status"] in ("idle", "error"), f"session not stuck after restart ({s['status']})")
        tt = turns()
        check(len(tt) == nturns + 1 and tt[-1]["outcome"] in ("interrupted", "error"), f"open turn closed on restart ({[x['outcome'] for x in tt]})")
        nturns = len(tt)
        check(not os.path.exists(os.path.join(wpath, "restart-marker.txt")), "denied command did not run")
        send("Reply with the single word alive.")
        t, s = until("turn after restart", idle_after(nturns + 1), 150)
        nturns += 1
        check(t[-1]["outcome"] == "success", f"turn after restart ok ({t[-1].get('error')})")
        asst = [i for i in items() if i["kind"] == "assistant"]
        check(asst and "alive" in asst[-1]["text"].lower(), f"agent answered after restart ({asst[-1]['text'][:40] if asst else None})")

# ---- CLI --------------------------------------------------------------------------
if "cli" in PHASES:
    def cli(*a):
        return subprocess.run([BIN, "cli", "--data-dir", DATA, *a], env=ENV, capture_output=True, text=True, timeout=30)
    r = cli("status")
    check(r.returncode == 0, f"cli status rc={r.returncode} {r.stdout.strip()[:200]} {r.stderr.strip()[:200]}")
    r = cli("workspaces")
    check(r.returncode == 0 and w["dirName"] in r.stdout, f"cli workspaces lists {w['dirName']} ({r.stdout.strip()[:200]})")
    r = cli("tail", w["dirName"], "--no-follow")
    check(r.returncode == 0 and len(r.stdout) > 0, f"cli tail rc={r.returncode} ({r.stdout[-300:]!r} {r.stderr[-200:]!r})")
    r = cli("--json", "repos")
    check(r.returncode == 0 and json.loads(r.stdout), f"cli --json repos ({r.stdout[:100]!r})")
    r = cli("send", "nonexistent-ws", "hi")
    check(r.returncode == 4, f"cli send unknown workspace -> exit 4 ({r.returncode} {r.stderr.strip()[:100]})")

save("state_final.json", state())
save("items_final.json", items())
finish(daemon, c)
