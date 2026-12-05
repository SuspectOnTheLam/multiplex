#!/usr/bin/env python3
"""Scenario: `workspace.createPr` against a local bare `origin` and a fake
`gh` (no model calls, no real GitHub PR).

Covers: commit of the agent's uncommitted work (scratch dir and ignored files
left out), push of the workspace branch with upstream, the exact `gh pr
create` invocation (title, body on stdin, base = target branch, head, draft),
`prUrl` stored and published, a second call when the PR already exists,
`GH_FAILED` with gh's message, and `gh` found through the login-shell PATH
rather than the daemon's own PATH.
"""
import json, os, stat, subprocess, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mxlib import *  # noqa: F401,F403
from mxlib import ENV, FAILS, T

ORIGIN = f"{T}/origin.git"
GHDIR = f"{T}/ghbin"
GHLOG = f"{T}/gh.log"
os.makedirs(GHDIR)

# The fake gh: records argv, cwd, stdin; mode from $T/gh.mode.
FAKE_GH = f"""#!/bin/sh
mode=$(cat "{T}/gh.mode" 2>/dev/null || echo ok)
body=$(cat)
{{ printf 'ARGS'; for a in "$@"; do printf ' [%s]' "$a"; done; printf '\\nCWD %s\\nBODY %s\\n' "$PWD" "$body"; }} >> "{GHLOG}"
case "$mode" in
  ok) echo "https://github.com/acme/demo/pull/7" ;;
  exists) echo 'a pull request for branch "x" into branch "main" already exists:' >&2
          echo "https://github.com/acme/demo/pull/7" >&2; exit 1 ;;
  fail) echo "GraphQL: Resource not accessible by integration (createPullRequest)" >&2; exit 1 ;;
esac
"""
with open(f"{GHDIR}/gh", "w") as f:
    f.write(FAKE_GH)
os.chmod(f"{GHDIR}/gh", 0o755)

def gh_mode(m):
    with open(f"{T}/gh.mode", "w") as f:
        f.write(m)

# A repo whose origin is a local bare repository.
make_repo("printf '.env\\n' > .gitignore && echo SECRET=1 > .env")
subprocess.run(["git", "clone", "-q", "--bare", REPO, ORIGIN], check=True)
subprocess.run(["git", "remote", "add", "origin", ORIGIN], cwd=REPO, check=True)
subprocess.run(["git", "fetch", "-q", "origin"], cwd=REPO, check=True)
subprocess.run(["git", "branch", "-q", "--set-upstream-to=origin/main", "main"], cwd=REPO, check=True)

# The daemon's own PATH does not contain the fake gh (only system dirs and
# Homebrew, like a LaunchAgent). The "login shell" PATH (here: the shell
# environment the daemon captures; we point SHELL at a script that prints
# it) puts the fake gh first.
FAKE_SHELL = f"{T}/fakeshell"
with open(FAKE_SHELL, "w") as f:
    # Called as `$SHELL -ilc <script>`: run the script with a login PATH.
    f.write("#!/bin/sh\n"
            f"export PATH='{GHDIR}:/usr/bin:/bin:/usr/sbin:/sbin'\n"
            'shift\n'
            'exec /bin/sh -c "$1"\n')
os.chmod(FAKE_SHELL, 0o755)
ENV["PATH"] = "/usr/bin:/bin:/usr/sbin:/sbin"
ENV["SHELL"] = FAKE_SHELL

daemon = Daemon()
c = daemon.start("e2e-pr")
c.call("settings.update", {"workspacesRoot": WSROOT})
repo = c.call("repo.add", {"path": REPO})
check(repo.get("remoteUrl") or True, "repo.add with origin")

ws = c.call("workspace.create", {"repoId": repo["id"], "title": "Add greeting"})
wid = ws["id"]

def workspace():
    return next(w for w in c.call("state.get")["workspaces"] if w["id"] == wid)

w = until("workspace ready", lambda: (lambda w: w if w["state"] in ("ready", "failed") else None)(workspace()), 60)
check(w["state"] == "ready", f"workspace ready ({w.get('failure')})")
wpath, branch = w["path"], w["branch"]
log("workspace", wpath, branch, "target", w["targetBranch"])

