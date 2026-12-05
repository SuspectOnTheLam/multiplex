import json, sys, collections, base64
out = {"calls": [], "events": []}
seen_sig = set()
def sig(items):
    out = set()
    for i in items:
        sub = i.get("delivery") or i.get("outcome") or i.get("status")
        if i["kind"] == "interaction":
            sub = (i["interaction"]["type"], i["status"], (i.get("resolution") or {}).get("decision"))
        out.add((i["kind"], json.dumps(sub)))
    return out
def novel(items):
    s = sig(items) - seen_sig
    seen_sig.update(s)
    return bool(s)
per_method = collections.Counter()
per_event = collections.Counter()
LIMIT = {"session.items": 6, "state.get": 3}
for path in sys.argv[2:]:
    reqs = {}
    for line in open(path):
        if line.startswith(">> "):
            r = json.loads(line[3:]); reqs[r["id"]] = r; continue
        m = json.loads(line)
        if m.get("method") == "event":
            p = m["params"]
            key = (p["topic"].split(":")[0], p["type"])
            if key == ("pty", "data"):
                raw = base64.b64decode(p["dataB64"])
                if b"@" in raw: continue  # an interactive prompt (user@host)
            # keep every items event that brings a kind not seen yet, else a few
            kinds = tuple(sorted({i["kind"] for i in p.get("items", [])}))
            k2 = key + kinds
            if key == ("session", "items"):
                if not novel(p["items"]): continue
            elif per_event[k2] >= 3: continue
            per_event[k2] += 1
            out["events"].append(p)
        elif "id" in m and m["id"] in reqs:
            r = reqs.pop(m["id"])
            meth = r["method"]
            if meth == "session.items" and "result" in m:
                if not novel(m["result"]["items"]): continue
            elif per_method[meth] >= LIMIT.get(meth, 4): continue
            per_method[meth] += 1
            c = {"method": meth, "params": r.get("params", {})}
            if "result" in m: c["result"] = m["result"]
            else: c["error"] = m["error"]
            out["calls"].append(c)
json.dump(out, open(sys.argv[1], "w"), indent=1, sort_keys=True)
print(len(out["calls"]), len(out["events"]), sorted(per_method), sorted(set(k[:2] for k in per_event)))

# An ordered slice of run 1 for the reducer: a state.get snapshot taken once
# a session exists, then the state events that arrived after it.
reqs, snap, log = {}, None, []
for line in open(sys.argv[2]):
    if line.startswith(">> "):
        r = json.loads(line[3:]); reqs[r["id"]] = r["method"]; continue
    m = json.loads(line)
    if snap is None:
        if reqs.get(m.get("id")) == "state.get" and m["result"]["sessions"]:
            snap = m["result"]
        continue
    if m.get("method") == "event" and m["params"]["topic"] == "state" and len(log) < 25:
        log.append(m["params"])
out["stateLog"] = {"snapshot": snap, "events": log}
json.dump(out, open(sys.argv[1], "w"), indent=1, sort_keys=True)
print("stateLog", len(log), snap["revision"], [e["revision"] for e in log][:5])
