# Performance baseline (Wave F2, before any Rust work)

Date: 2026-12-04. Fork at `d7694bf5a` (Wave F1, no performance changes yet). Stock bb: shipped
`bb.app` 0.51.0 (Electron 44.10.2). Upstream from source: `41ff00070` (the fork point), built with
`pnpm build`. Measured with the in-repo harness (`bench/`); profiles with `bench/profile.ts` (new, see
"Reproduce" below). Raw JSONL and profile output stay local (`bench/results/` is gitignored); every
number used below is copied into this page.

## Update after Wave F2 (follow-up, commit `37564f1`)

The ranked wins in section 4 were worked through in Wave F2 and its follow-up; results against shipped
bb, both on the same Electron runtime, are in `benchmarks.md` (headless runs `f2b`/`f2c`, 1 warm-up +
5 measured, interleaved). Status per row of the table in section 4:

| # | Win | Outcome |
|---|---|---|
| 0 | Benchmark packaged builds on a pointer-compressed V8 | Done: every comparison uses `BENCH_MX_HEADLESS=app`; result lines record the fork commit and addon hash. |
| 1 | Lazy, short-lived provider bridges | Done for the idle case: maintenance bridges exit after 15 s idle and their `npm view`/`npm list` probes stop with them. ACP agents still get one bridge each when used. |
| 2 | Parallel boot | Done (`MX_PARALLEL_BOOT`): M1-h host connected 0.83 of bb pooled (not CI-backed). |
| 3 | Cold timeline query | Not done: needs an index or ordering table (a schema change); M5-h cold is within noise of bb. |
| 4 | Git: dedupe and parallelize Diff-tab reads | Done in part: shared numstat, parallel chunks, gix ref/rev reads; M7-h diff 0.51 and files 0.66 of bb, both CI-backed (10 runs). gix status is not done. |
| 5 | Streaming ingest | Partly: cached prepared statements, fewer lookups; M6b CPU 0.89, `/health` p99 0.52 (neither CI-backed). Writer thread and fewer JSON hops are not done. |
| 6 | Fewer plugin host workers | Done for idle: workers already start on first call in bb; they now stop after 30 s idle (was 5 min). M3 idle tree 16 → 3 processes, 0.45 of bb's footprint, CI-backed. |
| 7 | Startup compile cost | Done: Node compile cache for server, daemon, CLI and bridges; lazy plugin CSS variants. |
| 8 | PTY behind `TerminalPtyAdapter` | Done (macOS): M10a throughput 1.10x, tree CPU 0.93 (not CI-backed). The base64/JSON relay hop is unchanged (needs a protocol change). |
| 9 | Quick-open index | Done (macOS): M9a warm p50/p95 0.49/0.37 of bb, CI-backed; top 10 identical to bb on 500/500 query runs. |
| 10 | Idle CPU (WAL checkpoint poll) | Not done; idle CPU is 0.61 of bb (fewer processes). |
| 11 | Watcher in-process | Done (macOS); `git check-ignore` kept on purpose (`packages/native/README.md`). |
| 12 | Shutdown flush | Done differently: the slow mode was `server.close()` waiting ~2.4 s for open long-poll connections, not the log flush. Shutdown now force-closes them after 250 ms: M1-h stop 0.73 vs 3.20 s (0.23, CI-backed). |
| 13 | Worktree archive | Done: the fixed delay was the 10 s periodic sweep; `DELETE /environments/:id` now starts removing a thread-free environment at once, and `killProcessesWithCwdUnder` uses libproc through an injection point. M8b 0.79 vs 6.52 s (0.12, CI-backed). |
| 14 | CLI | Compile cache only: M14 within noise (0.90 in run `f2c`, 1.31 pooled). |

## TL;DR (baseline, before Wave F2)

- **mx equals upstream bb.** On the same Node, the fork and upstream-from-source (`bb-src`) are within
  noise on every headless metric (table 1). Wave F1 cost nothing measurable.
