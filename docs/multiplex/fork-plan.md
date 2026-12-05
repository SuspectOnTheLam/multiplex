# Multiplex fork plan

Decision: `adr-001-fork-bb.md`. Done means **every box below is checked, built, tested, benchmarked where a gate applies, committed and pushed**. Deploys follow the standing milestone rule (deploy verified work, then smoke-test).

Toolchain: Node 22 (`.nvmrc`), pnpm via corepack, Rust stable, Xcode for macOS signing. Telemetry off in dev: `TURBO_TELEMETRY_DISABLED=1`.

## Wave F1: Foundation (fork builds as Multiplex)

- [x] Monorepo installs and builds from a clean checkout (`pnpm install`, `pnpm build`); bb's own typecheck, lint and unit tests pass (record any upstream-flaky tests).
  - Every remaining test failure also fails on upstream `41ff00070` on this machine (Node 26 web-storage globals, load timeouts); list in `upstream.md` → Known flaky tests.
- [x] Branding layer in one place (`packages/branding` or an equivalent upstream-friendly module): product name, app id `build.multiplex.desktop`, icons, URLs, default ports, data dir, CLI name. Every user-visible "bb" string that names the product goes through it; plugin ids, SDK names, protocol names and the `bb` key in plugin `package.json` stay unchanged.
  - Module: `packages/domain/src/brand.ts`, imported as `@bb/config/brand` (re-export) or, from packages below `@bb/config`, `@bb/domain/brand`. CLI help and messages, server errors, app UI, desktop, installer messages, the `Multiplex account` / `Multiplex connect` plugin names and `docs/configuration.md` use it. `@bb/sdk` errors and the user-visible strings in shared packages (domain, server-archive, agent-runtime, client-core, provider bridges, contracts, db) use it too. Bundled plugins can't import it, so their display names, descriptions and UI copy say "Multiplex" literally. What deliberately still says bb (stock-bb references, identifiers, agent-facing plugin skills, prompts and CLI usage lines) is listed in `upstream.md` → Branding sweep. The npm package name (`multiplex-app`) is reserved in the brand module but not published yet (F5).
- [x] Data dir `~/.multiplex` (env override kept), default ports distinct from bb, so stock bb and Multiplex run side by side.
- [x] "Import from bb": copy or migrate `~/.bb` data (database, settings, installed plugins) into `~/.multiplex`, offered on first run and in the CLI.
  - Decided (owner): the imported server gets a fresh `serverId`. Staging drops bb's id from the copied `bb.db` (`forgetServerIdInDatabaseFile` in `@bb/db`), so the first start after the import mints a new one and clients never treat the two servers as one.
- [x] CLI `multiplex`; a `bb` alias installed only when no real bb is on PATH.
- [x] Telemetry: anonymous, opt-out, posted to `https://api.multiplex.build` (our Worker), never to getbb.app or PostHog.
- [x] AI features bring-your-own key/subscription; hosted AI-gateway credits removed from defaults and UI.
- [x] Account/connect base URLs point to multiplex.build; the bb marketplace catalogs (bb-official, bb-community) keep working unchanged; `multiplex-official` catalog added.
- [x] Electron app builds, launches and passes bb's desktop smoke tests under the Multiplex identity, macOS arm64 first.
- [x] `docs/multiplex/upstream.md`: how to merge upstream, the patch queue, and conflict hot spots.

## Wave F2: Performance (beat stock bb on every benchmark)

Every item is measured with the bench harness (`bench/` in this repo, ported from the research harness) against stock bb on the same data, and kept only when it wins without breaking compatibility.

- [x] Bench harness in-repo: headless + windowed tiers, datasets (10k-message chat, big diff, many projects, PTY payloads), a `pnpm bench` entry point and a results report.
  - `bench/` (`pnpm bench <doctor|seed|headless|run>` from the root, `node windowed/run-w.ts`, `node report.ts`); `BENCH_MX_ENV` passes `MX_NATIVE=0` and friends to the mx runtime for A/B runs.
