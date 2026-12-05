# 11 — The compatibility contract: what the fork must keep, and what it may replace

Goal: any plugin that installs and runs on bb at the pinned SDK installs, runs and renders the same on Multiplex. Catalog, install, update, uninstall and publish behave the same at the HTTP, CLI and UI level (05 §8). The CLI, SDK, mobile app and agents' `bb …` calls keep working.

Sources: findings 01 (plugin system), 02 (frontend/shell), 03 (backend), 05 (marketplace + compat suite), 06 (connect/telemetry/CLI). bb paths are relative to a bb source checkout (commit `8dd1acb62`).

## 0. Pinned versions (the compatibility target)

| Item | Value | Where |
|---|---|---|
| bb app version | 0.51.0 | `CHANGELOG.md` head; the shipped `latest-mac.yml` update feed |
| Plugin SDK | `@get-bb/plugin-sdk` **0.6.221**, major **0** | `packages/plugin-sdk/package.json:3`, `packages/domain/src/plugin-sdk-version.ts:1-3` |
| SDK compatibility rule | satisfied if semver matches, **or** the range floor has the same major as the host and host ≥ floor | `apps/server/src/services/plugins/sdk-compat.ts:4-11` |
| Plugin artifact format | `artifactFormatVersion` 1, or 2 with chunks | `packages/plugin-build/src/plugin-artifact-meta.ts` |
| Provider bridge protocol | `PROVIDER_BRIDGE_PROTOCOL_VERSION = 2`, delta grammar **v3** only | `packages/provider-bridge-protocol/src/version.ts:1-4` |
| ACP client protocol | v1 | `packages/provider-bridge-acp/src/client/capabilities.ts:4` |
| Host-daemon protocol | `HOST_DAEMON_PROTOCOL_VERSION = 288`, exact match | `packages/host-daemon-contract/src/protocol.ts:1-16` |
| Host RPC worker protocol | `experimental_apiVersion: 1` (host entry), worker IPC v2 (internal) | `packages/plugin-sdk/src/host-contract.ts:149-179`, `apps/host-daemon/src/plugin-host-worker.ts:5` |
| Tunnel protocol (bb connect) | `PROTOCOL_VERSION = 1` | `packages/tunnel-contract/src/index.ts:1-3` |
| Telemetry wire | v1 | `apps/telemetry/src/batch.ts:1-118` |
| Marketplace manifest | `schemaVersion` 1 (strict) and 2 | `apps/server/src/services/plugin-catalog/marketplace-manifest.ts:228-272` |
| Collection manifest | `.bb/plugins.json` `schemaVersion: 1` | `apps/server/src/services/plugins/collection-manifest.ts:45-47` |
| Plugin JS runtime | Node **≥ 22.19** semantics (`registerHooks` needs ≥ 22.15) | root `package.json:6-8`, `.nvmrc` = 22.19.0 |
| Host-provided natives | `better-sqlite3@12.11.1` (server, plugin ABI); `node-pty@1.2.0-beta.15`, `@parcel/watcher@2.6.0` (daemon, internal) | `package.json:88`, 05 §6.4 |
| Frontend shared libs | React 19 (+ react-dom), Radix (10 packages), sonner, vaul, clsx ^2, tailwind-merge ^3, class-variance-authority ^0.7, `@pierre/diffs`, versioned zod | `packages/plugin-build/src/runtime-shims.mjs:68-107` |
| Default ports | server 38886, host daemon 38887 | `packages/config/src/runtime.ts:83-84` |

**Rule for the fork:** ship exactly bb's SDK version (or newer, from upstream). Never ship an older SDK than any listed plugin's floor (the common floors are `>=0.6.157`, `>=0.6.132`, `>=0.6.104`, `>=0.4.87`, `>=0.6.49`; oldest `>=0.4.6`; 05 §6.1).

## 1. Contract tiers

| Tier | Meaning | Examples |
|---|---|---|
| **T0 ABI** | byte- or API-identical; any change breaks shipped plugin bundles | `BbPluginApi`, `__bbPluginRuntime` slots, manifest schema, `storage.database()` handle, bridge protocol, host entry context |
| **T1 wire** | identical on the wire; external processes or remote parties depend on it | `/api/v1` + `/ws` + `/ws/terminals`, marketplace JSON, tunnel frames, telemetry batch, host-daemon protocol (if interop) |
| **T2 behavior** | same observable behavior and limits | install flags, time boxes, reload teardown order, refresh cadences |
| **T3 internal** | free to replace for performance, as long as T0–T2 hold | DB driver, timeline projection engine, PTY/watch/git/search implementation, process layout, shell |

---

## 2. T0 — Plugin package and manifest

| Contract | Exact rule | Ref |
|---|---|---|
| Manifest file | `package.json`; root schema `.passthrough()`; `bb` object **strict** (unknown keys reject) | `packages/domain/src/plugin-manifest.ts:79-130` |
| Required | `name`, `version`, `bb.name`, `bb.description`, `bb.branding` (icon or `logo.light`), `bb.server` | same |
| Optional | `bb.app`, `bb.host`, `bb.skills` (default `["skills"]`), `bb.themes[]`, `bb.branding.experimental_icons` (≤64, ≤32 KiB each), `bb.experimental_providers[]`, `engines.bb`, `engines.bbPluginSdk`, `keywords`, `bbMarketplace` | 01 §2.1 |
| SVG validation | reject-only validator (no script/foreignObject/image/style/`on*`/external href/`url()`); served with `nosniff` + `default-src 'none'` | `apps/server/src/services/plugins/manifest.ts:128-155` |
| Plugin id | `derivePluginId`: last `/` segment, strip `bb-plugin-`, lowercase, non-`[a-z0-9-]`→`-`, trim; reserved `npm cache runtime snapshots`; prefix `bb--` reserved; bundled ids reserved; retired ids map to successors | `packages/domain/src/plugin-id.ts:14-60` |
| Build meta | `dist/{server,app,host}.meta.json` with `sdkMajor`, `sdkVersion`, `artifactFormatVersion`, `pluginId`, `pluginVersion`, `builtWith`; app adds `runtimeSlots`, `chunks`, `entryChunks`, `chunkRuntimeSlots` | `plugin-artifact-meta.ts`; 01 §2.2 |
| Collection repos | `.bb/plugins.json` `{schemaVersion:1, name, plugins:[{name, source}]}` | `collection-manifest.ts:45-47` |
| Themes | selectable id `plugin:<pluginId>:<themeId>`; `codeTheme` = bundled name or VS Code theme JSON | `plugin-manifest.ts:99-114` |

