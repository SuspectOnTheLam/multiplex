# Multiplex benchmark harness

Measures **Multiplex (`mx`, this fork)** against **stock bb (`bb`)** on the same data, in two tiers:

- **H, headless**: the runtime only (server + host daemon, no window). HTTP / WebSocket clients
  measure startup, memory, API latency, streaming, git, search, PTY and CLI costs. Runs in the
  background on any Mac.
- **W, windowed**: the Electron apps with a real, visible window, driven over the Chrome DevTools
  Protocol (CDP): time to interactive, timeline scroll frames, delta-to-paint, large-diff render.
  Needs a logged-in GUI session; run it on a dedicated machine or when nobody is using it.

Every metric emits JSON lines (JSONL). `report.ts` turns them into a markdown table with the
ratio `mx / bb` and a 95% bootstrap confidence interval.

Nothing here edits the code under test. Large data (datasets, cloned repositories, PTY payloads,
compiled helper tools, per-run data dirs) is generated at run time into `bench/data.noindex/`,
and results go to `bench/results/`. Both are gitignored.

## Quick start

The harness has no npm dependencies. It needs Node ≥ 22.19 (TypeScript type stripping and
`node:sqlite`), `git`, `python3`, Xcode Command Line Tools (`swiftc`, `cc`), and `hyperfine`
for M14 (`brew install hyperfine`). It is not a pnpm workspace member, so run it from `bench/`:

```sh
pnpm build                                     # build the fork once (mx contestant)
cd bench
export BENCH_BB_APP=/Applications/bb.app       # stock bb to compare against (this is the default)
pnpm bench:doctor                              # what is available: contestants, tools, ports, disk
pnpm bench:headless --tiny                     # whole headless suite on tiny data, 1 iteration (~5 min)
pnpm bench:headless                            # full suite: full datasets, 5 warm-up + 20 measured runs
pnpm bench:report results/headless-<run>.jsonl # re-render a report
```

(`node run.ts headless --tiny` is the same as `pnpm bench:headless --tiny`, and from the repository root `pnpm bench headless --tiny`. With pnpm 9 you can
also add a `--`; it is ignored.)

Windowed tier:

```sh
pnpm --filter @bb/desktop package              # package the fork's desktop app (mx), or set BENCH_MX_APP
node windowed/prepare-data.ts --tiny           # UI templates for both contestants (headless, no windows)
pnpm bench:windowed --tiny --cap-min 10        # opens real windows (non-activating, floating)
```

## Contestants

| Id | What | Located by |
|---|---|---|
| `bb` | stock bb as shipped. Headless: the app's Electron binary run as Node (`ELECTRON_RUN_AS_NODE=1`) on its bundled `bb-app.js`, which is how the desktop app spawns its runtime. Windowed: the app itself. | `BENCH_BB_APP` (default `/Applications/bb.app`) |
| `mx` | this fork. Headless: `packages/bb-app/dist/bb-app.js` from `pnpm build` on `BENCH_NODE` (source-checkout mode, which uses `apps/{server,host-daemon,app}/dist` in place). `BENCH_MX_HEADLESS=app` uses the packaged app's runtime instead. Windowed: the packaged desktop app. | the repository (`BENCH_REPO`, default `..`); app: `BENCH_MX_APP` or the first `*.app` under `apps/desktop/release/` |
| `bb-src` | optional: upstream bb built from source on `BENCH_NODE`. It separates "Electron packaging" from "bb code" (compare it with `bb`), and "fork changes" from "runtime" (compare it with `mx`). | `BENCH_BB_SRC` (a built checkout) |

Like for like: `mx` from source runs on `BENCH_NODE`, while `bb` runs on its app's bundled
Electron Node. So the runtime numbers then include a Node-version difference, and the report says
so. For a strict comparison, package the fork (`BENCH_MX_HEADLESS=app`) or add `bb-src` on the same
`BENCH_NODE`.

Pick contestants with `--contestants bb,mx,bb-src`. A contestant that is not built or installed is
skipped and the reason is printed. Every runtime is started as
`bb-app.js start --data-dir D --server-port P --host-daemon-port H --no-in-app-updates`.