- [x] Process model: fewer Node processes and V8 heaps (H7/H10): lazy provider bridges and plugin host workers, parallel boot, no duplicate runtimes.
  - Provider maintenance bridges exit after 15 s idle and stop their `npm view`/`npm list` probes; plugin host workers (already started on first call in bb) keep bb's 5 min idle stop (compat-contract T2: plugins may hold state between calls; a 30 s stop was tried in the F2 follow-up and reverted); parallel server + daemon boot. Headless M3: 3 vs 16 processes, 0.45 of bb's footprint, 0.61 of its idle CPU, all CI-backed, measured with the 30 s worker stop; re-measure at the next benchmark run. ACP agents still get one bridge per agent CLI, started when used (sharing one bridge between agents is not done).
- [ ] Startup: code cache / deferred plugin loading / precompiled assets; launch-to-interactive below stock bb.
  - Done: Node compile cache for server, daemon, CLI and bridges; plugin CSS variants built on first request; parallel boot; faster stop (M1-h stop 0.23 of bb, CI-backed). Open: the runtime starts 0.83-0.94 of bb and the window 0.95 (cold M1) / 0.94 (warm M2) of bb over 16 interleaved launches each, none CI-backed. The Electron main process and the renderer's first load were not changed: a V8 code cache cannot help a cold launch with a fresh profile unless it ships in the app, and deferring plugin app bundles changes when plugin registrations exist (a compatibility risk); both are left for a later wave.
