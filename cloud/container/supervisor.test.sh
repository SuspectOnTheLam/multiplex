#!/bin/sh
# Tests for supervisor.sh (non-root path) against local git repos and a fake mx-agent.
# Usage: sh container/supervisor.test.sh [shell]   (shell defaults to /bin/sh; CI also runs dash)
set -eu

here=$(cd "$(dirname "$0")" && pwd)
supervisor="$here/supervisor.sh"
shell=${1:-/bin/sh}
work=$(mktemp -d "${TMPDIR:-/tmp}/mx-supervisor-test.XXXXXX")
trap 'rm -rf "$work"' EXIT
failures=0
pass() { printf 'ok   %s\n' "$1"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; failures=$((failures + 1)); }
check() { # name, expected, actual
  if [ "$2" = "$3" ]; then pass "$1"; else fail "$1" "expected [$2], got [$3]"; fi
}

export GIT_CONFIG_GLOBAL="$work/gitconfig" GIT_CONFIG_NOSYSTEM=1
git config --file "$work/gitconfig" user.name test
git config --file "$work/gitconfig" user.email test@example.com
git config --file "$work/gitconfig" init.defaultBranch main

# A remote with main and feature/x.
git init --quiet "$work/src"
(cd "$work/src" && echo a >a && git add a && git commit --quiet -m main \
  && git switch --quiet -c feature/x && echo b >b && git add b && git commit --quiet -m feature \
  && git switch --quiet main)
git clone --quiet --bare "$work/src" "$work/remote.git"
main_sha=$(git -C "$work/remote.git" rev-parse main)
feature_sha=$(git -C "$work/remote.git" rev-parse feature/x)

# The fake agent records what it can see, then exits with the code in $work/next-exit (default 0).
cat >"$work/fake-agent" <<'AGENT'
#!/bin/sh
out="$FAKE_OUT"
n=$(( $(cat "$out/starts" 2>/dev/null || echo 0) + 1 ))
echo "$n" >"$out/starts"
git symbolic-ref --short HEAD >"$out/branch"
git rev-parse HEAD >"$out/head"
git rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' >"$out/upstream" 2>/dev/null || echo none >"$out/upstream"
env >"$out/env"
echo "$*" >"$out/args"
echo "$MX_WORKSPACE_SECRET_FILE" >"$out/secret-path"
cat "$MX_WORKSPACE_SECRET_FILE" >"$out/secret"
ls -l "$MX_WORKSPACE_SECRET_FILE" | cut -c1-10 >"$out/secret-mode"
rm -f "$MX_WORKSPACE_SECRET_FILE"
code=0
if [ -f "$out/exit-codes" ]; then
  code=$(head -n1 "$out/exit-codes"); tail -n +2 "$out/exit-codes" >"$out/exit-codes.tmp"; mv "$out/exit-codes.tmp" "$out/exit-codes"
  [ -n "$code" ] || code=0
fi
exit "$code"
AGENT
chmod +x "$work/fake-agent"
# mx-agent's sibling: the Claude Code binary the compiled agent needs.
printf '#!/bin/sh\nexit 0\n' >"$work/claude"
chmod +x "$work/claude"
mkdir -p "$work/lonely"
cp "$work/fake-agent" "$work/lonely/fake-agent"

# run <name> <branch> [extra env assignments...]: runs the supervisor, sets $status and $out.
run() {
  name=$1 branch=$2; shift 2
  out="$work/out-$name"; mkdir -p "$out"
  set +e
  env -i PATH="$PATH" HOME="$work" TMPDIR="${TMPDIR:-/tmp}" GIT_CONFIG_GLOBAL="$GIT_CONFIG_GLOBAL" GIT_CONFIG_NOSYSTEM=1 \
    FAKE_OUT="$out" MX_WORKSPACE_ID=w1 MX_SESSION_ID=s1 MX_WORKSPACE_SECRET="s3cr3t-$name" \
    MX_CONNECT_URL=wss://example.invalid/connect MX_REPO_URL="$work/remote.git" MX_BRANCH="$branch" \
    MX_CHECKOUT_DIR="$work/checkout-$name" MX_AGENT_BIN="$work/fake-agent" MX_SECRET_DIR="$work/secrets-$name" MX_MODEL=claude-test \
    "$@" "$shell" "$supervisor" 2>"$out/log"
  status=$?
  set -e
}