## 3. T0/T2 — Server plugin runtime (`bb.server`)

**Loading (T2, plugin-visible):**
- TS entries (path installs, source builtins) are compiled with pinned esbuild to CJS at `<dataDir>/plugins/runtime/…` and `require()`d. Prebuilt `dist/server.js` matching the SDK major is `import()`ed as ESM; otherwise it is rebuilt from source (`plugin-runtime.ts:1350-1443, 2253-2285`).
- Specifier redirection (`node:module` `registerHooks`, `plugin-runtime.ts:172-215`): `@get-bb/plugin-sdk`, legacy `@bb/plugin-sdk` → host SDK; `better-sqlite3` → host copy; builtin `zod` → host copy. Native deps in plugins → "native dependencies are not supported in BB plugins" (`:2297-2307`).
- Factory time box **30 s** (`:352`), preparation 60 s. `AsyncLocalStorage` attribution (`:633`).
- Status enum: `starting | running | error | incompatible | missing | disabled | degraded | needs-configuration` (`packages/server-contract/src/api/plugins.ts:10-19`).
- Reload: candidate generation; on throw keep old; on success teardown in order: WS close 1012 → CLI/RPC signals abort → host workers stop → pending inputs interrupted → services aborted (5 s, hung → `degraded`) → dispose hooks LIFO → 5 s handler grace → DB handles closed → old `bb` throws `PluginContextStaleError` (01 §14).
- Runs in the **same process** as the server, with full Node APIs (fs, child_process 338 plugins, net 37, `node:sqlite` 20, worker_threads 5; 05 §6.4).

**`BbPluginApi` (T0), `packages/plugin-sdk/src/backend-contract.ts:2324-2410`:** every member in 01 §7 with its limits. The limits that plugins observe:

| Member | Limits / semantics |
|---|---|
| `settings.define` | types string(secret, multiline) / boolean / number / select / project; Standard Schema server-side; secrets in `secrets/` 0600, never to the frontend |
| `storage.kv` | JSON in `bb.db`, ≤256 KB per value, namespaced by plugin id |
| `storage.database()` | **better-sqlite3 `Database` handle** to `<dataDir>/plugins/<id>/data.db`; WAL, `busy_timeout` 5000, incremental auto_vacuum; same handle per load; closed on reload (`:187-205`) |
| `storage.migrate` | append-only, statement hashes in `_bb_migrations` |
| `http.route` | handler gets a **Hono `Context`**; mounted at `/api/v1/plugins/<id>/http/<path>`; auth `local` (signed-in + bb Origin + JSON for non-GET) / `token` (`x-bb-plugin-token` or `?token=`) / `none`; `experimental_oauthScope` |
| `http.experimental_websocket` | same namespace; closes 1012 on reload |
| `rpc.register` | `POST /api/v1/plugins/<id>/rpc/<method>`; result `{ok:true,result}` / `{ok:false,error:{code,message,issues?}}`; caller identity via per-load server token; tags/keyTags/invalidates; `experimental_whileWatched`; `experimental_retryable` |
| `realtime.publish` | WS `{type:"plugin-signal", pluginId, channel, payload}` to every client |
| `background.service` | restart backoff 1 s → 60 s, healthy reset 5 min, stop 5 s |
| `background.schedule` | durable `(pluginId,name)`, 5-field cron, 10 s sweep, missed runs coalesced, never overlapping |
| `cli.register` | `bb <name> …` (core names win), `bb plugin run <id>`; output ≤32 MiB |
| `agents.registerTool` | names unique across plugins; zod or JSON Schema; effective at next session start; results text/image |
| `agents.configure`, `contributeInstructions` | per-thread selection; instructions ≤32,768 chars, sync |
| `providers.register` | decl in `backend-contract.ts:1645-1815`; first live registration wins; needs `bb.host` |
| `ui.requestInput` | default 10 min, cap 7 days; rendered by the plugin's `pendingInteraction` slot |
| `ui.registerMentionProvider` | triggers `@ # $ ! ~`; 2 s time box; resolve at send time |
| `events.on` | `thread.created/active/idle/failed/archived/unarchived/deleted`, `interaction.pending`, `message.queued/dispatched/cancelled`, `turn.failed`, `experimental_thread.*`, `experimental_terminal.input`, `experimental_host.deleted`, `experimental_environment.removed`; fire-and-forget |
| `experimental_hooks.on("message.dispatch")` | chain in install order; proceed / wait{reason,recheckAt} / reject; **fail-closed**, 10 s box, global lock |
| `experimental_hooks.on("thread.delete_finalize")` | proceed / wait; 10 s re-ask |
| `experimental_environments` / `experimental_machines` / `experimental_serverAccess` / `experimental_aiServices` | registries as in `environment-provider.ts`, `machine-provider.ts`; AI: titles/commit 8 s, voice 70 s |
| `hosts.experimental_client`, `ensureSharedPortTunnel`, `declareSharedPorts` | §5 |
| `status.needsConfiguration`, `server.*`, `sdk`, `onDispose` (LIFO), `onInstall` (≤30 s) | — |
| `bb.sdk` | full `@bb/sdk` surface (18 areas) over loopback `/api/v1`, plugin-bound; `callRpc` 75 s |

SDK subpath exports that bundles import (T0): `.`, `./app`, `./host`, `./provider-bridge`, `./provider-bridge/testing`, `./provider-bridge/acp`, `./provider-bridge/acp-next` (deprecated alias), `./environment-provider`, `./machine-provider`, `./process`, `./testing`, `./testing/app`, `./testing/host`, and 13 `./internal/*` paths used by first-party plugins (`packages/plugin-sdk/package.json` `exports`). Two community plugins import `@get-bb/plugin-sdk/ai-services`, which is **not** an export (05 §6.4); they fail or are type-only on bb too, so the fork must not add it silently. Note: host and bridge bundles **embed** bb's `process-utils` via `experimental_runVcsProcess` and `experimental_spawnPortableProcess` (`plugin-sdk/src/host.ts:66`, `provider-bridge.ts:275`), so those behaviors are frozen into built plugins.

## 4. T0 — On-disk layout

Server side (`<dataDir>` default `~/.bb`, `BB_DATA_DIR`; `docs/configuration.md:4,125`):

