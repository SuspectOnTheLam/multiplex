# Benchmarks: Multiplex vs stock bb (Wave F2 and follow-up)

Date: 2026-12-04. Multiplex = branch `fork` at `37564f1` (Wave F2 follow-up), packaged as the
unsigned macOS app (`pnpm --filter @bb/desktop package`); every result line records
`mxCommit`, the addon hash (`5cb8b7990e42`) and the package time, so the numbers below belong to that
build (headless run `f2b` measured `9906f56`, which differs only in the two fixes listed under
"Follow-up"; it is pooled only for metrics those fixes do not touch). Stock bb = shipped
`bb.app` 0.51.0 (Electron 44.10.2). Both run the **same runtime**: the app's own Electron binary as
Node (`ELECTRON_RUN_AS_NODE=1`), which is how the desktop apps start their runtime, so every ratio
compares code, not Node versions. Harness: `bench/` in this repo; method in `bench/README.md`.

## TL;DR

Lower is better except throughput. "CI-backed" means the 95% bootstrap CI of mx/bb excludes 1.
Headless numbers are run `f2c` (commit `37564f1`, 1 warm-up + 5 measured per contestant,
interleaved) unless marked "pooled" (`f2b` + `f2c`, 10 measured).

| Area | Metric | Multiplex | bb | mx/bb | 95% CI | Verdict |
|---|---|---|---|---|---|---|
| Idle memory | M3 whole-tree footprint, DS-A, 60 s idle (pooled) | **234 MB** | 525 MB | 0.45 | 0.40–0.48 | win, CI-backed |
| Idle processes | M3 Node processes (pooled) | **3** | 16 | 0.19 | 0.19–0.19 | win, CI-backed |
| Idle CPU | M3 tree CPU since exec (pooled) | **4.78 s** | 7.86 s | 0.61 | 0.51–0.69 | win, CI-backed |
| Stop | M1-h SIGTERM → all processes exited | **726 ms** | 3,204 ms | 0.23 | 0.13–0.67 | win, CI-backed |
| Worktree | M8b archive (`DELETE` → destroyed and folder gone), DS-C1 | **785 ms** | 6,522 ms | 0.12 | 0.10–0.35 | win, CI-backed |
| Quick open | M9a warm p50 / p95, VS Code 22k files (pooled) | **8.4 / 15.4 ms** | 17.3 / 41.9 ms | 0.49 / 0.37 | 0.40–0.72 / 0.31–0.78 | win, CI-backed |
| Quick open | M9a cold first query / cold p50 (pooled) | **897 / 11.5 ms** | 1,551 / 19.4 ms | 0.58 / 0.60 | 0.47–0.79 / 0.51–0.77 | win, CI-backed |
| Quick open | M9a top 10 identical to bb's (same paths, same order) | 500 / 500 query runs | | | | parity |
| Diff | M7-h `bb--git` diff / files RPC, DS-C3 (pooled) | **1,024 / 1,858 ms** | 2,023 / 2,821 ms | 0.51 / 0.66 | 0.44–0.80 / 0.54–0.84 | win, CI-backed |
| Watcher | M12 edit → `work-status-changed` (pooled) | **90.4 ms** | 92.7 ms | 0.97 | 0.96–0.99 | win, CI-backed (75 ms of it is bb's debounce) |
| App size | M13 packaged app | **562 MB** | 590 MB | 0.95 | 0.95–0.95 | win |
| PTY | M10a tree CPU, 256 MiB `cat` | **10.2 s** | 11.1 s | 0.92 | 0.84–0.99 | win, CI-backed |
| PTY | M10a throughput (pooled; higher is better) | **46.5 MB/s** | 42.3 MB/s | 1.10x | 0.75–1.64 | win, not CI-backed |
| Startup (runtime) | M1-h cold exec → host connected / sidebar served (pooled) | **1,274 / 774 ms** | 1,536 / 893 ms | 0.83 / 0.87 | 0.60–1.32 / 0.66–1.29 | win, not CI-backed |
| Plugins | M11a all plugins settled (pooled; 42 plugins vs 41) | **1,320 ms** | 1,446 ms | 0.91 | 0.68–1.26 | win, not CI-backed |
| Streaming | M6b tree CPU, 4 × 2,000 deltas (pooled) | **4.35 s** | 4.87 s | 0.89 | 0.79–1.10 | win, not CI-backed |
| Streaming | M6c `/health` p99 / max while streaming (pooled) | **17.4 / 43.9 ms** | 33.3 / 66.9 ms | 0.52 / 0.66 | 0.27–1.75 / 0.23–1.32 | win, not CI-backed |
| Worktree | M8 create (pooled) | **2,737 ms** | 3,439 ms | 0.80 | 0.55–1.20 | win, not CI-backed |
| Not a win | M5-h warm timeline page, 20 calls (pooled) | 2.28 ms | 1.68 ms | 1.36 | 1.20–1.54 | **slower, CI-backed** (see below) |
| Not a win | M5-h cold timeline page (pooled) | 447 ms | 420 ms | 1.07 | 0.71–1.30 | same |
| Not a win | M12 edit → files RPC lists it (pooled) | 443 ms | 407 ms | 1.09 | 0.55–1.70 | same (0.96 in `f2c` alone) |
| Not a win | M14 `status --json` (pooled) | 413 ms | 316 ms | 1.31 | 0.67–2.07 | same (0.90 in `f2c` alone) |
| Not a win | M13 data dir after a 5 s start | 523 MB | 507 MB | 1.03 | | more (see below) |

Windowed tier (real windows, four passes, interleaved; commit `37564f1`):

| Metric | Multiplex | bb | mx/bb | 95% CI | Verdict |
|---|---|---|---|---|---|
| M3 whole-app footprint 60 s after TTI, DS-A (n = 4) | **633 MB** | 661 MB | 0.96 | 0.92–0.99 | win, CI-backed |
| M4 footprint at the end of 4 streams, DS-F (n = 4) | **1,207 MB** | 1,241 MB | 0.97 | 0.93–1.03 | win, not CI-backed |
| M1 cold TTI, DS-A (n = 16) | **2,456 ms** | 2,586 ms | 0.95 | 0.73–1.06 | win, not CI-backed |
| M2 warm TTI, DS-A (n = 16) | **2,260 ms** | 2,412 ms | 0.94 | 0.79–1.13 | win, not CI-backed |
| M1 / M2 typed-key echo (n = 16) | **16.6 / 17.4 ms** | 18.1 / 18.3 ms | 0.92 / 0.95 | | win, not CI-backed |
| M5a open the 10k-message thread → settled (n = 12) | **855 ms** | 913 ms | 0.94 | 0.86–1.10 | win, not CI-backed |
| M5a on DS-B-tools (n = 4) | **508 ms** | 560 ms | 0.91 | 0.73–1.15 | win, not CI-backed |
| M7 Diff tab first card / list complete, DS-C3 (n = 4) | **1,828 / 1,820 ms** | 2,797 / 2,794 ms | 0.65 | 0.53–1.46 | win, not CI-backed |
| M11b last plugin asset loaded (n = 16) | **2,577 ms** | 2,748 ms | 0.94 | 0.74–1.05 | win, not CI-backed |
| M5b / M7 scroll p95 frame | 18.6 ms | 18.4–18.6 ms | 1.00–1.01 | | same (60 Hz vsync-bound, 0 hitches and 0 blank frames on both) |
| M6a delta → paint p50 / p95 (n = 4) | 104 / 294 ms | 87 / 223 ms | 1.19 / 1.32 | 0.72–1.57 / 0.57–3.55 | **slower median, not CI-backed** |
| M6a frame p95 while streaming (n = 4) | 57.5 ms | 42.5 ms | 1.35 | 0.67–1.96 | slower median, not CI-backed |

## Machine and load

- MacBook Air M1 (`MacBookAir10,1`, 4P+4E, 16 GB), macOS 27.2, AC power, Low Power Mode off.
- The machine was shared with other agents' Rust (`cargo test`/`build` of an unrelated workspace),
  Xcode and simulator jobs. Headless run `f2b`: load average median 12.4, max 72 (37 of 420 lines
  below 4); run `f2c`: median 28.4, max 165 (none below 4). Windowed: median 12.3, max 50. A quiet
  machine (load below 4 throughout) was not available in this session; `--wait-quiet 20` (now wired)
  waited before each iteration and gave up after 20 s. Contestants run interleaved (Latin square per
  iteration), so both see the same load window: read ratios, not absolute numbers.
- The planned 5 warm-up + 20 measured runs per metric were not done (about 7 hours per tier on this
  machine); every row here is 1 warm-up + 5 measured per run, and pooled rows are 10.

## Method

- Headless: `node run.ts headless --contestants bb,mx --iterations 5 --warmup 1 --wait-quiet 20`
  with `BENCH_MX_HEADLESS=app` (Multiplex's runtime is the packaged app's `bb-app.js` on its
  Electron, like bb). Runs `20261204T211419Z-rq0q` (`f2b`, `9906f56`) and `20261204T225346Z-dkni`
  (`f2c`, `37564f1`). Fresh APFS clone of the dataset per measurement, fake `HOME`, minimal env,
  ports 48886/48887 (windowed 48890–48893), fake scripted-echo provider only.
- Windowed: `node windowed/run-w.ts --contestants bb,mx --reps-m1 4 --reps-m5 3 --cap-min 60`, four
  passes; real, non-activating windows; temp data dirs and Electron profiles.
- Datasets: DS-A (12 projects, 1,200 threads, 402k events), DS-B (one thread, 10k messages,
  136k events), DS-C1 (bb monorepo), DS-C2 (VS Code 1.149.0, 22k files), DS-C3 (DS-C2 + 2,000 edited,
  500 untracked, one binary), DS-D (256 MiB PTY text), DS-F (4 × `stream:2000:10`).
- `report.ts` gives medians, p95, mx/bb and a 95% bootstrap CI, and an "M9a top-10 agreement"
  section; JSONL and reports stay local in `bench/results/` (gitignored).

## What changed and why it is faster

Wave F2 (commit `1df64ad`):

| Change | Where | Moves |
|---|---|---|
| Provider maintenance bridges exit after 15 s idle | `apps/host-daemon/src/runtime-manager.ts` | M3 |
| Parallel boot: daemon starts with the server and waits for its launch id (`MX_PARALLEL_BOOT=0` off) | `packages/bb-app/src/launcher.ts`, `apps/host-daemon/src/server-launch-wait.ts` | M1-h, M11a |
| Node compile cache for server, daemon, CLI and bridges (`MX_COMPILE_CACHE=0` off) | `packages/bb-app/src/node-compile-cache.ts`, `packages/agent-runtime/src/shared/compile-cache-args.ts` | M1-h, M11a, M14 |
| Plugin CSS variants built on first request | `apps/server/src/services/plugins/app-bundle.ts` | M11a |
| Quick open: Rust walk and list (FSEvents-invalidated), fzf-js port picks `limit + 65` candidates, bb's `fuzzyMatchPaths` ranks them | `@multiplex/native` `files`, `apps/host-daemon/src/command-handlers/file-list.ts` | M9a |
| Watcher in-process (notify/FSEvents, parcel semantics), no parcel child | `@multiplex/native` `watcher`, `packages/host-watcher/src/native-watcher-backend.ts` | M3, M12 |
| Git host reads: gix for `rev-parse`, `symbolic-ref`, `for-each-ref`, `show-ref`, `merge-base`; one shared parallel numstat | `@multiplex/native` `git`, `plugins/git/host/workspace-reads.ts` | M7-h |
| PTY: `mx-pty` raw PTY behind `TerminalPtyAdapter` with bb's output batching | `apps/host-daemon/src/terminals/native-pty-adapter.ts` | M10a |
| Ingest: cached prepared statements, sequence from accepted events, cheap pruning checks first | `packages/db/src/data/{events,threads}.ts`, `apps/server/src/internal/events.ts` | M6b |
| Workspace process check via libproc | `apps/host-daemon/src/workspace-processes.ts` | `environment.inspect_cleanup` |

Follow-up (commits `9906f56`, `37564f1`):

| Change | Where | Moves |
|---|---|---|
| `DELETE /environments/:id` starts removing an environment no thread references at once; before, removal waited for the 10 s periodic sweep (the "fixed 6-7 s" in `perf-baseline.md` #13). Environments with threads keep the sweep timing, so an unarchive can still withdraw the removal (bb's test for that passes) | `apps/server/src/routes/environments.ts` | M8b 6.5 → 0.8 s |
| Server shutdown force-closes HTTP connections still open 250 ms after the WebSockets close; long-poll RPCs (`bb-account.waitForStatusChange`) held `server.close()` for ~2.4 s on the Electron runtime | `apps/server/src/start-server.ts` | M1-h stop 3.2 → 0.7 s |
| `killProcessesWithCwdUnder` asks an injected lister (libproc) before `lsof`; the host daemon installs it, plugin host workers publish a lazy one on `globalThis` so the SDK gains no dependency | `packages/process-utils/src/cwd-processes.ts`, `apps/host-daemon/src/{start-host-daemon,plugin-host-worker}.ts` | worktree archive, thread storage cleanup |
| Plugin host workers stop after 30 s idle (was 5 min; **reverted** to bb's 5 min after this run for compat-contract T2, so M3 needs a re-run); install/update probes (`npm view`, `npm list`) stop when their bridge exits | `apps/host-daemon/src/plugin-host-manager.ts`, `packages/provider-bridge-protocol/src/bridge-kit/provider-maintenance-kit.ts` | M3 6 → 3 processes |
| Caches right-sized: SQLite cache 256 → 64 MiB per connection, timeline cache 64 → 32 MiB, served windows 32 → 16 MiB, decoded events 100k → 50k entries | `packages/db/src/connection.ts`, `apps/server/src/services/threads/*cache*.ts` | worst-case memory (M4) |
| Packaging: afterPack drops runtime source maps outside bundled plugin dirs (the `!**/*.map` rule did not reach `node_modules`), better-sqlite3 build sources and npm docs/man; the addon is linked with stripped symbols (9.8 → 8.0 MB) | `apps/desktop/scripts/prepare-native-modules.cjs`, `native/Cargo.toml` | M13 app 601 → 562 MB |

## Where Multiplex does not beat bb yet

- **M5-h warm timeline page** (2.28 vs 1.68 ms, 20 calls after the cold page, CI-backed slower).
  Over 200 warm calls the two are equal (1.7–2.0 vs 1.7–2.4 ms in interleaved runs), and Multiplex
  equals upstream bb built from the fork point (`bb-src`, same Node) at 20 calls; the head-state memo
  and the compile cache make no difference (A/B with each switched off). So the gap is in the first
  warm calls on the packaged runtime and comes from upstream code between bb 0.51.0 and `41ff00070`
  or from packaging; the cause was not found in this pass.
- **M6a delta-to-paint** (windowed, 104 vs 87 ms p50, CI 0.72–1.57, n = 4) and the frame p95 while
  streaming: medians are worse, not CI-backed; the previous F2 run measured 0.78. The streaming path
  still has bb's JSON/zod hops (H1 "fewer hops" is not done).
- **M13 data dir** (523 vs 507 MB after a 5 s start): the database holds the same pages plus the
  `multiplex-official` marketplace row and one more plugin row; the file grows by a few pages and APFS
  allocates a 16 MB extent for the growth. Not a target metric.
- **M12 refresh and M14 CLI** are within noise (1.09 and 1.31 pooled, 0.96 and 0.90 in run `f2c`).
- **Not measured**: M9b content search (no route yet; stock bb has no content search), M10b terminal
  render, M11c marketplace installs, and M4 as planned (2 terminals running `p2.ansi` plus the DS-C3
  Diff tab; the harness runs 4 streams only).

## Compatibility of the measured build

Every Rust path keeps bb's JS code as the fallback, chosen automatically when the addon is missing,
fails to load, reports a module as unsupported, or `MX_NATIVE=0` / `MX_NATIVE_DISABLE=<module>` is
set (`packages/native/README.md`). The packaged app logs which modules loaded at host-daemon start
(`"Native addon loaded"` with path, version and capability flags); the measured build logged
`cwd, watcher, files, pty, git, db, timeline` from
`app.asar.unpacked/node_modules/@multiplex/native/prebuilds/mx-bb-native.darwin-arm64.node`. The
full unit-test suite was run twice (normally and with `MX_NATIVE=0`); the remaining failures are the
known environment and load failures in `upstream.md`. CI (`native-fallback.yml`) runs the addon's
dependents on Ubuntu and Windows with and without the addon, and `native.yml` builds all five
targets.

## Reproduce

```sh
pnpm build && CSC_IDENTITY_AUTO_DISCOVERY=false pnpm --filter @bb/desktop package
cd bench
export BENCH_BB_APP=/path/to/bb.app BENCH_MX_HEADLESS=app
node run.ts headless --contestants bb,mx --iterations 5 --warmup 1 --wait-quiet 20
BENCH_MX_ENV=MX_NATIVE=0 node run.ts run --metric M12 --contestants mx --iterations 3   # A/B
node windowed/run-w.ts --contestants bb,mx --reps-m1 4 --reps-m5 3 --cap-min 60
node report.ts results/<file>.jsonl [more.jsonl]
```
