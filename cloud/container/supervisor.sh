#!/bin/sh
# mx-supervisor: prepares the workspace checkout and keeps mx-agent (cloud mode) running.
#
# Environment (injected by the Workspace DO at container start):
#   MX_WORKSPACE_ID, MX_SESSION_ID, MX_WORKSPACE_SECRET, MX_CONNECT_URL, MX_REPO_URL, MX_BRANCH,
#   optional MX_MODEL (passed through to mx-agent)
# Optional overrides (defaults are the image layout; tests point them elsewhere):
#   MX_CHECKOUT_DIR (/workspace/repo), MX_AGENT_BIN (/usr/local/bin/mx-agent),
#   MX_SECRET_DIR (/run/multiplex), MX_AGENT_USER (agent; used only when started as root)
#
# Exit codes (the Workspace DO turns them into the workspace's failure message):
#   0 mx-agent was asked to stop; 64 missing configuration; 65 invalid branch name;
#   66 no Claude Code binary next to mx-agent; 70 restart budget exhausted;
#   75 clone or checkout failed (private repositories: no git credentials are wired yet).
#
# The per-workspace secret never reaches mx-agent's environment or anything it spawns
# (design.md rule 4, "env plus unset, everywhere"):
#   stage 1 (as started, possibly root): copies MX_WORKSPACE_SECRET into a 0600 bootstrap file,
#     unsets it, and re-executes this script (dropping to MX_AGENT_USER when root) so stage 2's
#     own /proc/<pid>/environ no longer contains it.
#   stage 2 (--run): reads the bootstrap file into an unexported shell variable and deletes it.
#     Before each mx-agent start it writes the secret to a fresh 0600 file and passes only its
#     path, MX_WORKSPACE_SECRET_FILE. mx-agent (`mx-agent cloud`, protocols.md §6.6) reads that
#     file, deletes it, and never puts the secret in the environment of SDK or tool subprocesses.
#     The file is removed again on exit. mx-agent also gets MX_CHECKOUT_DIR (the checkout).
# The container's entrypoint (tini, pid 1) runs as root so the agent user cannot read the
# original container environment from /proc/1/environ.
#
# The checkout always ends on MX_BRANCH: the remote branch if it exists, otherwise a new branch
# from the remote's default branch. Any failure here exits non-zero instead of silently working
# on another branch.
set -eu

log() { printf '%s mx-supervisor: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >&2; }
die() { code=$1; shift; log "$*"; exit "$code"; }

secret_dir=${MX_SECRET_DIR:-/run/multiplex}
bootstrap="$secret_dir/bootstrap-secret"

# ---- stage 1 ----
if [ "${1:-}" != "--run" ]; then
  for v in MX_WORKSPACE_ID MX_SESSION_ID MX_WORKSPACE_SECRET MX_CONNECT_URL MX_REPO_URL MX_BRANCH; do
    eval "val=\${$v:-}"
    if [ -z "$val" ]; then die 64 "missing required env $v"; fi
  done
  val=

  umask 077
  mkdir -p "$secret_dir"
  chmod 0700 "$secret_dir"
  rm -f "$bootstrap"
  (umask 077 && printf '%s' "$MX_WORKSPACE_SECRET" >"$bootstrap")
  unset MX_WORKSPACE_SECRET

  if [ "$(id -u)" = 0 ]; then
    user=${MX_AGENT_USER:-agent}
    uid=$(id -u "$user") || die 64 "no such user $user"
    gid=$(id -g "$user")
    chown "$uid:$gid" "$secret_dir" "$bootstrap"
    home=$(getent passwd "$user" | cut -d: -f6)
    export HOME="${home:-/workspace}" USER="$user" LOGNAME="$user"
    exec setpriv --reuid="$uid" --regid="$gid" --init-groups -- /bin/sh "$0" --run
  fi
  exec /bin/sh "$0" --run
fi

# ---- stage 2 ----
umask 077
[ -z "${MX_WORKSPACE_SECRET+x}" ] || die 70 "MX_WORKSPACE_SECRET leaked into stage 2"
[ -f "$bootstrap" ] || die 64 "missing bootstrap secret $bootstrap"
secret=$(cat "$bootstrap")
rm -f "$bootstrap"
[ -n "$secret" ] || die 64 "empty workspace secret"

secret_file="$secret_dir/workspace-secret"
cleanup() { rm -f "$secret_file" "$bootstrap"; }
trap cleanup EXIT
trap 'cleanup; exit 143' TERM
trap 'cleanup; exit 130' INT

case "$MX_BRANCH" in
  -*) die 65 "invalid branch name: $MX_BRANCH" ;;
esac
git check-ref-format --branch "$MX_BRANCH" >/dev/null 2>&1 || die 65 "invalid branch name: $MX_BRANCH"

checkout=${MX_CHECKOUT_DIR:-/workspace/repo}
export GIT_TERMINAL_PROMPT=0
if [ ! -d "$checkout/.git" ]; then
  log "cloning $MX_REPO_URL"
  git clone --quiet -- "$MX_REPO_URL" "$checkout" || die 75 "clone of $MX_REPO_URL failed"
fi
cd "$checkout"

current=$(git symbolic-ref --quiet --short HEAD 2>/dev/null || true)
if [ "$current" != "$MX_BRANCH" ]; then
  if git show-ref --verify --quiet "refs/heads/$MX_BRANCH"; then
    log "switching to existing branch $MX_BRANCH"
    git switch --quiet "$MX_BRANCH" || die 75 "could not switch to $MX_BRANCH"
  elif git show-ref --verify --quiet "refs/remotes/origin/$MX_BRANCH"; then
    log "checking out remote branch $MX_BRANCH"
    git switch --quiet --create "$MX_BRANCH" --track "origin/$MX_BRANCH" || die 75 "could not check out origin/$MX_BRANCH"
  else
    log "creating branch $MX_BRANCH from ${current:-the default branch}"
    git switch --quiet --create "$MX_BRANCH" || die 75 "could not create branch $MX_BRANCH"
  fi
fi
[ "$(git symbolic-ref --quiet --short HEAD 2>/dev/null || true)" = "$MX_BRANCH" ] || die 75 "checkout is not on $MX_BRANCH"

agent=${MX_AGENT_BIN:-/usr/local/bin/mx-agent}
# mx-agent is a compiled binary: the SDK finds Claude Code only as the `claude` file next to it.
[ -x "$(dirname "$agent")/claude" ] || die 66 "no Claude Code binary next to $agent"

# Restart budget mirrors the daemon's: at most 3 restarts per 60 s, with exponential backoff.
# A clean exit (0) means mx-agent was asked to stop; the supervisor stops too.
restarts=0
window_start=$(date +%s)
delay=1
while :; do
  rm -f "$secret_file"
  printf '%s' "$secret" >"$secret_file"
  log "starting mx-agent (mode=cloud, branch=$MX_BRANCH)"
  set +e
  MX_WORKSPACE_SECRET_FILE="$secret_file" MX_CHECKOUT_DIR="$checkout" "$agent" cloud
  code=$?
  set -e
  rm -f "$secret_file"
  log "mx-agent exited with $code"
  if [ "$code" -eq 0 ]; then exit 0; fi
  now=$(date +%s)
  if [ $((now - window_start)) -ge 60 ]; then restarts=0; window_start=$now; delay=1; fi
  restarts=$((restarts + 1))
  if [ "$restarts" -gt 3 ]; then die 70 "restart budget exhausted"; fi
  sleep "$delay"
  delay=$((delay * 2))
done