| Path | Content | Uninstall |
|---|---|---|
| `plugins/<id>/data.db` | plugin SQLite | survives |
| `plugins/<id>/secrets/` | secret settings 0600 + HTTP token | deleted |
| `plugins/<id>/files/` | `storage.experimental_directory()` 0700 | deleted |
| `plugins/<id>/logs/plugin.log` | JSONL, rotated at 5 MB | — |
| `plugins/<id>/preserved-source/` | copy of a path install in a managed folder | — |
| `plugins/npm/`, `plugins/cache/{npm,git}/`, `plugins/runtime/`, `plugins/snapshots/`, `plugins/toolchain-*` | install prefixes, managed artifacts, built server bundles, pre-update snapshots, pinned esbuild+Tailwind | GC |
| `bb.db` | main DB (KV rows, plugin rows, everything else) | — |
| `telemetry-id-v2`, `telemetry-outbox.json`, `local-access-token`, `bb-app-runtime.json`, `config.json`, `env.json`, `client.json`, `bin/bb` | launcher/telemetry/CLI state | — |

Host side: `<daemonDataDir>/plugins/<encodeURIComponent(id)>/{host-data,bridge-data}/`; temp `bb-host-<id>-*`, `bb-provider-bridge-<id>-*`; host artifact cache keyed by id + sha256 (`packages/process-utils/src/plugin-process-paths.ts:16-38`, `apps/host-daemon/src/plugin-host-artifact-cache.ts:15-35`). Worktrees: `~/.bb/plugins/environment-git-worktree/host-data/worktrees/<thread-id>/<repo>` (`docs/worktrees.md`).

Bundled roots resolve `packages/bundled-plugins/dist/<name>` → `<server>/builtin-plugins/<name>` → `plugins/<name>` (`builtin-registry.ts:327-358`).

## 5. T0 — Host entry (`bb.host`)

- Built to `dist/host.js` (esbuild, ESM, node22, self-contained, no private `@bb/*`); ≤256 MiB; server records sha256; daemon fetches on demand, verifies, caches (`build-plugin-host.ts:204-321`, `docs/provider-plugin-api.md:510-520`).
- **Host RPC worker** (default export `experimental_defineHostEntry({contract, experimental_signals?, handlers, dispose?})`). Context: `signal`, `lifecycle.signal`, `experimental_paths{dataDir,tempDir}`, `experimental_emitSignal`, `experimental_watch({rootPath, ignoredPaths?, debounceMs?, maxWaitMs?}, listener)` with events `changed{changes[{path,type}]} | rescan-required | watch-error`, `experimental_retainWorker()` (`host-contract.ts:111-135`).
- Limits (T2): start ≤10 s; idle stop 5 min with no call/watch/lease; 256 active calls and 32 MiB in-flight input per plugin; input ≤32 MiB, output ≤8 MiB; call timeout 30 s + 5 s cancel grace; 256 watches/worker; 4,096 ignores/watch; batch ≤4,096 paths / 1 MiB; debounce 10–5,000 ms; maxWait ≤30 s; dispose ≤5 s; `experimental_retryable` gives one transparent retry; env: normalized user PATH, `BB_*` stripped (01 §5.1).
- Server side: `bb.hosts.experimental_client({contract, experimental_signals}).call(method, input, {hostId, signal})`, `.experimental_onSignal`, `.experimental_onWorkerExit`.
- Helpers in `@get-bb/plugin-sdk/host`: `experimental_nativeRootsHostContract`, `experimental_resolveClaudePluginRoots`, `experimental_resolveVendorPluginRoots`, `experimental_killProcessesWithCwdUnder`, `experimental_readProcessIdentity`, `experimental_sanitizeInheritedChildProcessEnv`, `experimental_spawnPortableOutputProcess`, `experimental_runVcsProcess`, `experimental_sliceUtf16Head/Tail`.
- **Not contract (T3):** the worker IPC between daemon and `plugin-host-worker.ts` (`call | cancel | abandon | dispose | watch-*` / `result | signal | lease-* | watch-*`, `plugin-host-worker.ts:131-150, 417-593`). Both ends are ours. A Rust daemon may keep the JS worker and speak this IPC, or replace the worker shim.

## 6. T0 — Provider bridge protocol

- Spawn: `node bb-provider-bridge-worker.mjs <bridgeModulePath> <pluginId> <pluginDataDir>`; imports `experimental_providerBridge`; `start({pluginId, dataDir, tempDir})`; bounded stdin lines → `handleLine`; `onClose` on EOF; SIGTERM/SIGINT hooks; importing must start nothing (`packages/provider-bridge-protocol/src/bridge-worker-entry.ts:16-118`). Env: allowlist; `BB_*` stripped except `env.passthrough` (≤32) and contributed env.
- Transport: NDJSON JSON-RPC 2.0 over stdio both ways; independent id spaces; `-32602` bad params, `-32601` unknown method; unknown notifications ignored; non-protocol stdout ignored; oversize lines discarded (`docs/provider-bridge-protocol.md:32-72`).
- Error codes: `INVALID_PARAMS -32602`, `METHOD_NOT_FOUND -32601`, `BRIDGE_ERROR -32000`, `NO_ACTIVE_TURN -32001`, `SESSION_NOT_RESTORABLE -32002`, `FORK_CHECKPOINT_UNSUPPORTED -32003`, `MISSING_EXECUTABLE -32004`; `error.data.recovery{kind,message,retryable}` (`errors.ts:4-12`).
- Runtime → bridge (19): `initialize` (`{protocolVersion, client, grammarVersions}` → capabilities `sessionRestore, threadArchive, threadRename, threadGoalClear, fork, approvalEnforcedBy, grammarVersions, steerMode, skills{configure,reconfigure?}, commands{list}`), `model/list`, `commands/list`, `provider/health`, `provider/usage`, `provider/installation/status`, `provider/installation/run` (daemon executes the command), `thread/start`, `thread/resume`, `thread/fork`, `thread/stop` (flush settling deltas first), `thread/discard`, `thread/archive`, `thread/unarchive`, `thread/goal/clear`, `thread/name/set`, `thread/backgroundTask/stop`, `turn/start`, `turn/steer`, `skills/configure` (`requests.ts:11-32`; params in 01 §9.3).
- Bridge → runtime notifications: `thread/delta` (all delta kinds and item shapes in `thread-delta.ts:61-422`), `thread/identity`, `session/replaced`, `provider/recovery`, `provider/raw`, `error`, `notifications/cancelled`. Requests: `item/tool/call` → `{success, contentItems}`, `interaction/request` (`notifications.ts:4-54`, `bridge-requests.ts:4-42`).
- Execution options on every session/turn call: `{model?, serviceTier?, reasoningLevel?, promptMode?, sessionOptions?, instructions?, envVars?, providerOptions?, permissionMode, permissionScope, approvalReviewer, permissionEscalation}` (`packages/domain/src/shared-types.ts:537-559`).
- Runtime obligations (T2): the delta assembler's invariants (id minting, turn/item lifecycle, 50 ms text batching, held turns, background delegations, host-side grammar enforcement, turn-start watchdog, extension-kind schema at ingest ≤64 KiB, emitter rule → `provider/unhandled`); model catalog cache per machine/scope with fingerprint invalidation (10 min refresh); command catalog 60 s; installation status 30 s; record mode `BB_PROVIDER_BRIDGE_RECORD_DIR`. **Oracle:** `@get-bb/plugin-sdk/provider-bridge/testing` conformance + replay kit, `packages/provider-parity`, `tests/scripted-echo-provider`.
- ACP (via `provider-bridge/acp`): client protocol v1; methods `initialize, authenticate, session/new|load|resume|fork|prompt|cancel|close|delete|set_mode|set_model|set_config_option`, `session/update`; agent→client `session/request_permission`, `fs/read_text_file`, `fs/write_text_file`; `terminal/*` → `-32601`; dialects `acp, grok, omp, opencode, fx`; launch spec schema `launch-spec.ts:32-55`.
- Approvals: payload subjects `command | file_change | permission_grant | plan | tool_use`; decisions `allow_once | allow_for_session | deny`; questions ≤10 × ≤4 options; plugin requests `"<pluginId>/<name>"`; answers ≤64 KiB (`packages/domain/src/pending-interactions.ts:131-424`).