## Isolation (every run)

- A **fresh data dir per measurement**: an APFS clone (`cp -c`) of the contestant's dataset
  template, with absolute paths in `bb.db` relocated. It is deleted afterwards unless you pass `--keep`.
- **`HOME` = `data.noindex/home`**, a fake home with only a `.gitconfig`. There is no user shell
  profile, no agent-CLI credentials, and no `~/.bb` or `~/.multiplex`, so provider probes find no real
  agent and no model is ever called. The fake agent is the repository's scripted echo provider
  (`tests/scripted-echo-provider`), path-installed per run.
- **A minimal environment** (`env -i` style, `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, plus Node for
  node-based runtimes). Telemetry is off (`BB_TELEMETRY=false`), and so are in-app updates. The
  bb-community catalog is disabled in every template.
- **Non-default ports**: headless 48886/48887 (`BENCH_PORT_SERVER`, `BENCH_PORT_HOST`); windowed
  48890–48893 (`BENCH_W_PORT_BASE`). A user's bb (38886/38887) and Multiplex (38986/38987) are never
  touched. Ports are checked before every start.
- The harness only ever signals pids it spawned, their descendants, and processes whose command
  line names the run's unique data dir.
- Windowed only: `--user-data-dir` in the run dir (not the user's Electron profile),
  `--use-mock-keychain`, `--proxy-server=127.0.0.1:9` (non-loopback Chromium traffic fails fast), and
  `BB_DESKTOP_VERSION_FEED_URL=http://127.0.0.1:9/`.
- Disk: a measurement refuses to start below `BENCH_MIN_FREE_GB` (default 15) GB free.

**Network** is used only by (a) the VS Code clone for DS-C2/DS-C3 (seed time) and (b) the first
path install of the fake-provider plugin. On that install the runtime installs its plugin build
toolchain from the npm registry, cached in the fake home. Both are setup steps and are never timed.

## Environment capture and noise

Before and after **every** measurement the harness records load1/5/15, thermal state (`sysstate`),
`pmset -g therm` CPU speed limit, Low Power Mode, the top 6 CPU consumers, and free disk, all on
every JSONL line. Lines are marked `noisy` when load1 > `--quiet-load` (default 4). `--wait-quiet S`
polls for a quiet machine for up to S seconds first. On each iteration the contestants run in the
next row of a Latin square over a seeded random base order, so ratios compare measurements taken in
the same window. Use ratios, not absolute numbers, on a shared machine.

`--wait-quiet S` waits (up to S seconds, before each iteration) for load1 below `--quiet-load`.
Every result line's `build` records what was measured; for `mx` that includes `mxCommit` (for a
packaged app, the commit written into `Contents/Resources/multiplex-build-info.json` at package time,
`mxCommitSource: "package"`; for a source build or an older package without that file, the fork's
HEAD, `mxCommitSource: "checkout"`; `-dirty` when tracked files differed), `addon` (sha256 prefix of the packaged or built
`mx-bb-native` addon) and `builtAt` (package or build time). The report adds an "M9a top-10
agreement" section comparing each query's top 10 with bb's.

## Datasets

All datasets are built on first use (or ahead of time with `pnpm bench:seed [--tiny]`). Each is
deterministic (seed 1) and writes a `manifest.json` (recipe, counts, commit). Each contestant gets its own copy of every runtime
template: the contestant's own first start migrates the DB, then the same seeder fills it. So
neither side pays a migration inside a timed window, and both hold the same content.

