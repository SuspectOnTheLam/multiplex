#!/usr/bin/env python3
"""Scenario: a steer that lands as the turn is ending (the steerUnconsumed
race, protocols.md §3.2 as amended: the CLI keeps the message and runs it as
the next turn by itself; the daemon must not re-send it).

Each attempt asks for a one-word reply with no tools, then sends a steer the
moment the assistant's reply shows up (plus a small delay that varies per
attempt), so the steer reaches the sidecar around the turn's `result`.
Whatever the timing, the outcome must be consistent: the steer text is shown
once, the agent answers it exactly once (in the same turn or in a turn of its
own), the session goes idle, and a normal send afterwards works.
"""
import json, os, re, sys, time, uuid

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mxlib import *  # noqa: F401,F403
from mxlib import ENV, FAILS, T

ENV["MULTIPLEX_LOG"] = "info,mxd=debug"
ENV["MX_AGENT_LOG_LEVEL"] = "debug"
DELAYS = [float(x) for x in os.environ.get("MX_STEER_DELAYS", "0,0.03,0.1,0.3").split(",")]

make_repo()
daemon = Daemon()
c = daemon.start("e2e-steer-race")
c.call("settings.update", {"workspacesRoot": WSROOT, "defaultModel": MODEL,
                           "defaultPermissionMode": "default", "followUpBehavior": "steer"})
repo = c.call("repo.add", {"path": REPO})
ws = c.call("workspace.create", {"repoId": repo["id"], "title": "steer race"})
wid = ws["id"]

def state():
    return c.call("state.get")

until("workspace ready", lambda: next(w for w in state()["workspaces"] if w["id"] == wid)["state"] == "ready", 60)
sess = c.call("session.create", {"workspaceId": wid})
sid = sess["id"]
c.call("subscribe", {"topics": [f"session:{sid}"]})

def items():
    return c.call("session.items", {"sessionId": sid, "limit": 2000})["items"]

def session():
    return next(s for s in state()["sessions"] if s["id"] == sid)

def idle():
    s = session()
    return s["status"] in ("idle", "error") and s

def assistant_text_after(mark):
    """An items event (after event index `mark`) carrying a non-empty assistant item."""
    def pred(e):
        if e.get("topic") != f"session:{sid}" or e.get("type") != "items":
            return False
        return any(i.get("kind") == "assistant" and (i.get("text") or "").strip() for i in e.get("items", []))
    return pred

outcomes = []
for n, delay in enumerate(DELAYS, 1):
    log(f"attempt {n}: steer {delay * 1000:.0f} ms after the reply appears")
    word, steer_word = f"apple{n}", f"zebra{n}"
    mark = len(c.events)
    turns_before = len([i for i in items() if i["kind"] == "turn"])
    r = c.call("session.send", {"sessionId": sid, "clientMessageId": str(uuid.uuid4()), "mode": "auto",
                                "text": f"Reply with exactly the single word {word} and nothing else. Do not use any tools."})
    check(r["delivery"] == "started", f"[{n}] first message started ({r['delivery']})")
    c.wait_event(assistant_text_after(mark), 120, "assistant reply", start=mark)
    if delay:
        time.sleep(delay)
    steer_cid = str(uuid.uuid4())
    r2 = c.call("session.send", {"sessionId": sid, "clientMessageId": steer_cid, "mode": "steer",
                                 "text": f"Also reply with exactly the single word {steer_word}. Do not use any tools."})
    log(f"  steer delivery: {r2['delivery']}")
    s = until(f"[{n}] idle", lambda: (time.sleep(1.5), idle())[1], 180, 0.5)
    # Give a CLI-started turn time to show up, then require idle again.
    time.sleep(3)
    s = until(f"[{n}] idle (settled)", idle, 120)
    its = items()
    users = [i for i in its if i["kind"] == "user" and steer_word in i.get("text", "")]
    check(len(users) == 1, f"[{n}] the steer is shown once ({len(users)}, deliveries {[u.get('delivery') for u in users]})")
    after_steer = its[its.index(users[0]) + 1:] if users else []
    replies = [i for i in its if i["kind"] == "assistant" and steer_word in (i.get("text") or "")]
    check(len(replies) == 1, f"[{n}] the agent answered the steer exactly once ({len(replies)})")
    check(any(i in after_steer for i in replies), f"[{n}] the answer comes after the steer in the transcript")
    new_turns = [i for i in its if i["kind"] == "turn"][turns_before:]
    check(all(t["outcome"] == "success" for t in new_turns) and 1 <= len(new_turns) <= 2,
          f"[{n}] turns {[t['outcome'] for t in new_turns]}")
    check(s["status"] == "idle", f"[{n}] session idle ({s['status']})")
    outcomes.append({"delay": delay, "delivery": r2["delivery"], "turns": len(new_turns)})

