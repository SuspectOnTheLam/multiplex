# @multiplex/native

The Multiplex native addon: Rust (napi-rs v3) replacements for bb hot paths, loaded with a
pure-JS fallback. The Rust crate is `native/crates/mx-bb-native`; this package builds it, ships
the `.node` file, and loads it.

Rule for every consumer: **the addon is optional**. If it is missing, fails to load, reports a
module as unsupported, or `MX_NATIVE=0` is set, the existing bb code path runs unchanged. Linux,
Windows, remote hosts installed from the npm host package, and stock behavior keep working without
Rust.

## Loading

```ts
import { loadNativeModule } from "@multiplex/native";

const native = loadNativeModule("cwd");
const processes = native
  ? await native.cwdProcessesUnder(directories)
  : await listProcessCwdsWithLsof(directories); // bb's existing code path
```

| Export | What it does |
|---|---|
| `loadNative(options?)` | The typed addon (`MxBbNativeAddon`) or `null`. Loads once per process and caches the result (pass `fresh: true` to bypass the cache, for tests and benchmarks). |
| `loadNativeModule(name, options?)` | The addon when module `name` is usable, otherwise `null`. Use this at call sites. |
| `getNativeCapabilities(options?)` | `{ cwd, watcher, files, pty, git, db, timeline }` booleans. A flag is true only when the addon loaded, reports the module as supported on this platform, exports every function of the module, and the module is not disabled by env. |
| `getNativeState(options?)` | Diagnostics: `{ addon, path, info, capabilities, reason, error }`; `reason` is `disabled`, `unsupported-platform`, `not-found`, `load-failed` or `api-mismatch` when the addon is unavailable. |
| `setNativeLogger(fn)` | Route the loader's debug messages (for example into the server's pino logger at debug level). Default: `util.debuglog("mx-native")`, shown with `NODE_DEBUG=mx-native`. |

Load failures are logged once, at debug level, and never thrown.

### Environment

| Variable | Effect |
|---|---|
| `MX_NATIVE=0` (`false`, `off`, `no`) | Force the JS fallback everywhere. Use it for A/B benchmarks (`bench/`) and bisecting. |
| `MX_NATIVE_DISABLE=pty,git` | Turn off individual modules, keep the rest. |
| `MX_NATIVE_PATH=/abs/file.node` | Load this file instead of searching. |
| `NODE_DEBUG=mx-native` | Print the loader's debug log with the default logger. |

### Where the loader looks

`prebuilds/mx-bb-native.<triple>.node` next to this package (resolved from the loader's own file,
then from `require.resolve("@multiplex/native/package.json")`), with any `app.asar/` path segment
rewritten to `app.asar.unpacked/` first. Triples follow napi-rs naming: `darwin-arm64`,
`darwin-x64`, `linux-x64-gnu`, `linux-arm64-gnu`, `linux-x64-musl`, `linux-arm64-musl`,
`win32-x64-msvc`, `win32-arm64-msvc`.

The addon also reports `nativeInfo().apiVersion`; the loader refuses an addon whose API version
differs from `NATIVE_API_VERSION` (falls back to JS). Bump both together on a breaking change to an
existing export; adding exports does not need a bump.

## Modules and their napi API

JS names are the camelCase of the Rust names. Types are in `src/addon.ts`. "Next" lists what the
module owner adds; it is not exported yet.