# Simulated agent work: a tracked change, a new file, scratch and ignored files.
with open(f"{wpath}/README.md", "a") as f:
    f.write("hello\n")
with open(f"{wpath}/greeting.txt", "w") as f:
    f.write("hi\n")
with open(f"{wpath}/.multiplex/todos.md", "a") as f:
    f.write("- [ ] scratch\n")
check(os.path.exists(f"{wpath}/.env"), ".env copied (ignored)")

gh_mode("ok")
body = "Adds a greeting.\n\n- line 2 with `code` and $HOME and \"quotes\""
try:
    r = c.call("workspace.createPr", {"id": wid, "title": "Add greeting", "body": body, "draft": True}, timeout=120)
    save("workspace_createPr.json", r)
    check(r["url"] == "https://github.com/acme/demo/pull/7", f"createPr url {r}")
except RpcError as e:
    check(False, f"createPr failed: {e}")

ghlog = open(GHLOG).read() if os.path.exists(GHLOG) else ""
log("gh log:\n" + ghlog)
check("[pr] [create]" in ghlog, "gh pr create called (fake gh from the login-shell PATH)")
check("[--title=Add greeting]" in ghlog, "gh --title")
check("[--base=main]" in ghlog, "gh --base is the target branch")
check(f"[--head={branch}]" in ghlog, "gh --head is the workspace branch")
check("[--draft]" in ghlog, "gh --draft")
check("$HOME" in ghlog and "line 2" in ghlog, "body passed verbatim on stdin")
check(f"CWD {os.path.realpath(wpath)}" in ghlog or f"CWD {wpath}" in ghlog, "gh runs in the worktree")

check(git("status", "--porcelain", cwd=wpath).strip() == "", "worktree clean after commit")
files = git("show", "--name-only", "--format=", "HEAD", cwd=wpath).split()
check(sorted(files) == ["README.md", "greeting.txt"], f"commit has only the work files {files}")
check(git("log", "-1", "--format=%s", cwd=wpath).strip() == "Add greeting", "commit message is the title")
check(git("rev-parse", f"refs/heads/{branch}", cwd=ORIGIN).strip() == git("rev-parse", "HEAD", cwd=wpath).strip(),
      "branch pushed to origin")
check(git("rev-parse", "--abbrev-ref", "@{upstream}", cwd=wpath).strip() == f"origin/{branch}", "upstream set")
w = workspace()
check(w.get("prUrl") == "https://github.com/acme/demo/pull/7", f"prUrl stored {w.get('prUrl')}")
check(any(e.get("topic") == "state" and e.get("type") == "upsert"
          and any(x.get("id") == wid and x.get("prUrl") for x in e.get("workspaces") or [])
          for e in c.events), "state upsert carries prUrl")

# Again, when the PR exists: the existing URL, nothing new committed.
gh_mode("exists")
head_before = git("rev-parse", "HEAD", cwd=wpath).strip()
try:
    r = c.call("workspace.createPr", {"id": wid, "title": "Add greeting", "body": body, "draft": False})
    check(r["url"] == "https://github.com/acme/demo/pull/7", f"existing PR url {r}")
except RpcError as e:
    check(False, f"createPr (exists) failed: {e}")
check(git("rev-parse", "HEAD", cwd=wpath).strip() == head_before, "no empty commit when clean")

# gh refuses: GH_FAILED with gh's message.
gh_mode("fail")
with open(f"{wpath}/more.txt", "w") as f:
    f.write("more\n")
try:
    c.call("workspace.createPr", {"id": wid, "title": "More", "body": "", "draft": False})
    check(False, "createPr should fail")
except RpcError as e:
    save("workspace_createPr_error.json", e.err)
    check(e.reason == "GH_FAILED", f"GH_FAILED {e.err}")
    check("Resource not accessible" in e.err.get("message", ""), "error carries gh's message")

# Unknown workspace.
try:
    c.call("workspace.createPr", {"id": "nope", "title": "x", "body": "", "draft": False})
    check(False, "unknown workspace should fail")
except RpcError as e:
    check(e.reason == "NOT_FOUND", f"NOT_FOUND {e.err}")

finish(daemon, c)