# Roll back a turn the CLI ran on its own for an unconsumed steer: the steer
# goes with it (the agent resumes before it), later turns too.
self_started = [o for o in outcomes if o["delivery"] == "steer" and o["turns"] == 2]
check(self_started, f"at least one steer hit the unconsumed path {outcomes}")
gone = []
if self_started:
    k = outcomes.index(self_started[-1]) + 1
    its = items()
    reply = next(i for i in its if i["kind"] == "assistant" and f"zebra{k}" in (i.get("text") or ""))
    turn = next(i for i in its[its.index(reply):] if i["kind"] == "turn")
    log(f"rolling back attempt {k}'s self-started turn {turn['id']}")
    c.call("session.rollback", {"sessionId": sid, "turnId": turn["id"], "restoreFiles": False})
    its = items()
    texts = " ".join((i.get("text") or "") for i in its if i["kind"] in ("user", "assistant"))
    gone = [f"zebra{j}" for j in range(k, len(DELAYS) + 1)] + [f"apple{j}" for j in range(k + 1, len(DELAYS) + 1)]
    check(f"apple{k}" in texts and not any(w in texts for w in gone),
          f"after rollback: apple{k} kept, {gone} gone")
    check(idle()["status"] == "idle", "idle after rollback")

# The session still works normally afterwards, and remembers what is shown.
r = c.call("session.send", {"sessionId": sid, "clientMessageId": str(uuid.uuid4()), "mode": "auto",
                            "text": "List every single word I asked you to reply with in this conversation, comma-separated, nothing else. Do not use any tools."})
check(r["delivery"] == "started", f"normal send afterwards started ({r['delivery']})")
def final_reply():
    time.sleep(1)
    if not idle():
        return None
    return next((i["text"] for i in reversed(items()) if i["kind"] == "assistant" and "apple1" in (i.get("text") or "")), None)
answer = until("final reply", final_reply, 120)
log("agent remembers:", answer)
check("apple1" in answer and "zebra1" in answer, "the agent remembers the earlier attempts")
check(not any(w in answer for w in gone), f"the agent forgot the rolled-back words {gone}")

save("items.json", items())
daemon.stop()
dlog = open(f"{T}/daemon.out").read()
import sqlite3
db = sqlite3.connect(f"{DATA}/multiplex.db")
self_started_db = db.execute("SELECT count(*) FROM session_events WHERE type = 'turn_started' "
                             "AND json_extract(payload, '$.messageIds') IS NOT NULL").fetchone()[0]
log("outcomes:", json.dumps(outcomes), "| turns started for unconsumed steers:", self_started_db)
check(self_started_db == len(self_started), "each self-started turn recorded its steer in turn_started.messageIds")
check("never ran" not in dlog, "no 'never ran unconsumed message' timeout")
bad = [l for l in dlog.splitlines() if re.search(r"\b(ERROR|WARN)\b", l)]
check(not bad, f"no daemon warnings/errors {bad[:3]}")
log("data:", T)
log("FAILS:", FAILS)
sys.exit(1 if FAILS else 0)