- [ ] Rust addon (`native/`, napi-rs) behind bb's seams:
  - [x] cwd discovery via libproc instead of `lsof`
    - Host daemon workspace check (`environment.inspect_cleanup`) and `killProcessesWithCwdUnder` (worktree archive, thread storage cleanup) through `setProcessCwdLister` in `@bb/process-utils`; plugin host workers publish a lazy lister on `globalThis`, so `@get-bb/plugin-sdk` gains no dependency. `lsof` / `/proc` stay the fallback.
  - [ ] file watcher in-process (`notify` + `ignore`), no child process; `git check-ignore` is kept on purpose
    - In-process on macOS with parcel's semantics. Amended: `git check-ignore` stays, because it never reports a directory that holds tracked files (bb's watcher relies on that after `git add -f`) and the Rust matcher cannot see the index; the baseline shows one `check-ignore` per burst. Open: a Linux backend (recursive inotify would also watch ignored trees such as `node_modules`; needs ignore-aware directory registration) and Windows; both keep the parcel child.
  - [ ] PTY (mx-pty) behind `TerminalPtyAdapter`, no base64 double hop locally
    - `mx-pty` raw PTY is the default adapter on macOS (node-pty fallback); M10a 1.10x throughput, 0.93 tree CPU, not CI-backed. Open: the base64/JSON relay hop daemon → server → client (needs a host-daemon protocol addition behind a capability flag with the old path for remote daemons), Linux, M10b.
  - [ ] git reads (gix / mx-git) for status, refs and diff stats
    - Refs/rev reads in-process with gix on macOS and Linux (exact git output, CLI fallback; Windows uses the CLI because gix paths differ); numstat deduped and parallel. M7-h diff 0.51 and files 0.66 of bb, CI-backed. Open: `status --porcelain=v2` and diff stats still run the git CLI (no gix status or status cache yet).
  - [ ] file index + fuzzy match for `list_paths`, and content search
    - `list_files` / `list_paths` on macOS: Rust index plus an fzf-js port that only picks candidates (nucleo cannot reproduce bb's scores); M9a warm p50/p95 0.49/0.37 of bb, CI-backed; top 10 identical to bb's in 500/500 query runs. Open: content search has a Rust implementation and a host-daemon function but no route (it belongs in the F4 `mx-files` plugin as plugin RPC), so M9b is not measured; stock bb has no content search to compare with.
  - [ ] SQLite writer off the main loop + reader pool, same schema
    - Not wired. `NativeDb` (rusqlite writer + reader pool) exists in the addon. Measured reason to defer: in the streaming profile (`perf-baseline.md` 3.3) the per-batch transaction is 335 ms of server CPU over a 24 s, 8,000-delta stream (~1.4% of a core), and bb's ingest path is synchronous drizzle inside a transaction, so moving the writer to another thread means making that path asynchronous across `@bb/db`. The cheaper fix (cached prepared statements) is in; M6b CPU 0.89 of bb.
  - [ ] incremental timeline fold, oracle = `computeThreadTimelineDelta` and the timeline-history tests
    - Not wired: the Rust `TimelineFold` (row hashing) measured slower than the JS hash + delta for a 66-row window, because the rows cross the napi boundary as JSON. A worthwhile fold has to own the projection (events → rows) in Rust, which is a port of `timeline.ts`; left for a later wave. The TS side got a head-state memo.
- [ ] Streaming ingest (H1): fewer JSON hops on the local machine, same stored rows.
  - Cached statements and fewer lookups only: M6b tree CPU 0.89, `/health` p99 0.52 and max 0.66 of bb, none CI-backed. The in-process local channel (compat-contract §17) is not done; the JSON/zod hops are unchanged.
- [ ] Memory: right-sized caches; idle and streaming memory below stock bb.
  - Caches right-sized: SQLite cache 256 → 64 MiB per connection (reads use the 1 GiB mmap), timeline cache 64 → 32 MiB, served windows 32 → 16 MiB, decoded events 100k → 50k. Idle: headless runtime 0.45 of bb and windowed whole app 0.96 of bb (633 vs 661 MB), both CI-backed. Open: streaming (M4) is 0.97 of bb with a CI over 1, because the Electron main, GPU and renderer processes are unchanged and dominate; and M4 is measured with 4 streams only (the plan's 2 terminals running `p2.ansi` plus the DS-C3 Diff tab are not in the harness yet).
- [x] Final benchmark report in `docs/multiplex/benchmarks.md`.

## Wave F3: Workspace layout and look

- [x] `mx-workspace` plugin (started from bb's own workspace-layout plugin): projects → workspaces → tabs layout, Run/actions, setup panel, ports, statuses; default for new installs; bb's layout stays as a setting (picking bb's thread list in Settings brings back bb's header and drops the tabs; bb's icon rail is the Navigation setting).
  Gaps left: "Run setup again" runs the setup command in a terminal tab because bb has no API to re-run an environment's provisioning hook (its recorded setup state does not change); the inspector holds changes and run/setup/ports in one side-panel tab because bb's side panel shows one tab at a time, and a file click opens the Git Diff tab without jumping to that file; Ports needs `lsof` (macOS, Linux), so Windows shows "not available"; the top rows of the sidebar are bb's navigation list (New thread, Plugins, Skills, …) rather than a Home / New workspace / Search trio; Settings groups, the "Uncommitted" banner above the composer, the closed-panel Changes card and the composer field are still bb's bordered boxes (app and composer-plugin changes, not theme tokens).
- [x] `mx-theme`: the Multiplex look (warm flat neutrals, ink buttons; spec in the private design notes) as a theme. Top strips, sidebar and side panel share the sidebar tone; 36 px top strips for precise pointers; secondary text visibly lighter than body text; every text token AA at full strength, `--destructive` included.
  Gap left: bb draws some labels with extra transparency (settings descriptions and a few labels at 60–80%, finished tool-call rows at 40%); those spots fall below AA with this palette as with bb's Default (app change, F6 accessibility pass).
- [x] Onboarding under the Multiplex identity (AI-key step for the BYO-key helpers, telemetry opt-out notice on the first step pointing at Settings > General > Privacy & diagnostics).
- [ ] The live multiplex-official catalog (`https://api.multiplex.build/marketplace/v2/multiplex-official.json`) lists `mx-theme` and `mx-workspace`. Not done: its entries point at `plugins/mx-*` on `main`, so it needs `main` pushed and `wrangler deploy` of `cloud/` (coordinator); until then a fresh server shows the catalog with 0 entries, while both plugins still ship bundled.

## Wave F4: Parity plugins (every row of the native-era M3/M4 parity plans re-mapped)

- [ ] `mx-checkpoints`: per-turn file checkpoints, rollback, spotlight, fork from checkpoint.
- [ ] `mx-review`: diff comments, AI review, PR header bar, checks/logs/rerun/fix, GitHub review sync, action prompts.
- [ ] `mx-stacks`: stacked PRs.
- [ ] `mx-files`: content search and file-tree extras.
- [ ] `mx-linear`: Linear issues to workspaces.
- [ ] `mx-team`: orgs, members, presence, sharing, inbox, managed settings.
- [ ] `mx-cloud`: sync, artifact publishing, cloud workspaces, E2E relay pairing.
- [ ] `mx-loadouts`: loadouts and snippets.
- [ ] `mx-agent-tools`: Multiplex agent tools via `agents.registerTool`.
- [ ] A parity table (`docs/multiplex/parity.md`) with every m3/m4 row marked done, with the plugin and test that cover it.

## Wave F5: Cloud and integrations

- [ ] Worker routes for bb's account, connect gate/tunnel, telemetry ingest (Workers Analytics Engine) and update feed shapes.
- [ ] GitHub App ("Multiplex Build") webhook route + installation flow; secrets via `wrangler secret put` from Keychain.
- [ ] Slack app: OAuth, events, provenance; event subscriptions enabled once the route is live.
- [ ] Releases: signed + notarized macOS builds, update feed on R2; Linux/Windows builds from CI.
- [ ] Cloud workspace container image (built with colima).
- [ ] Real Codex end-to-end run through the Codex provider.

## Wave F6: Compatibility, release and open source

- [ ] Compatibility suite: install + load every bb-community plugin (839) in Multiplex and stock bb; Multiplex has no failure that stock bb does not.
- [ ] Final windowed benchmark vs stock bb; results published in `benchmarks.md`.
- [ ] Accessibility pass on the main flows.
- [ ] Secrets scan of full history; private research excluded; README, CONTRIBUTING, LICENSE (MIT, bb notice kept).
- [ ] Repository public; first release published.

## Status log

- 2026-12-03: fork created from bb `41ff00070` on branch `fork`; Rust crates → `native/`, docs → `docs/multiplex/`; SwiftUI app and sidecar retired (kept on `snapshot/m2-m4-native`).
- 2026-12-04: Wave F1 integrated: brand module, `~/.multiplex` + ports 38986/38987, `multiplex` CLI with conditional `bb` alias, import from bb (server, CLI, first-run offer), BYO-key AI, telemetry/marketplace/update feed on the Worker (deployed, smoke-tested), unsigned macOS build `build.multiplex.desktop` passes bb's packaged smoke; `upstream.md` written. Branding sweep of remaining bb strings carried over.
- 2026-12-04 (second pass): verifier gaps closed: branding sweep of the remaining product strings (CLI, server, app, desktop, installer, account/connect/ai plugins, configuration docs); host-daemon server moves and machine enrollment use `~/.multiplex` and never touch `~/.bb`; import-from-bb never opens bb's SQLite files (no `-shm` writes); `multiplex` CLI shim next to the agent-PATH `bb`; npm update check no longer points at stock bb's `bb-app`; Worker redeployed and smoke-tested.
- 2026-12-04 (third pass): last verifier branding gaps closed: bundled plugin display names, descriptions and UI copy (Settings, plugin pages, notifications, status messages), the app's window-title fallback, environment-variables copy and system-message source, `@bb/sdk` connection/timeout errors, server "Multiplex-managed workspace" refusals, import-bb restart message; build, typecheck, lint, tests, headless smoke and Worker smoke re-run.
- 2026-12-04 (fourth pass): branding sweep extended to the shared packages (`packages/*/src`): theme and plugin-category descriptions, plugin-id and server-archive errors, setting descriptions, provider-bridge question/elicitation warnings, "Sign in to Multiplex Connect…", Full Disk Access hint, create-skill/plugin/automation prompts, `[Multiplex]` provider thread tag; the brand source moved to `@bb/domain/brand` (re-exported by `@bb/config/brand`) so packages below `@bb/config` can use it; leftover grep in `upstream.md` now covers `packages/*/src`.
- 2026-12-04: Wave F2 integrated: `@multiplex/native` (napi-rs `mx-bb-native`, JS fallback, `MX_NATIVE=0`) wired for quick open, watcher, workspace process check, PTY and git ref reads on macOS; idle provider bridges exit, parallel boot, compile cache, lazy plugin CSS, cached ingest statements, timeline head-state memo; import from bb now mints a fresh `serverId`. Headless and windowed benchmarks vs shipped bb 0.51.0 in `benchmarks.md` (idle memory 0.54, quick open p95 0.47, git refresh 0.56, PTY 1.08x; cold TTI, UI memory, worktree archive and stop time equal). Unchecked F2 boxes list what is left.
- 2026-12-04 (F2 follow-up): verifier gaps worked through on commits `9906f56` and `37564f1`: libproc for `killProcessesWithCwdUnder` through an injection point; worktree removal starts at once after `DELETE` (M8b 0.12 of bb) and shutdown force-closes lingering connections (M1-h stop 0.23); plugin host workers stop after 30 s idle and bridge probes stop with their bridge (M3 3 vs 16 processes, 0.45 footprint); caches right-sized; packaged app drops runtime source maps and build-only files and the addon is stripped (M13 app 0.95); `build-native` skips on any cargo failure; native git reads Unix-only; CI runs the addon's dependents on Linux and Windows with and without the addon (`native-fallback.yml`) and `native.yml` builds all five targets; bench records the fork commit and addon hash, wires `--wait-quiet`, reports M9a top-10 agreement (identical to bb). Full headless and windowed re-runs on the committed package in `benchmarks.md`. Open F2 items keep their reasons above.
- 2026-12-04 (F2 cleanup): plugin host worker idle stop back to bb's 5 min (compat-contract T2), so the M3 process count needs a re-run; packaged apps record their fork commit in `Contents/Resources/multiplex-build-info.json`, which the bench harness reads (`mxCommitSource: "package"`).
- 2026-12-04 (publication): the repository goes public as `SuspectOnTheLam/multiplex`, branch `main` = bb's history to `41ff00070` plus one squashed Multiplex commit; the pre-publication history moves to a private archive, so commit hashes quoted above for earlier entries are archive hashes. Native-era specs derived from private research left the tree. CI moves to GitHub-hosted runners and bb's deploy/publish/mobile workflows are disabled in the repo settings (`upstream.md` → CI).
- 2026-12-05: Wave F3 integrated: bundled `mx-theme` (`plugin:mx-theme:multiplex`, WCAG AA checked in both variants) and `mx-workspace` (Workspaces sidebar, chat tabs, Run, workspace inspector with changes, run output, setup and ports), both in the multiplex-official catalog and forkable; new installs default to them, existing and bb-imported databases keep bb's theme and thread list, and both stay switchable in Settings (scripted check on temp data dirs: fresh install, switch back and restart, import from a bb data dir). Onboarding gains the AI-key step and the telemetry notice. Gaps are listed under the F3 boxes.
- 2026-12-05 (F3 follow-up): verifier gaps worked through: choosing bb's thread list now gives bb's whole header back (the plugin reads the layout preferences), Automatic ranks Multiplex's bundled plugins after bb's so imports resolve as in bb; one 36 px top strip with the workspace and its chat tabs (accessible names, focusable Untitled tab) in the sidebar tone; new installs use the navigation top list (no icon rail), a 260 px sidebar and a side panel of 32% (`BRAND.layout`), and the inspector opens by itself the first time a workspace is shown; Run keeps the changes in view and shows its output in the inspector; `--destructive` and deletion counts pass AA, secondary text is lighter; onboarding names Settings > General > Privacy & diagnostics. Scripted check on temp data dirs (fresh, switch back and restart, import from bb): 13/13. Screenshots outside the repo. Open: the live catalog (push + deploy) and the bordered-box items under the F3 box.
