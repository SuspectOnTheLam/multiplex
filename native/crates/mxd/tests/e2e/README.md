# Live end-to-end scenarios

These drive the real `multiplexd` (with the real compiled `mx-agent` sidecar
and Claude) over the local socket, the way the app does, and check the
results on disk and in git. They cost a little money (model
`claude-haiku-5-5`, one-line tasks), so they are not part of `cargo test`.

```sh
export CARGO_TARGET_DIR="$HOME/.cache/multiplex/cargo-target"
cargo build -p mxd && (cd sidecar && bun run build)
crates/mxd/tests/e2e/run_all.sh          # or one scenario: python3 crates/mxd/tests/e2e/live_flows.py plan restart
```

| Script | Covers |
|---|---|
| `live_basic.py` | setup script, files to copy, permission approval and `ALREADY_RESOLVED`, branch/uncommitted/turn diffs, a steer mid-turn, rollback with file restore, resume after rollback, PTYs (command, shell, `runScript`), archive/restore, cost totals across resumed runs |
| `live_flows.py` | title normalization, a no-task workspace keeping its mode/model, queue + `cancelQueued`, interrupt, AskUserQuestion, plan mode (`ExitPlanMode` → `approvePlan`), rollback without restore, SIGTERM restart with a pending permission, the CLI |
| `live_pr.py` | `workspace.createPr` against a local bare `origin` and a fake `gh` found only on the login-shell PATH (no model calls): commit of the work (scratch/ignored files left out), push with upstream, the exact `gh pr create` arguments and stdin body, `prUrl` stored and published, an existing PR, `GH_FAILED` |
| `live_steer_race.py` | steers sent 0–300 ms after the reply shows up, so they land as the turn ends (`steerUnconsumed`): each is shown once and answered once, the CLI-started turn records it in `turn_started.messageIds`, and rolling that turn back removes the steer from the chat and from the agent's memory. Set `MX_STEER_DELAYS` to change the delays. Timing-dependent: it checks that at least one steer took the unconsumed path |
| `live_cloud.ts` (bun) | the daemon against the real Worker run by `wrangler dev --local` on a temp dir (no remote resources, no model calls; GitHub's OAuth answer is emulated in local D1): PKCE sign-in, one-time code, sync push/pull, a second device's uplink events, the relay host (local API through the tunnel, closed when remote control is turned off), restart with token rotation, refresh-token reuse → remote sign-out, explicit sign-out |
| `live_parallel.py` | three agents at once in separate worktrees, a send while a permission is pending, a middle-turn rollback, `pty.attach`/`pty.close`, setup failure + retry, archive with branch deletion + restore, `repo.remove`, protocol mismatch |

Each run uses a fresh `/tmp/mx-e2e.*` dir (data dir, repo, workspaces) and
writes every frame it sent and received to `capture/frames.jsonl` there.
`mkfixture.py OUT.json FRAMES...` turns captured frames into the app's
`apps/macos/Tests/MultiplexKitTests/Fixtures/live_daemon.json`.

Environment: `MX_DAEMON_BIN` (default `$CARGO_TARGET_DIR/<MXD_PROFILE or debug>/multiplexd`),
`MX_AGENT_PATH` (default `sidecar/dist/mx-agent`).
