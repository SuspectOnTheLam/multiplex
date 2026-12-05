# mxd — `multiplexd`

The Multiplex daemon and its CLI. The wire contracts are in [docs/protocols.md](../../docs/protocols.md): §2 (local API), §3 (sidecar), §4 (cloud). This file covers how the daemon implements them.

```sh
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/.cache/multiplex/cargo-target"
cargo build -p mxd                 # debug: $CARGO_TARGET_DIR/debug/multiplexd
cargo build -p mxd --release       # release: $CARGO_TARGET_DIR/release/multiplexd
(cd sidecar && bun run build)      # the tests drive sidecar/dist/mx-agent in scripted mode
cargo test -p mxd                  # unit + integration tests (no network, no cost)
MX_LIVE=1 cargo test -p mxd --test live -- --nocapture   # one real turn with claude-haiku-5-5
```

## Running

- `multiplexd serve [--data-dir DIR]` runs in the foreground; `--detach` starts it in its own session (stdio to /dev/null) unless one already answers, and returns when the socket answers.
- Data dir: `--data-dir`, else `MULTIPLEX_DATA_DIR`, else `~/Library/Application Support/Multiplex/`. It holds `multiplex.db`, `multiplexd.sock` (0600), `multiplexd.pid` (an exclusive `flock`, so one daemon per data dir; a second exits with code 3), `logs/multiplexd.log` and `logs/sidecar.log` (rotated at 8 MiB, 3 kept), `bin/multiplex` (a symlink to the daemon, so the CLI works as `multiplex`), and `cloud-state.json` (sync bookkeeping, no secrets).
- Connections must come from the daemon's own uid (`getpeereid`), and the first request must be `hello` with `mx-local-v1`.
- Idle exit: after 10 minutes with no clients, no busy session, no lifecycle operation and remote control off (`MULTIPLEX_IDLE_EXIT_SECS` overrides).
- SIGTERM/SIGINT: the sidecar gets `shutdown`, PTYs are closed, the socket and pidfile are removed. Open turns and pending interactions stay open (the `$/cancelRequest` the sidecar sends for an aborted permission callback during shutdown is ignored) and are closed ("Multiplex restarted") on the next start.

## Environment