- **mx vs shipped bb is a runtime comparison today.** From source, mx runs on Homebrew Node 26.12.1;
  shipped bb runs its runtime on Electron's Node (`ELECTRON_RUN_AS_NODE`), whose V8 uses pointer
  compression. That alone makes the source build use **2.2x the idle memory** (1,017 MB vs 462 MB,
  16 processes each) and run 15-40% slower on CLI, startup and quick-open. The fork's packaged app (same
  Electron runtime) is **equal to bb** (454 MB vs 463 MB, table 2). Rule: every Multiplex runtime we ship
  or benchmark runs on a pointer-compressed V8 (Electron-as-Node), and benchmark claims use the packaged
  app (`BENCH_MX_HEADLESS=app`) or `bb-src` on the same Node.
- **Biggest win available: provider bridges at idle.** With no agent CLI installed and nothing running, the
  host daemon keeps **9 provider bridge processes** alive (6 for ACP agents, plus Claude Code, Codex, Pi),
  spawned by the boot-time model-list / CLI-status prewarm. They are 41% of bb's idle footprint
  (~190 of 462 MB) and 51% on Node 26 (~520 of 1,017 MB).
- Then, in order: sequential server -> daemon boot (~600 ms of the 1.25 s to "host connected"), the cold
  timeline query (~410 of 437 ms in two SQLite queries), duplicated git CLI runs on a big diff (3x
  `diff --numstat`, 2x `--name-status` per Diff-tab load), and per-event SQL re-prepare + query building
  during streaming.

## Setup and caveats

- Machine: MacBook Air M1 (4P+4E, 16 GB), macOS 27.2, shared with other agents. Load average during the
  suite: min 2.9, median 10.3, max 33.8 (302 of 315 lines marked noisy). Spotlight (`mds_stores`) and
  other agents' `cargo` builds ran throughout. Thermal state nominal. Read ratios, not absolutes.
- Suite: `node run.ts headless --contestants bb,mx,bb-src --iterations 3 --warmup 0`, full datasets
  (DS-A 12 projects / 1,200 threads / 402k events; DS-B 1 thread / 136k events; DS-C1 bb repo 9.2k
  files; DS-C2 VS Code 1.149.0 22k files; DS-C3 = DS-C2 + 2,000 edited files, 500 untracked, 1 binary;
  DS-D 256 MiB PTY text; DS-F 4 x `stream:2000:10`). Contestant order per iteration from a Latin square.
  35 minutes wall. n = 3, so CIs are wide; only large differences are real.
- Not run: the windowed tier (needs a dedicated GUI session), so no TTI, scroll FPS, delta-to-paint or
  diff render numbers yet. M9b (content search) and M11c are not implemented in the harness.
- The profiler (`--cpu-prof`, 0.5 ms sampling) costs ~30-40 ms CPU per second per process; CPU numbers
  quoted from profiles are shares of JS time, while absolute CPU comes from the benchmark (`proctree`) or
  from `profile.ts --no-prof` runs.

## 1. mx vs bb vs bb-src (headless, Node 26 for mx and bb-src)

Median (p95) of 3. Ratio mx/bb with 95% bootstrap CI. Lower is better except throughput.