## 7. T0 — Frontend plugin runtime (`bb.app`)

- Build: esbuild ESM, browser, es2022, splitting, automatic JSX; Tailwind v4 against host tokens; CSS scoped `:where([data-bb-plugin-root][data-bb-plugin="<id>"] …)` (`build-plugin-app.ts:803-844`).
- **`globalThis.__bbPluginRuntime` slots** (exact set, `apps/app/src/lib/plugin-frontend.ts:220-292`): `react`, `reactDom`, `reactDomClient`, `jsxRuntime`, `jsxDevRuntime`, `pluginSdkApp` (implementation + retired-member stubs), `radixAlertDialog`, `radixContextMenu`, `radixDialog`, `radixDropdownMenu`, `radixHoverCard`, `radixMenubar`, `radixNavigationMenu`, `radixPopover`, `radixSelect`, `radixTooltip`, `sonner` (toasts routed to host toaster), `vaul`, `clsx`, `tailwindMerge`, `classVarianceAuthority`, `sharedUiIcon`, `voiceInputTextarea`, lazy `pierreDiffs`/`pierreDiffsReact`, lazy versioned `zod`, `loadRuntimeSlot`.
- Load: `GET /api/v1/plugins?enabled=true` entries carry `{jsUrl, cssUrl, jsBytes, hash, sdkMajor, sdkVersion, compatible, runtimeSlots, staticChunkUrls, lazyChunkUrls, lazyRuntimeSlots}`; assets at `/api/v1/plugin-app-assets/<hash16>/{app.js,app.css,chunks/*}`; `import()` with retries 500 ms / 2 s; default export must be branded `{__bbPluginApp:true, setup}`; registrations replace the plugin's previous set; boot after first paint + idle, concurrency 3, smallest first (`app-bundle.ts:41-53,538-560`; `plugin-frontend.ts:171-218,1144-1150`).
- `PluginSdkApp` hooks, functions and host components: full list in 01 §8.4 (stable `definePluginApp`, `useRpc`, `useRealtime`, `useRealtimeConnectionState`, `useSettings`, `useBbContext`, `useBbNavigate`, `useComposer(s)`, `useComposerView`, `useSdk`, `useEnvironmentProviders`, `useSidebarThread*`; about 60 `experimental_*`; host components `ThreadChat`, `Markdown`, `UrlLink`, `ThreadTitle` + about 35 `experimental_*` components).
- Builder: `app.slots.*`, `app.commands.register` (palette + default shortcut + `pluginPage` scope), `app.composer.customize` (scopes, actions, banners, plusMenu, sendMenu, richText effects, onDraftChange, popups), `app.composer.experimental_registerCommand`, `app.contentScripts.register` (mount ≤10 s, generation N+1 after N disposed), `app.experimental_icons.register`, `app.experimental_sidebarFooter.register` (`app-contract.ts:4406-5099`).
- **Slots** (`app-contract.ts:4669-4895`), additive: `homepageSection`, `settingsSection`, `experimental_appOverlay`, `internal_DO_NOT_USE_setupGuideSection`, `navPanel`, `experimental_tab`, `experimental_newThreadPanelAction`, `pendingInteraction`, `sidebarFooterAction`, `experimental_threadContextSegment`, `experimental_threadContextItem`, `experimental_threadContextCardRow/Section`, `experimental_threadRowMetadata`, `experimental_threadInfoRow/Section`, `experimental_threadHeaderRow`, `experimental_threadRail`, `experimental_threadAction`, `experimental_browserToolbarAction`, `messageAction`, `experimental_messageMetadata`, `experimental_providerIcon`, `experimental_timelineRenderer`, `experimental_environmentProviderInputs`, `experimental_machineProviderInputs`, `commandPaletteAction` (deprecated alias). Exclusive (pick pref key): `experimental_composer` (`composer.provider`), `experimental_threadList` (`sidebar.threadListProvider`), `experimental_sidebarNavigation` (`sidebar.navigationProvider`), `experimental_diffRenderer` (`diff.provider`), `experimental_sourceCodeRenderer` (`sourceCode.provider`), `experimental_threadHeaderTitle` (`threadHeader.titleProvider`), `experimental_threadRailOutline` (`threadRail.outlineProvider`), `fileOpener` (`fileOpener.byExtension`), `experimental_codeFenceRenderer` (`codeFence.byLanguage`), `messageDirective` (`messageDirective.byName`). Pick values `"<pluginId>/<registrationId>" | "__automatic__" | "__builtin__"`; Automatic = first user-installed plugin by id, then bb's own, then built-in; crashing composer/thread list falls back to bundled (01 §8.2).
- **Legacy aliases that must stay accepted:** `threadPanelAction` (86 community plugins), `experimental_threadHeaderAction` (84), `experimental_sidebarHeader` (3) (`packages/plugin-sdk/src/internal/plugin-app-registration-collector.ts:1013-1060`).
- Crash isolation per slot (error boundary; replacement slots fall back to built-in; additive slots show a crash chip or nothing). Bundles are CSP-compatible (no eval).
- Mobile renders the declarative `presentation` base only (no plugin JS) (`provider-plugin-api.md:27-28,488-490`).