| Variable | Use |
|---|---|
| `MX_AGENT_PATH` | the `mx-agent` binary (else next to `multiplexd`, `../Helpers/mx-agent`, or the repo's `sidecar/dist/mx-agent`) |
| `MX_CLAUDE_PATH` | `claudePath` in the sidecar bootstrap (else null) |
| `MX_AGENT_LOG_LEVEL` | sidecar `logLevel` (default `info`) |
| `MX_AGENT_SCRIPT` | passed through to the sidecar: scripted fake mode (tests) |
| `MULTIPLEX_API_URL` | cloud base URL (default `https://api.multiplex.build`) |
| `MULTIPLEX_LOG` / `RUST_LOG` | tracing filter (default `info`) |
| `MULTIPLEX_INTERNAL_SKIP_SHELL_ENV=1` | skip the login-shell capture (tests) |
| `MULTIPLEX_INTERNAL_SECRETS_FILE` | a 0600 JSON file instead of the Keychain (tests only) |
| `MULTIPLEX_GH_PATH` | the `gh` binary for PRs (else found on the login shell's PATH); tests point it at a fake |
| `MULTIPLEX_PR_POLL_SECS` | the PR poller's period (default 60 s with an app connected, 10 min without) |

The login-shell environment (`$SHELL -ilc 'env -0'`, 8 s timeout) is captured once and laid over the daemon's own; every child (sidecar, scripts, terminals) gets it minus `MULTIPLEX_INTERNAL_*`.

## Layout

| Module | |
|---|---|
| `server` | socket, framing, `hello`, method dispatch, subscriptions. `pty.write/resize/ack`, `subscribe` run in order on the reader; `session.*` calls of one connection run in order per session (one lane per `sessionId`, so a slow call never blocks another session); the rest run concurrently. `serve_stream` serves any byte stream (the socket, or a bridged relay connection). |
| `hub` | clients, topics, `event` fan-out, PTY forwarders |
| `daemon` | shared state, startup recovery, sidecar event router, `state` publisher (coalesced `upsert`/`delete` after every write), idle exit, checkpoint retention (refs of workspaces archived > 30 days) |
| `session` | one actor per session (§2.8 orchestration); `session::interact` holds the pure rules (interactions, extra option, decision → SDK result, system instruction, outcomes) |
| `workspace` | create/retry/archive/restore lifecycle, names, branches, setup scripts |
| `sidecar` | `mx-agent` supervision and JSON-RPC both ways |
| `pty` | `pty.*` and forwarding with flow control |
| `cloud` | PKCE sign-in, Keychain tokens, refresh, sync push/pull, uplink WebSocket. Only a refused *refresh* signs out; a 401 on a data call refreshes the token, and a sync change the cloud refuses (400) is skipped on its own. `cloud::relay`: the relay host, bridging each remote `conn` to an in-process local-API connection |
| `m2` | the M2 methods (§2.5 "M2 methods"): `models` (agent → cloud → bundled catalog), `files` + `fuzzy` (file list, ranking, safe reads), `attachments`, `commands` (scan of `.claude/commands`, slash detection), `git` (status, commit, push, sync), `prs` (status, merge, the PR poller), `agent` (agent status). `M2` holds their caches on the `Daemon` |
| `cli`, `client` | `multiplexd cli ...` and the async client it (and the tests) use. `multiplexd cli call <method> [json]` calls any method and prints the result |

## Session orchestration notes

- Every message goes through `message_queue` (idempotent on `clientMessageId`). Idle: `queued → sending`, start checkpoint, `user_message(sent)` + `turn_started` (nothing between), `sent`, then `session.send` to the sidecar. A send that fails before anything is persisted returns the error (`AGENT_UNAVAILABLE` when the sidecar is down).
- Steer (working, no pending interaction, not cancelling): the sidecar `session.send {steer:true}` first; on success the message is recorded as `user_message(steer)`; on failure it is queued instead.
- `session.steerUnconsumed`: the CLI still holds the message and runs it as its own next turn (the sidecar's amendment of §3.2). The daemon does not re-send it; it holds the queue, shows `working`, and opens the turn (start checkpoint + `turn_started`) when the CLI's first frame of that turn arrives (or at its `toolGate`). The CLI's `user_message_uuids` stamps tell which unconsumed messages a turn ran; after 60 s without such a turn the hold is released. That `turn_started` carries `messageIds` = the messages still owed a turn: they are its prompt, so rolling the turn back reverts them too (they sit inside the previous turn), and the chat matches what the resumed agent remembers.
- Stored SDK messages: `assistant`, `user`, `result` and `system/compact_boundary` (what chat items are derived from). `system/init`, `command_lifecycle`, hook, rate-limit and task frames are not stored.
- Cost: `total_cost_usd` is cumulative per query; a turn's cost is the difference, added to the session. When the CLI resumes a session it restores the cost its previous process saved on exit, so a resumed query's first total can include all earlier runs. The daemon recognizes that from the cumulative `modelUsage` output tokens (they then exceed the last stored `result`'s plus the turn's own `usage.output_tokens`) and subtracts the last stored total (`interact::resumed_cost_baseline`). Context: the last top-level assistant `usage` (input + cache + output tokens) and the result's largest `modelUsage[*].contextWindow`.
- Interrupt: `cancelling`, sidecar `session.interrupt`, pending interactions denied ("Stopped by the user."), the turn ends `interrupted` on its result. If no result comes within 15 s the daemon stops the query and ends the turn itself.
- Rollback: idle only; restores the turn's start checkpoint when asked, stops the query, reverts from the turn's prompt, sets `resume_at` to the last surviving assistant uuid (next start: `resume` + `resumeSessionAt` + `forkSession`), or clears the SDK session when nothing survives; then `reset`.
- `allowSession` on an edit tool allows all four edit tools for the session with rules (not a mode change, so the shown mode stays true); `approvePlan` in `plan` mode switches the CLI and the session to `acceptEdits`.
- Plans are written to `.multiplex/plans/<slug>.md` (never overwriting another plan); `planPath` is absolute.
- Query identity: sidecar frames carry only the sessionId, and a stopped query can emit late frames when the CLI is slow to exit. The sidecar connection counts `session.ended` per session as lines are read; a new query starts only after the previous one has ended (up to 10 s, else `AGENT_UNAVAILABLE`), and frames after the k-th `session.ended` belong to query k+1 (`QueryTracker`). Late frames of a stopped query are dropped.
- Archive: if the archive checkpoint (or the archive-head ref) cannot be saved, the archive fails (`phase: archive`, `GIT_FAILED`) and the worktree stays. Containment checks use the root the workspace was created under, so changing `workspacesRoot` does not strand older workspaces.
- Restore never rewinds a branch: if the branch moved since the archive, the worktree comes back on the new tip with the archived uncommitted changes re-applied (`git apply`, all or nothing); if they conflict, the restore fails (`GIT_FAILED`) and changes nothing. A restore whose checkpoint was pruned and whose branch is gone fails with `NOT_FOUND`. Retention claims the workspace before pruning its refs.
- Explicit titles (`workspace.create`, `session.create`) are single-line and at most 200 characters.
- `workspace.create` without a task but with `permissionMode` or `model` creates the workspace's idle session at step 7 with them (they are not stored anywhere else), so the first `session.send` runs with what the user picked.
- `pty.open` and `workspace.runScript` subscribe the calling client to the new `pty:<id>` right away, so no output is lost before its `subscribe`.