| metric | dataset | mx | bb (shipped) | bb-src | mx/bb | CI | verdict |
|---|---|---|---|---|---|---|---|
| M1-h cold health | DS-A | 657 ms (1051) | 526 ms (1010) | 687 ms (987) | 1.25 | 0.65-2.02 | same |
| M1-h cold ready (sidebar) | DS-A | 671 ms (1097) | 539 ms (1023) | 700 ms (1005) | 1.24 | 0.65-2.07 | same |
| M1-h cold host connected | DS-A | 1253 ms (2141) | 1041 ms (1897) | 1270 ms (1970) | 1.20 | 0.65-2.09 | same |
| M1-h warm ready | DS-A | 701 ms (848) | 552 ms (900) | 690 ms (973) | 1.27 | 0.78-1.58 | same |
| M1-h stop | DS-A | 676 ms (1450) | 3429 ms (3460) | 673 ms (790) | 0.20 | 0.18-1.86 | same (bimodal 0.6 / 3.4 s on both) |
| M3 idle footprint (60 s) | DS-A | **1017 MB** (1032) | **462 MB** (464) | 1023 MB (1024) | **2.20** | 2.12-2.24 | more |
| M3 idle processes | DS-A | 16 | 16 | 16 | 1.00 | | same |
| M3 tree CPU since exec | DS-A | 8.47 s | 7.35 s | 8.67 s | 1.15 | 1.12-1.23 | slower |
| M5-h timeline page cold | DS-B | 437 ms (439) | 425 ms (427) | 442 ms (445) | 1.03 | 1.01-1.06 | slower |
| M5-h timeline page warm | DS-B | 2.02 ms | 1.74 ms | 2.00 ms | 1.16 | 0.66-1.25 | same |
| M6 streaming wall | DS-F | 24.1 s | 24.3 s | 24.1 s | 0.99 | | same |
| M6b streaming tree CPU | DS-F | 4.30 s (4.44) | 3.83 s (3.91) | 4.29 s (4.47) | 1.12 | 1.07-1.17 | slower |
| M6c /health p99 while streaming | DS-F | 10.2 ms | 6.5 ms | 9.3 ms | 1.57 | 1.08-1.68 | slower |
| M6c /health max | DS-F | 27.5 ms | 15.7 ms | 32.3 ms | 1.75 | 1.16-3.31 | slower |
| M7-h git `files` RPC | DS-C3 | 2343 ms (2936) | 1652 ms (1834) | 1802 ms (3322) | 1.42 | 0.91-1.85 | same |
| M7-h git `diff` RPC | DS-C3 | 1156 ms (1826) | 1014 ms (1015) | 1026 ms (1309) | 1.14 | 0.99-1.83 | same |
| M8 worktree create | DS-C1 | 4730 ms (5115) | 2890 ms (3896) | 2496 ms (5302) | 1.64 | 0.56-1.85 | same |
| M8b worktree archive | DS-C1 | 6246 ms (7497) | 6838 ms (7097) | 6923 ms (7171) | 0.91 | 0.58-1.47 | same |
| M9a quick-open cold first | DS-C2 | 1114 ms | 837 ms | 840 ms | 1.33 | 0.74-1.43 | same |
| M9a quick-open warm p50 | DS-C2 | 15.1 ms | 12.5 ms | 16.0 ms | 1.21 | 1.11-1.23 | slower |
| M9a quick-open warm p95 | DS-C2 | 41.8 ms | 32.9 ms | 40.9 ms | 1.27 | 1.10-1.31 | slower |
| M10a PTY throughput (`cat` 256 MiB) | DS-D | 69.3 MB/s | 64.9 MB/s | 70.3 MB/s | 1.07 | 1.07-1.08 | faster |
| M10a PTY tree CPU | DS-D | 7.02 s | 7.77 s | 6.94 s | 0.90 | 0.89-0.91 | faster |
| M11a all plugins settled | DS-0 | 1216 ms | 1029 ms | 1218 ms | 1.18 | 1.17-1.21 | slower |
| M12 git refresh: notify | DS-C1 | 94 ms | 95 ms | 94 ms | 1.00 | | same |
| M12 git refresh: files lists the edit | DS-C1 | 482 ms | 463 ms | 447 ms | 1.04 | 0.98-1.76 | same |
| M13 data dir after start | DS-A | 507 MB | 507 MB | 507 MB | 1.00 | | same |
| M14 CLI `status --json` | DS-A | 355 ms | 253 ms | 355 ms | 1.41 | 1.40-1.41 | slower |

(M13 app size is not comparable: dist folders vs a whole Electron app.) mx vs bb-src: every row is within
noise, so the F1 rebrand added nothing. mx/bb-src vs bb: the "slower" rows are the Node 26 runtime.

## 2. Same runtime: the fork's packaged app vs bb (Electron-as-Node both)

`BENCH_MX_HEADLESS=app` (the `apps/desktop/release` build of the fork), 2 iterations, load median 3.5.