## 8. T1 — Desktop shell contract (`window.bbDesktop`)

The whole page↔shell contract is `BbDesktopApi` (`packages/desktop-contract/src/info.ts:93-141`, `browser.ts:346-396`). A WKWebView shell must expose it at document start in the main frame, frozen; payloads validated with the same zod schemas. Required members (non-optional): `browser` (may be a no-op stub), `checkForUpdates`, `getInfo`, `installUpdate`, `onChange`, `openExternalUrl`, `setTheme`. Optional but needed for parity (02 §5.2, §11): `platform`, `version`, `macosTrafficLightInset/TopInset`, `getWindowState`/`onWindowStateChange`, `zoom`/`onZoomChange` (+ CSS `--bb-zoom`), `onAppCommand` (`AppCommandId`s from `packages/domain` `appCommandIdSchema`), `onOpenNewTab`, `onCloseWindowRequest`, `setSplitNavigationEnabled`, `openWindowFind`, `openApplicationUrl`, `openDataDirectory`, `openServerDaemonLogs`, `focusWindow`, `setAttentionThreads`, `writeClipboard`, `reloadWindow`, `getServerList`/`listServerChoices`/`onServerListChange`/`selectServer`/`addServer`/`signInToConnect`, `pairServer`, and the 32 `browser.*` channels (`desktop-browser-ipc.ts`).

Plugin-visible pieces that depend on the shell (T0 through the SDK): `experimental_desktopBrowsers` SDK area; browser toolbar `experimental_page.evaluate(expr, {world: "isolated"|"main"})` + `onMessage` (→ `WKContentWorld` named world / `.page`); `experimental_saveFile`; `experimental_openFileExternally` / `experimental_useCanOpenFileExternally`; server switcher hooks (`experimental_useServers`).

Agent-browser contract (T1): `desktop.browser.open_connection` returns a CDP `wsEndpoint` (loopback `ws://127.0.0.1:<rand>/cdp/<token>`, `desktop-browser-cdp.ts:740-800`); forwarded CDP domains Accessibility, Audits, CSS, DOM, DOMSnapshot, Emulation, Fetch, Input, Inspector, Log, Network, Page, Performance, Runtime (`:91-106`). The fork keeps this by backing leases with a Chromium-for-Testing sidecar.

Page-side assumptions to preserve: the UI is served from a stable **http loopback origin** (cookies, WS same-origin, relative `/api/v1`); app-surface header `desktop` when `bbDesktop` exists; the shell must **not** expose `window.bb.native` on macOS (that switches to mobile behavior, 02 §8).

## 9. T1 — Server HTTP / WS / CLI / SDK

| Surface | Contract | Ref |
|---|---|---|
| REST | everything under `/api/v1` (~247 route defs, ~203 used by the UI) with the `@bb/server-contract` zod schemas | `packages/server-contract/src/public-api.ts`, `api/*.ts` |
| Plugin routes | `GET /plugins`, `POST /plugins/install`, `GET /plugins/install-jobs[/:id]`, `POST /plugins/install-jobs/:id/cancel`, `DELETE /plugins/:id` (409 for builtins), `POST /plugins/:id/{enable,disable,update,token,cli}`, `POST /plugins/reload`, `GET|PUT /plugins/:id/settings`, `GET /plugins/:id/{logs,source}`, `GET /plugins/:id/assets/:file`, `GET /plugins/:id/assets/icons/:file`, `ALL /plugins/:id/http/*` (+WS), `POST /plugins/:id/rpc/:method`, `GET /plugins/rpc`, `GET /plugins/contributions`, `GET /plugins/mentions/search`, `GET|PUT /plugins/safe-mode`, `GET /plugins/updates`, `POST /plugins/updates/check`, `GET /plugins/update-jobs[/:id]`, `POST /plugins/cache/prune`, `/plugin-app-assets/<hash>/<file>` | `apps/server/src/routes/plugins.ts:504-1033` |
| Catalog routes | `GET /plugin-catalog`, `/plugin-catalog/search?q=`, `/plugin-catalog/icons/:mk/:id?h=`, `/plugin-catalog/install-plan`, `POST /plugin-catalog/install` (with `confirmedSource`), `GET/POST /marketplaces`, `POST /marketplaces/refresh`, `PATCH|DELETE /marketplaces/:name` | `apps/server/src/routes/plugin-catalog.ts:34-200` |
| Realtime WS `/ws` | client: `subscribe{targets[],timelineTags}`, `unsubscribe`, `ping` (25 s, 5 s pong timeout), `visibility`; targets `thread-detail`, `thread-timeline{threadId,segmentLimit,deferContent}`, `thread-list`, `project-detail/list`, `environment-detail/list`, `host-detail/list`, `plugin`, `plugin-read`, `system`; server: `pong`, `changed`, `thread-timeline` (full or **delta**), `thread-open`, `thread-pane-action`, `plugin-signal`; permessage-deflate | `packages/domain/src/change-kinds.ts:205-282`, `apps/app/src/lib/ws.ts:52-110` |
| Timeline payloads | `computeThreadTimelineDelta` row-diff shape; v3 opaque cursors; `deferContent`; 4 MiB pages | `packages/server-contract/src/thread-timeline-delta.ts:23-60`, `docs/timeline-pagination.md` |
| Terminal WS `/ws/terminals/:id` | `output{seq,dataBase64}`, `ack`, `input`, `resize`, `attached`, `exited`; HTTP fallbacks `/terminals/:id/{input,output,resize,close,restart}` | `apps/server/src/ws/terminal-protocol.ts` |
| Other | `/internal/ws` (daemon, §12), `/install.sh`, `/install.ps1`, `/install/version`, `/install/bb-app.tgz`, `/health`, `/mcp` on connect host / `/api/v1/plugins/bb--mcp/http/mcp` on loopback | 06 §4.4 |
| Auth | local token `Bearer bbl_<dataDir/local-access-token>` on loopback; DPoP device credentials (`POST /api/v1/access/token`); cookie sessions via `POST /api/v1/access/local-sessions`; pairing codes; WS tickets | `apps/cli/src/server-auth.ts:24-80`, `packages/server-contract/src/api/access.ts` |
| CLI | `bb` with the 21 core groups and every subcommand in 06 §4.3; unknown first word → plugin CLI proxy; `--json` envelope; exit codes | `apps/cli/src/command-groups.ts:27-156`, `bb-guide-json.md` |
| CLI docs | `bb guide` 14 chapters from `packages/templates/src/templates/bb-guide-*.md`; skill `plugins/bb-guide/skills/bb-cli` routes only (docs-sync rule) | `docs/cli-guide-and-skill.md:3-9` |
| Context env | `BB_PROJECT_ID`, `BB_THREAD_ID`, `BB_ENVIRONMENT_ID`, `BB_CLI` inside threads | `bb-guide-overview.md` |
| SDK | `@bb/sdk` / `import { BBSdk } from "bb-app"` areas | `packages/sdk/src/core.ts:53-71` |
| Launcher | `bb-app start|stop|host-daemon [join]|client ssh-target …|config …|env …`; flags `--data-dir --server-port --host-daemon-port --server-bind-host --no-in-app-updates --perf-diagnostics --bundled`; `~/.bb/{config,env,client}.json` formats | `packages/bb-app/src/launcher.ts:163-208` |