| Id | Content | Built by | Tiny variant |
|---|---|---|---|
| DS-0 | empty data dir, first-started (DB migrated, host enrolled, catalog off) | `lib/datasets.ts` | — |
| DS-A | many projects: 12 projects, 1,200 threads, ~400k events | the repo's `packages/scripts/src/commands/seed-perf-db.ts` | DS-A-tiny: 2 / 20 / ~2k |
| DS-B | one thread with 10,000 messages (5,000 turns, 2–6 tool items each) | `seed/seed-huge-thread.mts` (seeder without the 9,000-event cap) | DS-B-tiny: 50 turns |
| DS-B-tools | one thread, 2,000 tool-heavy turns (stock 8–60 event budget) | same | DS-B-tiny |
| DS-C1 | medium monorepo: this repository at the upstream base commit (`datasets.lock`), offline clone | `git clone` | DS-C1-tiny: generated 420-file repo (`seed/make-tiny-repo.py`) |
| DS-C2 | large repo: VS Code at a pinned tag, shallow clone (network) | `git clone --depth 1` | DS-C2-tiny = DS-C1-tiny |
| DS-C3 | big diff on DS-C2: 2,000 files edited, 500 untracked, one 1 MiB binary | `seed/make-big-diff.py` | DS-C3-tiny: 150 files, 20 untracked |
| DS-D | PTY payloads: `p1.txt` 256 MiB text, `p2.ansi` 64 MiB SGR log, small 8/4 MiB variants | `seed/gen-pty.py` | DS-D-tiny: 1 MiB |
| DS-F | streaming: 4 fake-provider threads, `stream:2000:10` each | built inside each M6 run | `--tiny`: 2 × 200 |

Every repository gets a local bare `origin`, so worktree creation never touches the network.
Quick-open queries: `queries/paths.txt` (VS Code) and generated ones for the tiny repo. Content
queries: `queries/content.txt`.

## Metrics

Headless (`node run.ts list`):

| Id | Default dataset | Values (lower is better unless noted) |
|---|---|---|
| M1-h | DS-A | cold start on a fresh clone: `cold.health_ms` (exec → `/health`), `cold.ready_ms` (→ `/api/v1/sidebar-bootstrap`), `cold.host_ms` (→ host daemon connected); `stop_ms`; warm restart on the same dir: `warm.health_ms`, `warm.ready_ms` |
| M3 | DS-A | `idle_footprint_mb`: sum of `phys_footprint` over the whole tree, including responsible-pid attribution and excluding agent CLIs, `--idle-s` (60) after ready; `idle_processes`; `idle_cpu_s` |
| M5-h | DS-B | timeline page `GET /threads/:id/timeline?deferContent=true&segmentLimit=20`: `cold_ms`, `warm_median_ms` (`--calls 20`) |
| M6 | DS-F | streaming: `M6b.tree_cpu_s`, `M6.wall_s`, `M6c.probe_p99_ms` / `probe_max_ms` (latency of `GET /health` every 50 ms during the streams), event-loop stall log lines in extra (`--streams 4 --chunks 2000 --interval-ms 10`) |
| M7-h | DS-C3 | diff data: git plugin RPC `bb--git/files` (`files_ms`) and `bb--git/diff` (`diff_ms`) |
| M8 / M8b | DS-C1 (or DS-C2) | worktree `POST /environments` → ready (`create_ms`); `DELETE` → destroyed and folder gone (`M8b.archive_ms`). `--dataset DS-C1/pool2`: a thread takes a worktree from a warm pool of 2 |
| M9a | DS-C2 | quick-open `GET /environments/:id/paths`: cold and warm passes, `first_ms`, `p50_ms`, `p95_ms`; top-10 per query in extra |
| M10a | DS-D | PTY: `cat <payload>` in a shell terminal, bytes delivered to a `/ws/terminals` client with acks: `throughput_MBps` (**higher is better**), `tree_cpu_s` (`--payload p2.ansi`) |
| M11a | DS-0 | plugin load: exec → every enabled plugin settled (`all_settled_ms`), `plugins` |
| M12 | DS-C1 | git refresh: append to a tracked `docs/*.md` in a worktree → `notify_ms` (environment `work-status-changed` on `/ws`), `invalidate_ms` (`bb--git` invalidation), `refresh_ms` (files RPC lists it); median of `--trials 10` |
| M13 | DS-A | `app_mb` (packaged app, or the built dist folders for a source checkout, which is indicative only), `data_mb` after a 5 s start |
| M14 | DS-A | `bb status --json` of the contestant's own CLI, `hyperfine -N` (`--runs 30`): `status_median_ms` |