| metric | mx (app) | bb | mx/bb | verdict |
|---|---|---|---|---|
| M1-h cold ready | 627 ms | 529 ms | 1.18 (CI 0.93-1.44) | same |
| M1-h cold host connected | 1179 ms | 1075 ms | 1.10 (0.96-1.24) | same |
| M1-h warm ready | 532 ms | 544 ms | 0.98 | same within 3% |
| M3 idle footprint | 454 MB | 463 MB | 0.98 | same |
| M3 tree CPU since exec | 7.42 s | 7.34 s | 1.01 | same |
| M6b streaming tree CPU | 6.17 s | 5.99 s | 1.03 | same |
| M6c /health p99 | 12.6 ms | 12.9 ms | 0.97 | same |
| M14 CLI status | 236 ms | 250 ms | 0.94 | same within 6% |

So the baseline to beat is bb as shipped, and the fork packaged the same way starts from parity.

## 3. Where time and memory go (profiles of mx)

### 3.1 Process tree and V8 heaps (DS-A, 60 s idle)

`node profile.ts tree --contestant mx` (heaps from `--report-on-signal` node reports) and the same for
bb (Electron ignores `NODE_OPTIONS`, so bb has footprints only).

| process | mx footprint | mx V8 heap total / used | bb footprint |
|---|---|---|---|
| server (`apps/server`) | 220 MB | 82 / 78 MB (+23 MB external) | 128 MB |
| host daemon | 97-112 MB | 32-47 / 27 MB | 48 MB |
| launcher (`bb-app.js start`) | 51 MB | 24 / 16 MB | 22 MB |
| provider bridge: claude-code | 82 MB | 40 / 28 MB | 27 MB |
| provider bridges: acp x 6 | 41-60 MB each (~340 MB) | ~35 / 15 MB each | ~21 MB each (~126 MB) |
| provider bridge: codex | 53 MB | 30 / 21 MB | 21 MB |
| provider bridge: pi | 50 MB | 28 / 18 MB | 20 MB |
| plugin worker: provider-acp | 42 MB | 17 / 16 MB | 22 MB |
| plugin workers: keep-awake, concurrency-limit | 26 MB each | 14 / 10 MB | 16 MB each |
| parcel watcher child | 16 MB | 7 / 5 MB | 14 MB |
| **total, 16 processes, 16 V8 heaps** | **~1,000 MB** | **~480 MB heap total** | **460 MB** |