# 1. A branch that does not exist on the remote is created from the default branch.
run new mx/new-task
check "new branch: exit 0" 0 "$status"
check "new branch: agent ran on MX_BRANCH" mx/new-task "$(cat "$work/out-new/branch")"
check "new branch: based on main" "$main_sha" "$(cat "$work/out-new/head")"
check "new branch: args" "cloud" "$(cat "$work/out-new/args")"
check "new branch: checkout dir handed over" "MX_CHECKOUT_DIR=$work/checkout-new" "$(grep '^MX_CHECKOUT_DIR=' "$work/out-new/env")"
check "new branch: model passed through" "MX_MODEL=claude-test" "$(grep '^MX_MODEL=' "$work/out-new/env")"
check "secret: not in agent env" "" "$(grep '^MX_WORKSPACE_SECRET=' "$work/out-new/env" || true)"
check "secret: not anywhere in agent env" "" "$(grep 's3cr3t' "$work/out-new/env" || true)"
check "secret: handed over by file" s3cr3t-new "$(cat "$work/out-new/secret")"
check "secret: file is 0600" -rw------- "$(cat "$work/out-new/secret-mode")"
check "secret: no files left behind" "" "$(ls -A "$work/secrets-new")"

# 2. A branch that exists on the remote is checked out, tracking origin.
run existing feature/x
check "existing branch: exit 0" 0 "$status"
check "existing branch: on MX_BRANCH" feature/x "$(cat "$work/out-existing/branch")"
check "existing branch: remote commit" "$feature_sha" "$(cat "$work/out-existing/head")"
check "existing branch: tracks origin" origin/feature/x "$(cat "$work/out-existing/upstream")"

# 3. A restart (checkout already present, on another branch) ends on MX_BRANCH; failures restart
#    with a fresh secret file each time.
git -C "$work/checkout-new" switch --quiet main
printf '3\n0\n' >"$work/out-new/exit-codes"
rm -f "$work/out-new/starts"
run new mx/new-task
check "restart: exit 0 after recovery" 0 "$status"
check "restart: agent started twice" 2 "$(cat "$work/out-new/starts")"
check "restart: back on MX_BRANCH" mx/new-task "$(cat "$work/out-new/branch")"
check "restart: secret handed over again" s3cr3t-new "$(cat "$work/out-new/secret")"
check "restart: no files left behind" "" "$(ls -A "$work/secrets-new")"

# 4. Failures are loud and the agent never starts.
run badrepo main MX_REPO_URL="$work/missing.git"
check "bad repo: exit 75" 75 "$status"
check "bad repo: agent not started" "" "$(cat "$work/out-badrepo/starts" 2>/dev/null || true)"
run badbranch -x
check "dash branch: exit 65" 65 "$status"
run badbranch2 'a..b'
check "invalid branch: exit 65" 65 "$status"
run nosecret main MX_WORKSPACE_SECRET=
check "missing secret: exit 64" 64 "$status"
check "missing secret: no bootstrap file" "" "$(ls -A "$work/secrets-nosecret" 2>/dev/null || true)"

# 4b. The image layout: mx-agent needs the claude binary next to it.
run noclaude main MX_AGENT_BIN="$work/lonely/fake-agent"
check "no claude binary: exit 66" 66 "$status"
check "no claude binary: agent not started" "" "$(cat "$work/out-noclaude/starts" 2>/dev/null || true)"
check "no claude binary: says why" 1 "$(grep -c 'no Claude Code binary' "$work/out-noclaude/log")"

# 5. The restart budget ends a crash loop.
run crash main
: # first run succeeded; now make every start fail
printf '1\n1\n1\n1\n1\n' >"$work/out-crash/exit-codes"
rm -f "$work/out-crash/starts"
run crash main
check "crash loop: exit 70" 70 "$status"
check "crash loop: 4 starts" 4 "$(cat "$work/out-crash/starts")"

if [ "$failures" -ne 0 ]; then printf '%s supervisor test(s) failed (%s)\n' "$failures" "$shell"; exit 1; fi
printf 'all supervisor tests passed (%s)\n' "$shell"