Not implemented: **M9b** (content search: neither side has a host content-search API yet; add it
when the fork's search route lands) and **M11c** (marketplace installs need the network and a
pinned plugin corpus).

Windowed (`windowed/run-w.ts`):

| Id | What |
|---|---|
| M1 / M2 | cold / warm time to interactive: exec → sidebar row and composer painted **and** a typed character echoes within 50 ms (`tti_ms`, `landmark_ms`, `echo_ms`). Warm = relaunch on the same data dir and Electron profile within 30 s |
| M3 (UI) | whole-app footprint 60 s after TTI (main, renderer, GPU, helpers, runtime) |
| M4 (partial) | footprint at the end of 4 streams |
| M5a / M5b | open the 10k-message thread → settled; scroll up at 3,000 px/s for 10 s: p50/p95/p99 frame time, hitch % (> 33 ms), blank frames. Also on DS-B-tools |
| M6a | delta → paint: each streamed chunk carries its emission time (`stamp` directive); p50/p95 until painted in the open thread |
| M7 | Diff tab on DS-C3: first card painted, list complete, scroll p95 frame |
| M11b | plugin asset resource timings during cold boot |

"Painted" means the first `requestAnimationFrame` after the DOM condition holds, followed by a
`setTimeout(0)`. The same rule applies to every contestant (`windowed/bench-w.js`). M10b (terminal
render throughput) is not implemented for Electron UIs yet.

## Running single metrics

```sh
node run.ts run --metric M1-h --contestants bb,mx --dataset DS-A --warmup 5 --iterations 20 --cooldown 60
node run.ts run --metric M10a --payload p2.ansi
node run.ts run --metric M8 --dataset DS-C1/pool2
node run.ts headless --metrics M1-h,M3 --iterations 10 --warmup 2 --wait-quiet 1200
```

`--keep` keeps run dirs (runtime logs in `<run dir>/d/logs/`, stdout in `d/.bench/`).

## Profiling (where time and memory go)

`profile.ts` runs one contestant (default `mx`) under the same isolation and writes
`results/profile-<run>/<phase>.{json,txt}`:

```sh
node profile.ts tree [--node-options "<flags>"]  # DS-A idle: footprint + V8 heap per process (node reports)
node profile.ts startup    # spawn timeline, /health, ready, host, plugins settled; CPU profile to settled
node profile.ts stream     # DS-F: CPU per process and top functions inside the streaming window
node profile.ts timeline   # DS-B: timeline page cold/warm, server functions in the window
node profile.ts git        # DS-C3: bb--git files/diff RPCs, git trace2 for every git process
node profile.ts watcher    # DS-C1 worktree: idle CPU, a burst of writes, git processes per burst
```

CPU profiles come from `NODE_OPTIONS=--cpu-prof`, which reaches every Node child; the packaged bb
app ignores `NODE_OPTIONS`, so CPU and heap phases are for source runtimes (`mx`, `bb-src`). The sampler
costs ~30-40 ms CPU per second per process; `--no-prof` drops it for clean CPU numbers. Findings of the
first baseline: `docs/multiplex/perf-baseline.md`.

## Result format

One JSON line per value:

```json
{"run":"20261204T044100Z-g59a","tier":"H","contestant":"mx","metric":"M1-h.cold.ready_ms","dataset":"DS-A",
 "iteration":0,"warmup":false,"value":857.1,"unit":"ms",
 "build":{"commit":"67b15384c","bbApp":"0.51.0","node":"v26.12.1","from":"source checkout","harness":"<sha256 of harness sources>"},
 "env":{"host":"…","macos":"27.2+…","thermalState":"fair","load1":3.1,"load1After":3.0,"topCpu":[…],"freeDiskGB":59,"order":"bb,mx","slot":1,"noisy":false},
 "extra":{…}}
```

The report (`results/<file>.md`) has one row per metric × dataset: median (p95, n) per contestant,
`mx/bb`, the 95% CI, and a verdict ("faster" / "slower" / "less" / "more" only when the CI excludes 1).