- **Bridges at idle.** The daemon log shows why they exist: the server's boot prewarm
  ("Provider CLI status prewarm pass", "Provider model catalog prewarm pass") sends
  `provider.list_models` to every provider; each answers "CLI not found" (`spawn grok ENOENT`, "could
  not find the pi CLI", ...), and the bridge processes stay up. They are spawned 1.5 s after exec, 6 at
  once plus 3 more 0.4 s later, each compiling its plugin bundle (claude-code bridge: 88 ms of
  `compileSourceTextModule`).
- Node 26 vs Electron: the same process is 2-3x larger on Node 26 (bridges 60 vs 21 MB). Heaps are
  mostly empty (`heapTotal` 35 MB, `used` 15 MB per bridge); `--max-semi-space-size=1` did not change the
  footprint (994 MB), so the difference is pointer compression and allocator, not GC tuning.

### 3.2 Startup timeline (DS-A, cold, `profile.ts startup`)

| ms after exec | event |
|---|---|
| 98 | launcher process visible |
| 295 | server spawned (launcher boot ~200 ms) |
| 754 | server `/health` 200 |
| 804 | sidebar-bootstrap served |
| 902 | **host daemon spawned** (the launcher waits for server health first) |
| 1256 | parcel watcher child |
| 1361 | host daemon connected |
| 1397 | all 42 plugins settled |
| 1502 | 2 plugin host workers + 6 provider bridges spawned at once; 3 more bridges at 1939 |

Server CPU from exec to settled: 967 ms, of which ESM compile (`compileSourceTextModule`) 160 ms
(16.5%), module evaluation 340 ms inclusive, `zod-runtime.js` 45 ms, plugin CSS scoping (`findBlockEnd`
in the server bundle) 29 ms. Host daemon: 234 ms (compile 28 ms). The daemon cannot start before the
server is healthy, so `host connected` = server boot + daemon boot in series.

Shutdown: on SIGTERM both server and daemon spend most of their exit in pino's `thread-stream`
`flushSync` (server 862 ms, daemon 701 ms busy in one profile). M1-h `stop_ms` is bimodal on both
contestants (~0.6 s or ~3.4 s).

### 3.3 Streaming ingest (DS-F: 4 threads x 2,000 deltas at 10 ms, `profile.ts stream`)

Tree CPU for the 24 s stream is 4.3 s (bench). JS time inside the streaming window:

- **server 1.28 s busy** (GC 53 ms). Inclusive: event ingest route (`src/internal/events.ts`) 482 ms
  (37.6%); DB statements (`runTimedStatementOperation`) 458 ms (35.8%), of which one transaction per
  batch 335 ms. Self: better-sqlite3 **`prepare` 131 ms (10.2%)** (statements are prepared again on
  each call), drizzle query building (`is`, `mergeQueries`, `buildQueryFromSourceParams`) ~110 ms
  (~8.5%), `process.threadCpuUsage` 57 ms (4.4%, the DB work tracker samples it per statement), hono
  dispatch 281 ms inclusive.
- **host daemon 0.43 s busy**: bridge stdout line handling 214 ms inclusive (50%); `translateEvent` 85 ms;
  zod `safeParse` 47 ms (11%); undici (HTTP POST of event batches to the server) 48 ms.
- WAL checkpointer worker: 27 ms (`PRAGMA wal_checkpoint` on a 100 ms poll).
- Only 1,629 event rows remain after 8,000 deltas (50 ms coalescing plus pruning), so the per-delta cost
  is mostly JSON and validation hops, not SQLite I/O.
- `/health` p99 while streaming: 6.5 ms (bb) / 10.2 ms (mx); no event-loop stall log lines on either.

### 3.4 Timeline page (DS-B, 136k events in one thread, `profile.ts timeline`)

Cold page 437-458 ms, warm 2-3 ms (the timeline caches work). The server's own slow-build log for the
cold page: total 443.7 ms, CPU 235.7 ms, **`ordering-context-query` 287.9 ms, `event-query` 124.1 ms**,
JSON decode 8.4 ms, projection 7.8 ms; 489 event rows (260 KB) read for 143 timeline rows. In the CPU
profile, 66% of the server's busy time is a single better-sqlite3 `.all()`. Older pages are cheap
(2.9 ms). So the cold page is SQLite plan + page cache, not JS.

### 3.5 Git fan-out (DS-C3, `profile.ts git`, every git process traced with trace2)

`files` RPC 1,411 ms, `diff` RPC 1,043 ms, `files` again 8 ms (cached). In the RPC window:
14 git processes, 1,152 ms of git wall time, peak concurrency 2:

| git command | count | total ms | max ms |
|---|---|---|---|
| `diff --no-ext-diff --numstat` | 3 | 654 | 566 |
| `diff --no-ext-diff --name-status` | 2 | 241 | 237 |
| `status --porcelain=v2 --branch` | 1 | 211 | 211 |
| `hash-object` (untracked) | 1 | 34 | 34 |
| `rev-parse`, `add`, others | 7 | 12 | 8 |

JS is small: the `bb--git` worker spent 145 ms (a third of it compiling its module, because the worker is
started on first use), the server 52 ms. The cost is git itself, run 2-3 times over the same 2,500-file
change set, mostly serially. The `files` result lists 500 files (a cap) for a 2,501-line status.

### 3.6 Watcher and git refresh (DS-C1 worktree, `profile.ts watcher --no-prof`)

- Idle, 20 s, worktree open with a Diff-tab subscriber: **server 604 ms CPU (30 ms/s, 3% of a core)**,
  daemon 62 ms, watcher child 2 ms; no git processes. Server idle CPU is timers (WAL checkpointer
  100 ms poll, sweeps every 10 s, stall monitor).
- Burst: 200 new files + 50 edits over 2.5 s, plus 200 writes under `node_modules`, then 10 s:
  29 git processes (583 ms git wall time, peak 4): 4 `status`, 8 `diff --raw --numstat`, 4
  `diff --numstat`, 4 `hash-object`, 4 `add`, and only **1 `check-ignore`**. CPU: server 191 ms,
  daemon 109 ms, git worker 86 ms, watcher child 68 ms. 10 WS messages to the client.
- M12: the WS "work-status-changed" arrives after 94 ms; the `files` RPC lists the edit after ~470 ms,
  so the refresh path is debounce + git status/numstat, not the watcher.

### 3.7 Other measurements

- `lsof -a -d cwd -F pn -w -n` (bb's macOS cwd scan) takes 110-130 ms on this Mac with 622 processes.
  Cheap here; it scales with process count and open files on busier machines.
- M8b (worktree archive) is a near-fixed ~6-7 s on both DS-C1 and the tiny repo, for every contestant,
  so it is a delay in the destroy pipeline, not git or repo size. Candidates: the 2 s kill grace in
  `killProcessesWithCwdUnder` (`packages/process-utils/src/cwd-processes.ts:180`) and the environment
  removal sequence; needs a trace before work starts.
- PTY: 256 MiB `cat` delivers ~65-70 MB/s with 7-7.8 s of tree CPU (~27 ms CPU per MB across the PTY,
  daemon, server and client hops).

## 4. Ranked wins, mapped to workstreams

Each item: evidence, the metrics it moves, and an expected effect against shipped bb (Electron runtime).
Every replacement keeps the existing JS path as fallback (`MX_NATIVE=0` forces it).

| # | Win | Workstream | Evidence | Moves | Expected |
|---|---|---|---|---|---|
| 0 | Keep the runtime on a pointer-compressed V8 (Electron-as-Node, as shipped); benchmark packaged builds | process+startup+memory | 1,017 vs 462 MB, CLI 355 vs 253 ms, quick-open p95 +27% on Node 26; packaged fork = bb (table 2) | all | guard rail: no regression from the runtime |
| 1 | **Lazy, short-lived provider bridges**: answer `list_models` / CLI-status probes without keeping a bridge (probe in the daemon, or exit the bridge when the CLI is missing / after N s idle); host all ACP agents in one bridge process | process+startup+memory | 9 bridges at idle, no agent installed: ~190 of 462 MB (bb), ~520 of 1,017 MB (Node 26); 9 extra Node boots at t+1.5 s | M3, M11a, M1-h host, idle CPU | M3 -35 to -40% (~-170 MB), 9 fewer processes |
| 2 | **Parallel boot**: spawn the host daemon with the server instead of after `/health`; daemon retries the connection | process+startup+memory | daemon spawned at 902 ms, 150 ms after server health; host connected 1,361 ms | M1-h cold.host, M11a, (W) M1 | -400 to -600 ms on host connected (~-40%) |
| 3 | **Cold timeline query**: fix `ordering-context-query` (288 ms) and `event-query` (124 ms) on large threads with a covering index or a precomputed ordering table; later, the Rust reader pool / incremental fold | timeline, db+ingest | slow-build log on DS-B: 412 of 444 ms in two queries; 66% of server busy time in one `.all()` | M5-h cold, (W) M5a | cold page 437 -> <100 ms |
| 4 | **Git: dedupe and parallelize the Diff-tab reads**: one numstat and one name-status per refresh, status + numstat in parallel; then gix for status/refs, a status cache keyed by index mtime + watcher | git | DS-C3 `files`: 3x numstat (654 ms) + 2x name-status (241 ms) + status (211 ms), peak concurrency 2; watcher burst: 29 git runs | M7-h, M12, (W) M7 | M7-h files -40 to -60%; M12 refresh -30% |
| 5 | **Streaming ingest**: cache prepared statements (no per-call `prepare`, 10%), skip drizzle query building on the hot insert path (8.5%), sample `threadCpuUsage` instead of per statement (4.4%); then the SQLite writer thread (napi-rs) and fewer JSON/zod hops daemon -> server on the local machine | db+ingest | server JS 1.28 s / daemon 0.43 s per 8,000 deltas; `/health` p99 6.5 -> 10 ms while streaming | M6b, M6c, (W) M6a | M6b -20 to -30%, p99 below bb |
| 6 | **Fewer plugin host workers**: run small host plugins (keep-awake, concurrency-limit) in one shared worker or a worker thread; keep crash isolation for third-party plugins | process+startup+memory | 3 workers at idle, 16-22 MB each (bb) | M3 | -30 to -40 MB |
| 7 | **Startup compile cost**: Node compile cache (`module.enableCompileCache`) for server, daemon, workers and bridges; cache scoped plugin CSS | process+startup+memory | server ESM compile 160 ms + daemon 28 ms + 88 ms per claude-code bridge; CSS scoping 29 ms | M1-h, M11a, M14 | -100 to -200 ms cold |
| 8 | **PTY**: mx-pty behind `TerminalPtyAdapter`, no base64 double hop on the local machine | pty | 65-70 MB/s, 7-7.8 s CPU per 256 MiB | M10a | >=1.5x throughput, CPU -50% |
| 9 | **Quick-open index**: Rust file index + nucleo behind `list_paths` | host-io | cold first query 0.84-1.1 s (22k-file walk), warm p95 33 ms (bb) | M9a | cold first <200 ms, warm p95 <15 ms |
| 10 | **Idle CPU**: event-driven WAL checkpoint (after N commits) instead of a 100 ms poll; coarser idle timers | db+ingest, process | server 30 ms/s at idle with nothing running | M3 idle CPU, battery | idle server CPU -70% |
| 11 | **Watcher in-process** (`notify` + `ignore`), no parcel child | host-io | child 14-16 MB, 68 ms CPU per burst; only 1 `check-ignore` per burst, so the win is the process, not the ignore checks | M3, M12 | -15 MB, one process fewer |
| 12 | **Shutdown**: async log flush with a short deadline instead of `flushSync` spin; find the 3.4 s mode | process | `flushSync` 862 ms (server) / 701 ms (daemon) at exit; stop 0.6 or 3.4 s | M1-h stop, app quit | stop <300 ms |
| 13 | **Worktree archive**: trace the fixed ~6-7 s, then cut waits (cwd kill grace, sequential steps); libproc for the cwd scan | git, host-io | M8b 6.2-6.9 s on any repo size; `lsof` itself only 0.13 s here | M8b | archive -50% or more |
| 14 | **CLI**: lighter `status` path (no full SDK bundle), compile cache | process+startup+memory | 253 ms (bb, Electron) / 355 ms (Node 26) | M14 | <150 ms |

Not measured yet (windowed tier): timeline scroll FPS, delta-to-paint, Diff tab render, UI TTI. Run
`pnpm bench:windowed` on a dedicated GUI session before ranking UI work.

## 5. Reproduce

```sh
export PATH="$HOME/.cache/multiplex/bin:$PATH" TURBO_TELEMETRY_DISABLED=1 BB_TELEMETRY=false
pnpm build
cd bench
# upstream from source at the fork point (gitignored, local clone, no network):
git clone -q --shared --no-checkout .. data.noindex/bb-src && git -C data.noindex/bb-src checkout -q 41ff000702
(cd data.noindex/bb-src && pnpm install --frozen-lockfile --prefer-offline && pnpm build)
export BENCH_BB_SRC=$PWD/data.noindex/bb-src BENCH_BB_APP=/path/to/bb.app
node run.ts seed --contestants bb,mx,bb-src --datasets DS-0,DS-A,DS-B
node run.ts headless --contestants bb,mx,bb-src --iterations 3 --warmup 0 --out results/baseline-f2.jsonl
BENCH_MX_HEADLESS=app node run.ts headless --contestants bb,mx --metrics M1-h,M3,M6,M14 --iterations 2 --warmup 0

# profiles (mx; NODE_OPTIONS reaches every Node child; bb.app ignores NODE_OPTIONS)
node profile.ts tree                 # process tree + V8 heap per process (DS-A, 60 s idle)
node profile.ts startup              # spawn timeline + CPU profile exec -> plugins settled
node profile.ts stream               # CPU inside the DS-F streaming window
node profile.ts timeline             # DS-B timeline page, server CPU in the window
node profile.ts git                  # DS-C3 files/diff RPCs + git trace2 for every git process
node profile.ts watcher --no-prof    # idle CPU, burst of writes, git processes per burst
```

Harness changes made for this baseline (all under `bench/`): `profile.ts` (new); `start()` waits up to
60 s for the bench ports to free before failing (a runtime stopped mid-boot held a port and turned one
error into a cascade); M1-h's warm restart now waits for the host daemon before stopping (same cause;
measured values unchanged).