## 10. T1 — Marketplace and install

| Contract | Rule | Ref |
|---|---|---|
| Catalogs | `bb-official` (path, generated, never removable/disableable, installs from disk without confirm), `bb-community` (`https://getbb.app/marketplace/v2/marketplace.json`, `BB_MARKETPLACE_URL`, v1 fallback only for the default URL, not removable, can be disabled), user catalogs (`https:`, `git:<url>[@ref]`, `path:`) | 05 §1, `env-vars.ts:271-276,428-429` |
| Fork addition | Multiplex-only plugins in a **third** catalog (`multiplex-official`); never reuse reserved names; keep bb-official generated from our `plugins/` (byte-identical generator, test M31) | 05 §9.1 |
| Manifest v1 | strict everywhere | `marketplace-manifest.ts:228-261` |
| Manifest v2 | top-level `{schemaVersion:2, name, displayName, description?, categories?, collections?, plugins}`; unknown keys ignored except inside `source.npm`/`source.git` (strict); invalid semver range → entry dropped; `source.bundled` reserved; overview ≤4,000; screenshots ≤6; 16 categories | `marketplace-manifest.ts:263-272,403-567`, `plugin-marketplace-entry.ts:142-158` |
| Fetch | https only, port 443, no userinfo, no localhost/private/CGNAT/link-local/multicast (v4+v6), redirects refused; first byte 15 s, stall 30 s, ≤128 MiB; gzip/br/deflate; conditional GET (ETag/If-Modified-Since); 2 h refresh from oldest attempt; git catalogs: ls-remote, sparse shallow fetch, hooks disabled | `marketplace-http.ts:18-300`, `marketplace-source.ts:58-624` |
| Stats / report / reserved ids | `stats.json` from the v1 sibling (bb-community only); `report.json`; `reserved-plugin-ids.json` | 05 §1.2 |
| Install plan | two-phase: `install-plan` resolves git ref→commit, range→tag+commit, npm→version+integrity; install refuses if the re-resolved source differs ("source changed after confirmation") | `plugin-catalog-service.ts:878-1016` |
| Install pipeline | npm: `npm install --prefix <staging> --ignore-scripts --omit=optional --no-audit --no-fund --registry <r>`; frontend needs prebuilt `dist/app.js`+meta; git: delete `.npmrc`/`.yarnrc*`, `npm install --ignore-scripts --omit=dev --omit=optional`, then build app/server/host with the pinned toolchain; 5 min per command, process groups, cancellable; content-addressed immutable dirs | `managed-plugin-artifacts.ts:130-627`, `git-plugin-dependencies.ts:27-42`, `install-sources.ts:417-812` |
| **Do not "improve"** | Keep `--ignore-scripts --omit=optional`: native/platform deps get no binary on bb, and must behave the same on Multiplex (05 §6.4, E3 cohort) | — |
| Update | every 6 h + manual; only candidates satisfying `engines.bb` and `engines.bbPluginSdk`; catalog range respected; moved tag refused; activation failure rolls back to snapshot | `plugin-updates.ts:63,304-351`, `update-resolver.ts:281-679` |
| Uninstall | builtins 409; delete settings, secrets, files, schedules; remove managed dir; GC artifacts; resync CLI skill; `data.db` survives | `plugin-service.ts:1878-1925` |
| Trust UI text | CLI summary + "Plugins are full-trust code running inside the BB server…" + `--yes` for non-TTY; app dialog "Listed by X. BB does not review its plugins." (rebrand wording, keep behavior) | `apps/cli/src/commands/plugin.ts:830-846,1316-1324`, `AddPluginDialog.tsx:203-256` |
| Publish check | `bb plugin publish --check` 27 `PublishCheckCode`s, same vocabulary as the crawler, never pushes | `apps/cli/src/plugin-publish/check.ts:40-682` |
| Author tooling URLs | `https://getbb.app/schemas/{marketplace,marketplace-v2,plugins}.schema.json`; component registry `raw.githubusercontent.com/get-bb/bb/<ref>/packages/plugin-registry/r/{name}.json`; `reserved-plugin-ids.json` | `packages/templates/src/plugin-scaffold.ts:769-770` |

## 11. T1 — Built-in plugin ids and core-consumed contracts

Bundled plugin ids are reserved and some are consumed by core. The fork must ship them (or same-id replacements with identical contracts):