| Module | Seam it replaces (`docs/multiplex/compat-contract.md` §17) | Exported today | Next |
|---|---|---|---|
| `cwd` | `listLsofProcessCwds` / `listLinuxProcessCwds` in `packages/process-utils/src/cwd-processes.ts` (H8), and the `lsof -d cwd,txt` workspace check in `apps/host-daemon/src/workspace-processes.ts`: libproc `proc_listallpids` + `proc_pidinfo(PROC_PIDVNODEPATHINFO)`, `proc_pidpath` and `PROC_PIDREGIONPATHINFO2` on macOS, `/proc/*/cwd` on Linux. Windows: unsupported. | `cwdListProcesses(): ProcessCwd[]`, `cwdProcessesUnder(directories): Promise<ProcessCwd[]>` (bb's `isPathUnderDirectory` rules, own pid excluded), `cwdInspectProcesses(pids, directory): Promise<{ pid, inspected, matched }[]>` (cwd or executable/mapped file under `directory`; macOS), `cwdInspectSupported()` | **wired:** host daemon `environment.inspect_cleanup` on macOS. **wired:** `listProcessesWithCwdUnder` / `killProcessesWithCwdUnder` in `@bb/process-utils` through `setProcessCwdLister` (see below) |
| `watcher` | `ParcelWatcherBackend.subscribe` under `HostWatcher` (H5): the forked `@parcel/watcher` child | `watcherSubscribe(dir, { ignorePaths, ignoreSegments }, callback): WatcherSubscription` (`notify`/FSEvents, parcel's event coalescing and error messages, batches after 10 ms quiet / 500 ms max, over 10,000 events becomes `events dropped`), `watcherBackend()`, `WatcherIgnoreMatcher` (unused, see below) | **wired:** `createHostWatcherBackend()` in `@bb/host-watcher`, installed by the host daemon on macOS; other platforms keep the parcel child |
| `files` | `host.list_files` / `list_paths` (`file-list.ts`) and `@bb/fuzzy-match` `fuzzyMatchPaths` (H6); content search is net-new | `filesWalkPaths(root, options): Promise<FilesPathList>` (bb's walk, same order; parallel when unlimited; optional FSEvents watch that marks the list `stale`), `FilesPathList.candidates(query, limit)` / `filesPathCandidates(paths, query, limit)` (port of fzf-js 0.5.2 V1/V2 + bb's path tiers; returns the items `fuzzyMatchPaths` can return, the JS ranking then runs on them), `FilesPathList.searchContent(pattern, options)`; older `filesListPaths`, `filesFuzzyMatch` (nucleo), `filesSearchContent` stay exported but unused | **wired:** host daemon `host.list_files` / `host.list_paths`; `searchWorkspaceContent` in the host daemon (no RPC yet) |
| `pty` | `TerminalPtyAdapter` (`apps/host-daemon/src/terminals/terminal-manager.ts`) (H4), via `native/crates/mx-pty` (`raw::RawPty`). Wired: `apps/host-daemon/src/terminals/native-pty-adapter.ts` is the default adapter on macOS; node-pty stays the fallback (Linux, Windows, missing addon, `MX_NATIVE=0`, `MX_NATIVE_DISABLE=pty`, or a failed native spawn). | `ptySpawn({ file, args, env: ["K=V"], cwd, cols, rows }, onReady): NativePty` with `pid`, `takeOutput(maxBytes)`, `takeExit()`, `write`, `resize`, `pause`, `resume`, `hasExited`, `kill(signo)`, `close`; `class Utf8Sanitizer` (`push`, `finish`); `class TerminalMirror(cols, rows, scrollback?)`: `process(bytes)`, `resize`, `screenText()`, `tailText(n)`, `snapshot(maxHistory)`, `title` | enable on Linux after the CI matrix runs the parity tests there; screen-snapshot replay with `TerminalMirror` (needs a server/client contract change); daemon -> server output without the JSON relay hop (needs a host-daemon protocol change) |
| `git` | `bb--git` host reads and `createGitQueries` (H3): gix in-process for ref/rev reads, the git CLI for everything else | `gitHeadInfo(path)`, `gitRevParse(path, rev)`, `gitToplevel(path)` (Unix), `gitRead(cwd, args, input?): Promise<{ stdout, exitCode } \| null>` and `gitReadSync`: the exact stdout and exit code of `git <args>` for `rev-parse` (repo layout flags from the work-tree top, `[--verify] HEAD`, `--verify [--end-of-options] <HEAD\|full ref\|oid>^{commit}`), `symbolic-ref --quiet [--short] HEAD\|<ref>`, `for-each-ref [--count=N] --format=<%(refname)\|%(refname:short)\|%(refname:short)%09%(symref)\|%(refname)%00%(objectname)%00%(symref)> <literal ref prefixes...>`, `show-ref --verify --quiet <ref>`, `merge-base <HEAD\|oid> <HEAD\|oid>`, `hash-object -t tree --stdin` (empty input); `null` for anything else or any doubt (git's own shortening rules, ambiguous names, symrefs, several merge bases, bare/reftable/SHA-256/untrusted repos, sub-directories for path output). JS: `readGitNative(args, { cwd, env, input })` (refuses `GIT_DIR`-style env and non-neutral `GIT_CONFIG_*` keys) and bb's `withNativeGitReads(runGit)` | `status --porcelain=v2` (needs gix `status`; git's own status is already ~180 ms on 22k files), `log --left-right` for ahead/behind, numstat (stays on git for byte-identical counts; the host entry now runs fewer and parallel numstats instead) |
| `db` | `@bb/db` driver (H1/H2/H7): rusqlite writer + read-only reader pool over bb's unchanged schema | `dbSqliteVersion()`, `NativeDb.open(path, { readers })` with `executeBatch(sql)`, `run(sql, params?) -> changes`, `queryJson(sql, params?) -> string`, `readerCount`, `close()` | writer on its own thread; `appendDaemonEventsInTransaction`, timeline window select, pruning |
| `timeline` | timeline rebuild + JSON row diff (H1/H2); oracle `computeThreadTimelineDelta` + `test:timeline-history` | `class TimelineFold`: `apply(rowsJson) -> { upsertIds, changedIds, removedIds, orderChanged }`, `rowCount`, `reset()` | Not wired, on purpose (Wave F2 measurement, DS-B, 66-row window): `apply(JSON.stringify(rows))` costs 0.5-1.1 ms against 0.16 ms for the JS tag + `computeThreadTimelineDelta` even when every row is a new object, and hash/diff is under 10% of a push. The TS path got incremental instead (`apps/server/src/services/threads/timeline-head-state-memo.ts`). Revisit only for a Rust projection fold (thread-view), which is where push time goes. |

Also exported: `nativeInfo(): { version, apiVersion, platform, arch }` and
`nativeCapabilities()` (what the addon itself reports).

Git reads run inside bundled plugin host entries (`bb--git`, and every plugin that bundles
`bb-environment-provider-host`), where this package is bundled and cannot find `prebuilds/` next
to itself. `readGitNative` then also looks for `@multiplex/native` from the process entry
(`process.argv[1]`, the host daemon's `bb-plugin-host-worker.mjs` inside `bb-app`). `MX_NATIVE=0`,
`MX_NATIVE_DISABLE=git` and `MX_NATIVE_PATH` apply as usual. Parity: `cargo test -p mx-bb-native
git::` (differential tests against the git CLI: packed/loose refs, a tag shadowing a branch,
remote HEAD symrefs, annotated tags, detached and unborn HEAD, sub-directories, linked worktree,
separate git dir, submodule, criss-cross merge) and `test/git.test.ts`.

### cwd, watcher and files: how they are wired

- **Quick open (`host.list_files` / `host.list_paths`).** With the `files` module the host daemon
  walks with `filesWalkPaths` (the git-ignored set still comes from `git ls-files --others --ignored
  --directory`, as in bb) and keeps the list in Rust. A query asks `candidates(query, limit + 65)`,
  then bb's own `finalizeListedPaths` / `fuzzyMatchPaths` ranks those candidates, so scores,
  order and `positions` are produced by bb's JS code. Paths with non-ASCII characters are always
  candidates; a non-ASCII query ranks the whole list in JS. On macOS the list is kept while its
  FSEvents watcher has seen no change that can alter the walk (re-walked in the background after
  30 s, dropped after 60 s unused); elsewhere bb's cache rule applies (only walks over 500 ms are
  cached, refreshed after 2 s, at most 30 s).
- **Watcher.** `createHostWatcherBackend()` returns the native backend on macOS and the parcel
  subprocess elsewhere. Ignore entries keep parcel's meaning: plain entries are path prefixes,
  `**/name/**`, `**/{a,b}/**` and `*/**/name/**` become segment rules in Rust (checked against
  picomatch in `host-watcher` tests), any other glob is compiled with parcel's own picomatch and
  applied in JS. A `RegExp` entry or a `backend` option sends that subscription to the parcel
  fallback. bb's debounce (75/500 ms), rescan and overflow handling run unchanged in JS.
- **`git check-ignore` is kept.** `git check-ignore` never reports a directory that holds tracked
  files (bb's watcher tests rely on it after `git add -f`); `WatcherIgnoreMatcher` cannot see the
  index (gix's index feature is not enabled), and the baseline shows one `check-ignore` per burst,
  so it stays.
- **`@bb/process-utils` through an injection point.** `listProcessesWithCwdUnder` (behind
  `killProcessesWithCwdUnder` and `experimental_killProcessesWithCwdUnder`) asks the lister set with
  `setProcessCwdLister`, or the one published on `globalThis[Symbol.for("multiplex.processCwdLister")]`,
  for candidates and keeps bb's own filter (`isPathUnderDirectory`, own pid excluded); a lister error
  falls back to `lsof` / `/proc`. The host daemon installs `cwdProcessesUnder` at start; each plugin
  host worker publishes a lazy one (it loads the addon on first use), so the bundled worktree plugin's
  archive path uses libproc while `@get-bb/plugin-sdk` gains no dependency. Third-party plugins built
  against the published SDK keep `lsof`.

### PTY (`pty`) behavior

`ptySpawn` reproduces node-pty 1.2 on macOS so bb's `TerminalManager` sees the same process:
`posix_spawn` with `POSIX_SPAWN_SETSID` and an `open` file action that makes the slave the
controlling tty (no `spawn-helper`, no fork of the daemon), node-pty's termios (`IUTF8`, 38400
baud, its `c_cc` table), all signals reset, `POSIX_SPAWN_CLOEXEC_DEFAULT`, `argv[0]` = the file
as given, `PATH` lookup in the child environment, `PWD`/`TERM` set like node-pty, exit codes as
node-pty reports them (`exitCode` 0 and `signal` N when killed), and the exit reported after end
of file or 200 ms after the child was reaped. Output bytes are what node-pty's `StringDecoder` +
`Buffer.from` round trip produces (invalid UTF-8 becomes U+FFFD, split characters are joined), so
`terminal.output` chunks stay byte-identical for clients.

One I/O thread per terminal (at the spawning thread's QoS) reads the master and applies bb's
output batching rule (notify right away after a quiet period or once 64 KiB is pending, otherwise
every 4 ms), so JS wakes once per batch instead of once per ~1 KiB tty read. `TerminalManager`
takes the output as bytes (`onBinaryData`, DA queries answered on bytes) and keeps bb's own 4 ms /
64 KiB output batching, sequence numbers, scrollback caps, 1 MiB / 512 KiB flow control and exit
retention unchanged. (Flushing every native batch straight away was tried and dropped: it sent
more, smaller `terminal.output` messages and lowered M10a throughput from ~64 to ~60 MB/s; with
bb's batching the native adapter reaches ~70 MB/s against ~64 MB/s for stock bb.)

Tests: `native/crates/mx-pty/src/raw.rs` (Rust), `packages/native/test/pty.test.ts` (sanitizer
fuzzed against `StringDecoder`, spawn/exit/env), and
`apps/host-daemon/src/terminals/native-pty-adapter.test.ts` (node-pty vs native through
`TerminalManager`: identical output bytes, `stty -a`, open descriptors, controlling tty,
resize/input/Ctrl-C, close, a 3 MB flood with acks, pause at the window; DA byte path fuzzed
against the string path). Benchmark: `apps/host-daemon/src/terminals/terminal-pty-throughput.bench.ts`
(`node --conditions=source --import tsx <file> <payload> [iterations]`, `BENCH_ACK_DELAY_MS`).

### Adding an export

1. Add the Rust function in its module under `#[cfg(feature = "napi-bindings")] mod bindings`,
   with the logic in plain Rust above it and a unit test. Anything that can take more than about
   a millisecond returns a promise (`AsyncTask`, see `cwdProcessesUnder`), so it never blocks the
   event loop.
2. Add its type to `MxBbNativeAddon` in `src/addon.ts`. If the module cannot work without it, add
   its name to `NATIVE_MODULE_EXPORTS` so the capability flag requires it.
3. Call it in `test/addon.test.ts` (that test also fails on exports missing from the types).
4. At the call site, keep bb's code path as the fallback and benchmark both with `MX_NATIVE=0`.

Consumers add `"@multiplex/native": "workspace:*"` to their own `package.json` (pnpm does not
hoist workspace packages). esbuild bundles inline the loader (it is not in
`scripts/build-utils.mjs` `NATIVE_EXTERNAL_PACKAGES`). At run time the loader looks for the
prebuilds through `@multiplex/native/package.json`; when that does not resolve (the npm `bb-app`
tarball, which does not depend on this package) it uses the JS fallback. The desktop app depends
on it, so the packaged app ships the prebuilds in `node_modules/@multiplex/native`.

Plugin host entries built by `@bb/plugin-build` (`bb--git` and every plugin that bundles
`bb-environment-provider-host`) inline it from `src/`, through the `source` export
(`packages/plugin-build/src/workspace-source-resolution.ts`), so building a host artifact never
needs this package's `dist/` or the addon.

## Building

`pnpm build` (root) builds this package for the local platform: the TypeScript entry to
`dist/index.js`, then `scripts/build-native.mjs` runs
`cargo build --release -p mx-bb-native` and copies the library to
`prebuilds/mx-bb-native.<triple>.node`. If `cargo` or `rustc` is missing it prints a warning and
skips; the JS fallback stays in use.

```sh
pnpm --filter @multiplex/native build                          # TS + addon for this machine
node packages/native/scripts/build-native.mjs --target x86_64-apple-darwin   # cross build
node packages/native/scripts/build-native.mjs --debug          # debug profile
MX_NATIVE_SKIP_BUILD=1 pnpm build                              # skip the Rust step
MX_NATIVE_REQUIRE_BUILD=1 pnpm build                           # fail instead of skipping (CI)
```

The script honors `CARGO_TARGET_DIR` (turbo passes it through). The turbo task is not cached:
cargo is its own incremental cache, and a cached "skipped" result must not hide the addon later.

Tests:

```sh
cargo test --manifest-path native/Cargo.toml -p mx-bb-native   # Rust unit tests
MX_NATIVE_REQUIRE=1 pnpm --filter @multiplex/native test        # loader + every export
MX_NATIVE=0 pnpm --filter @multiplex/native test                # fallback path only
```

Without `MX_NATIVE_REQUIRE=1` the addon tests skip when no addon is built (for example in CI jobs
without Rust); the loader and fallback tests always run.

## Packaging

- **Desktop (electron-builder).** `bb-app` lists `@multiplex/native` as an optional dependency, so
  electron-builder copies the package (with `prebuilds/`) into the app's `node_modules`, and the
  existing `asarUnpack: ["node_modules/**"]` puts the `.node` file in `app.asar.unpacked`. N-API is
  ABI-stable, so the same file loads in Node and in Electron-as-Node without a rebuild; the macOS
  build signs it with the app. Verified with `run-electron-builder.mjs --mac --dir --arm64`: the
  addon lands in `Contents/Resources/app.asar.unpacked/node_modules/@multiplex/native/prebuilds/`
  and loads under the packaged Electron with `ELECTRON_RUN_AS_NODE=1`, resolved from
  `node_modules/bb-app`.
- **Prebuilt addons for every platform.** `.github/workflows/native.yml` (manual or
  `workflow_call`) builds `darwin-arm64`, `darwin-x64` (cross from arm64), `linux-x64-gnu`,
  `linux-arm64-gnu` and `win32-x64-msvc`, runs the Rust tests and a load smoke test on native
  runners, and uploads `native-<triple>` artifacts plus a combined `native-prebuilds` artifact.
  A desktop release job downloads `native-prebuilds` into `packages/native/prebuilds/` before
  `electron-builder`. Linux builds link against the runner's glibc (Ubuntu 22.04, glibc 2.35); an
  older glibc fails to load the addon and falls back to JS.
- **npm (`multiplex-app`) and the remote host package.** Not wired yet: this package is private,
  so an npm install of `bb-app` skips the optional dependency and runs the JS paths. Publishing
  would follow the napi-rs pattern (one `@multiplex/native-<triple>` package per platform as
  optional dependencies). `packages/bb-app/scripts/build-host.mjs` does not include it either.