## Layout

```
run.ts                orchestrator: doctor | list | seed | smoke | run | headless
report.ts             JSONL -> markdown (ratios with bootstrap CIs)
lib/common.ts         paths (env-overridable), env capture, JSONL, ordering, statistics
lib/contestants.ts    locate / start / ready-probe / stop the headless runtimes
lib/datasets.ts       dataset templates, repos, payloads (built on demand), clone + relocate
lib/bbapi.ts          REST helpers (projects, environments, threads, plugins)
lib/echo.ts           assembles the fake provider plugin from tests/scripted-echo-provider
lib/tools.ts          compiles tools/*.swift|c on demand into data.noindex/tools
metrics/index.ts      headless metrics
seed/                 seeders and generators (huge thread, big diff, tiny repo, PTY payloads, queries)
plugins/scripted-echo-provider/  server entry + manifest that register the echo bridge as a provider
tools/                proctree.swift (whole-tree phys_footprint/CPU, responsible-pid attribution),
                      sysstate.swift (thermal state, Low Power Mode), disclaim.c (exec as own responsible process)
windowed/             run-w.ts, lib-w.ts (Electron over CDP), bench-w.js (page probe),
                      electron-w-preload.cjs, prepare-data.ts (UI templates)
datasets.lock         pinned dataset parameters (DS-C1 commit, VS Code tag, seeder sizes)
```

## Environment variables

| Variable | Default | Meaning |
|---|---|---|
| `BENCH_BB_APP` | `/Applications/bb.app` | stock bb app |
| `BENCH_BB_SRC` | – | built upstream bb checkout (`bb-src` contestant) |
| `BENCH_REPO` | `..` | the fork under test |
| `BENCH_MX_APP` | first `*.app` in `apps/desktop/release/` | packaged fork desktop app (windowed; `BENCH_MX_HEADLESS=app`) |
| `BENCH_NODE` | the Node running the harness | Node for node-based runtimes and seeders (must match the ABI of the repo's native modules) |
| `BENCH_DATA` | `bench/data.noindex` | generated data |
| `BENCH_RESULTS` | `bench/results` | JSONL + reports |
| `BENCH_PORT_SERVER` / `BENCH_PORT_HOST` | 48886 / 48887 | headless ports |
| `BENCH_W_PORT_BASE` | 48890 | windowed ports (4 consecutive) |
| `BENCH_MIN_FREE_GB` | 15 | disk guard |
| `BENCH_MX_ENV` | – | extra env for the `mx` runtime only, comma-separated `K=V` (A/B runs: `MX_NATIVE=0`, `MX_NATIVE_DISABLE=pty`, `MX_PARALLEL_BOOT=0`, `MX_COMPILE_CACHE=0`) |

## History

This harness was ported from an earlier private research harness that also compared the
fork-or-not alternatives. Those contestants are gone. Their results are summarized here:

- **SwiftUI Multiplex (Rust daemon + Bun sidecar).** Its idle footprint was far smaller (~50 MB in
  2 processes vs ~600–850 MB in 16 for bb on DS-A), and so were CLI latency and PTY CPU. But its
  daemon read every session's events before listening (3–5 s to accept on DS-A), its warm timeline
  page on the 10k-message thread took ~0.5 s vs ~2.5 ms for bb, and it diffed 2,000 files 4–6× slower. It had
  no plugin system and no compatibility with bb plugins. Retired in favour of this fork.
- **D1, bb UI in a WKWebView shell.** It saved memory only some of the time (the runtime tree was
  bimodal: ~450–515 MB or ~850–910 MB at 60 s idle), and it needed a `requestIdleCallback`
  polyfill. Dropped: the fork keeps Electron, so the same UI ships on macOS, Linux and Windows from one codebase.
- **D3, bb server on Bun.** A run-at-all probe only; not pursued.

All of those numbers came from a heavily loaded shared machine (every line was marked noisy) and
are context only, not baselines. Baselines for the fork come from this harness.