`account-pool, agent-annotations, ask-user-question, automations, bb-account, bb-ai, bb-guide, browser-automation, bb--composer, concurrency-limit, connect, custom-instructions, simple-notes (docs), drafts, environment-git-worktree, environment-modal-sandbox, environment-personal-workspace, environment-project-checkout, bb--git, bb--github-pr-status, bb--github-star, github, inline-vis, keep-awake, bb--mcp, memory, monaco-editor, navigation, pdf-preview, plugin-api-docs, plugin-api-tester, bb--prompt-library, provider-acp, provider-claude-code, provider-codex, provider-pi, provider-retry, bb--provider-usage, push-notifications, scheduled-send, secrets, bb--server-switcher, side-chat, bb--storage-retention, bb--tailscale, tasks, theme-preview, thread-list, workflows` (package names in `plugins/*/package.json`; registry `builtin-registry.ts:36-297`; reserved list `get-bb/marketplace/main/reserved-plugin-ids.json`).

Core-consumed contracts (T0 even though "inside" plugins):
- `bb--git` RPC contract: `plugins/git/rpc-contract.ts`, `plugins/git/contract.ts` (git reads moved here, `packages/plugin-build/src/retired-sdk-members.ts:1-40`).
- `bb--github-pr-status` read contract: `plugins/github-pr-status/{contract,read-contract}.ts` (imported by the app, `apps/app/src/lib/retired-sidebar-pull-request.ts:6-8`).
- `bb--composer` as the default composer provider (`apps/app/src/lib/plugin-surface-providers.ts:17`).
- Worktree environment contract `plugins/environment-git-worktree/contract.ts`.
- `bb-account.v1.fetch` RPC with path allowlist: `/api/ai/*` any plugin, `/api/connect/*` only `connect`, `/api/mcp/*` only `bb--mcp` (`plugins/bb-account/src/fetch-path.ts:4-60`).
- Connect gate headers `x-bb-gate-*` honored only with the in-process `x-bb-tunnel-marker` (`apps/server/src/request-access.ts:126-134,278-295`); access kinds `owner via connect`, `machine via connect`, `oauth` (`request-context.ts:72-97`).
- Forkability guarantee for listed built-ins (`docs/forkable-plugins.md`; `pnpm check:plugin-forks`).

## 12. T1 (conditional) — Host-daemon protocol

`@bb/host-daemon-contract` (exact-match 288): enroll/session HTTP (`/internal/hosts/enroll`, `/enroll-key`, `/internal/session/open`), reliable WS `/internal/ws` (frames `{seq, ack, message}`; ack after 64 msgs / 32 KiB; ≤16 MiB resume buffer; close 4409 on rejected resume; binary = 4-byte header length + JSON header + attachment), 60 RPC commands (`commands.ts:2234`), event POSTs `/internal/session/events` (≤500 per POST, 50 ms), `/tool-call`, `/interactive-request{,/interrupt,/withdraw}`, local API `/health /status /workspace-open-targets /open-in-target` on 38887 (03 §2).
- **If** Multiplex must interoperate with stock bb machines or servers (00 Q4), this is T1 and the Rust daemon must track every protocol bump.
- **If not**, it is T3: we may collapse server↔local-daemon into an in-process channel and change framing, but we must keep the remote-machine path for Multiplex's own daemons (installer `/install/bb-app.tgz` serves our artifact).
- In both cases the **local API on 38887** (called directly by the page, `apps/app/src/lib/api-host-daemon.ts:19-80`) stays T1.

## 13. T1 — Database

- `bb.db` schema (52 tables, 173 drizzle migrations + TS steps in `packages/db/src/migrate.ts`) stays **byte-identical**: server move/export/import, thread export (`.jsonl.zst`), the CLI, plugin KV (`plugin_kv`), schedules (`plugin_schedules`), settings, catalogs and plugin snapshots all depend on it (03 §3, §12).
- Free (T3): the driver and threading model, caches, pragmas (256 MiB cache / 1 GiB mmap are tunable), prepared-statement strategy, and moving FTS upserts/pruning off the main thread, as long as the same rows exist after each transaction commits from the API's point of view.
- Plugin DBs `<dataDir>/plugins/<id>/data.db` must stay openable by better-sqlite3 in the plugin's process (T0).

## 14. T1 — Cloud surfaces bb clients call

| Surface | Contract | Fork action |
|---|---|---|
| Telemetry | `POST /api/telemetry/v1/batch`, wire v1 (`v`, `install_id` 32 hex, `common` ≤50 props, ≤500 events, names `^[a-z][a-z0-9_]{0,63}$`, ≤512 KiB; 204/400/404/405/413/429/503); client cadence 60 s, outbox 1,000 | change default URL `packages/config/src/env-vars.ts:424-425`; deploy handler on `multiplex-api`; keep opt-out (`BB_TELEMETRY=false`, Settings toggle) |
| Account | `/api/account/{me,link/start,link/poll}` (device-code: `bbdev_…`, 10 min, interval 2 s) | serve the same shapes from `multiplex-api` |
| Connect | `/api/connect/{redeem,redeem-machine,machine-code,machine-code-lookup,revoke-machine,servers,disconnect,desktop-session,machine-label}`; host naming `<handle>`, `<label>`, `<label>--<port>`; tunnel `wss://<label>.<gate>/__tunnel?v=1` with 8 binary frame types (`[u8 type][u32 BE streamId][payload]`), heartbeats `bbt:hb`/`bbt:hb-ack` 20 s, 1 MiB chunks | port gate + `TunnelDO` to our Worker (D1); patch base-URL allowlists `plugins/bb-account/src/base-url.ts:1-54`, `packages/connect-client/src/base-url.ts:1-38` |
| MCP OAuth | `/api/mcp/{grants,grants/revoke}`, `/oauth/{authorize,token,revoke}`, `/.well-known/oauth-authorization-server`, `/mcp` on the handle host | port `apps/web/src/server/oauth.ts`, `apps/connect/src/mcp-gate.ts` |
| AI gateway | `/api/ai/v1/{complete,transcribe,usage}` with server credential | re-implement on `multiplex-api` |
| Marketplace | `https://getbb.app/marketplace/v2/marketplace.json`, v1, `stats.json`, `report.json` | **unchanged** (use bb's marketplace) |
| Push | Expo relay `https://exp.host/--/api/v2/push/send` (configurable, `plugins/push-notifications/contract.ts:8`) | our Expo project or APNs from the Worker |
| Updates | npm `bb-app` version check (`app-version.ts:8`), desktop feed (`desktop-update-provider.ts:29`) | point at our package and feed |

## 15. T2 — Behavior to preserve exactly (selected)

- Plugin boot ordering (priority plugins for the route first, smallest first, concurrency 3) and content-script generations.
- Exclusive-slot Automatic rule and fallback to bundled composer/thread list on crash.
- Install refusals and messages (05 §8.2 I04–I29), marketplace rejections (M03–M28).
- Message-dispatch hook semantics (fail-closed, 10 s, global lock) — concurrency-limit and 49 community plugins depend on it.
- Render invariants (zero re-renders for idle/typing/streaming cases, `docs/render-invariants.md`) — keep the suite green in WKWebView.

## 16. Allowed extensions (additive, capability-gated)

The fork may add, never remove or change:
- **New host commands / RPCs** (content search, checkpoints, spotlight, ports, localhost detection) exposed **through first-party plugins' own RPC contracts** (`mx-*`), not by changing bb core contracts. Where a core hook is unavoidable (e.g. "wait for the start checkpoint before a mutating tool" needs bridge cooperation), add it as a new `experimental_` member and upstream it to bb.
- New SDK members only under an `experimental_mx_` prefix in a separate package (`@multiplex/plugin-sdk-ext`), so bb-authored plugins never see a different `@get-bb/plugin-sdk`.
- New `bbDesktop` members (optional by design).
- New catalogs (`multiplex-official`), new telemetry events (allow-listed, same wire).
- Extra performance headers (e.g. `Link: rel=modulepreload`) and caching.

## 17. What we are free to replace (T3) for performance

| bb internal | Seam that must hold | Replacement | Notes |
|---|---|---|---|
| Electron main + renderer | §8 `window.bbDesktop`, http loopback origin | Swift/AppKit + WKWebView | `requestIdleCallback`, `Notification`, drag-region, find, file input, downloads, `confirm`, mic delegates (02 §11) |
| Electron-as-Node runtime | Node ≥22.19 semantics for server + plugins | bundled Node 22; Bun only after D3 gates | `registerHooks`, better-sqlite3, fork IPC (03 §11) |
| `bb-app` launcher (desktop path) | `bb-app` CLI + file formats stay for `npx` users | shell supervisor | PID file, stale runtime reaping, quit-status |
| `@bb/db` driver (single sync connection on main loop) | schema; transaction visibility; plugin DBs via better-sqlite3 | napi-rs over rusqlite: writer thread + reader pool (mx-store design) | Start with `appendDaemonEventsInTransaction`, timeline window select, pruning |
| Timeline rebuild + JSON row diff | `thread-timeline` WS messages and REST pages identical | incremental fold in Rust (mx-store `ItemsBuilder` pattern) | Oracle: `test:timeline-history`, `computeThreadTimelineDelta` |
| Event ingest path (assembler → sink → HTTP → server) | bridge protocol (§6) and stored event rows | fewer hops on the local machine (in-process channel), same rows | Remote daemons keep HTTP/WS |
| `node-pty` + `TerminalManager` chunk scrollback | terminal WS messages, ack/flow control, 30 min exit retention | mx-pty behind `TerminalPtyAdapter` (`terminal-manager.ts:55-87`) | configurable shell; answer DA queries; vt100 snapshot replay; local path without base64 double hop |
| `@parcel/watcher` child + `git check-ignore` | `HostWatcher` (`host-watcher-types.ts:83-90`), `experimental_watch` semantics and limits | `notify` + `ignore` crate in-process | 75/500 ms debounce, rescan/overflow semantics; `git check-ignore` stays (it never reports a directory holding tracked files, which the watcher relies on; the Rust matcher cannot see the index) |
| Git CLI fan-out in the `bb--git` host entry and `@bb/host-workspace` | `bb--git` RPC contract outputs; `experimental_runVcsProcess` for third parties | mx-git + gix for ref/rev/status reads; status cache | keep admission priorities |
| Worktree plugin host | worktree contract, warm pool behavior, branch safety, setup/teardown policy | mx-git worktree/copy | same paths under host-data |
| File list + `@bb/fuzzy-match` | `host.list_files` / `list_paths` shapes, scores and `positions` | mxd file index + nucleo | — |
| `lsof` cwd discovery | `experimental_killProcessesWithCwdUnder` behavior | libproc `proc_pidinfo` | big macOS win; reached through `setProcessCwdLister` / `Symbol.for("multiplex.processCwdLister")`, so the SDK gains no dependency |
| Host daemon process (TS) | §12 (conditional), §5 host entry, §6 bridges | Rust daemon (mxd lineage) spawning Node for bridges and plugin workers | speak worker IPC or replace the worker shim |
| Static asset serving | content-addressed URLs, brotli, inline app-shell JSON in `index.html` | serve from Rust/shell, precompiled | `server.ts:245-390,1119-1124` |
| Plugin bundle build (esbuild in server) | identical artifacts and meta stamps | cached/parallel builds, prebuilt official plugins | digests must match |
| npm installer | identical results (no scripts, no optionals, same resolution) | Bun installer only if I08–I12 pass | 05 §9.2 |
| Process priorities, OOM scores | same policy | Rust `setpriority` | — |
| Caches (decode 100k events, timeline 64+32 MiB) | none visible | right-size for desktop | measure in 12 |

## 18. How compatibility is tracked

1. **Pin** the SDK and bb version per Multiplex release; record both in About.
2. **Per upstream release:** diff the published `@get-bb/plugin-sdk` type bundle (`bundled-types/*.d.ts`, a build output named in `packages/plugin-sdk/package.json:19-32`, present in the npm tarball, not in the checkout), `docs/api_to_audit.md`, `runtime-shims.mjs`, `HOST_DAEMON_PROTOCOL_VERSION`, `PROVIDER_BRIDGE_PROTOCOL_VERSION`, `public-api.ts`, `packages/db/drizzle/`. Any change → update the fork or justify.
3. **Run the 05 §8 suite:** M01–M32, I01–I29, P01–P09, A01–A26; corpus E0 (every PR), E1 top-50 (every PR), E2 all ~834 (nightly, bar = no new failures vs bb at the same SDK), E3 cohorts (on host-layer changes), E4 topic-only repos.
4. **Registration snapshot diff** (`GET /api/v1/plugins`, `/plugins/contributions`, collected app registrations) must be empty apart from timing fields.
5. **Render smoke in WKWebView** for every slot registration; screenshot-diff a sample against bb Electron.
6. **Provider conformance:** `@get-bb/plugin-sdk/provider-bridge/testing` and `tests/scripted-echo-provider/provider-bridge.conformance.test.ts` against the fork's runtime.
