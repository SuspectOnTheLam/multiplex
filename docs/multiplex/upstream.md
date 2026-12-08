# Tracking upstream bb

Multiplex is a fork of bb (`https://github.com/get-bb/bb`, MIT). The fork keeps bb's code layout and
changes as few upstream files as it can, so `upstream/main` merges stay small. This page is the
procedure for a merge, the list of upstream files we patch (the patch queue), where conflicts land,
and how to re-run the compatibility checks.

Fork point: bb `41ff00070` (2026-12-03). Last upstream merge: bb `2073deb79d` (2026-12-04, 72 commits,
merged 2026-12-05 on `merge/upstream-20261205`). Work happens on `main` (before publication: branch
`fork`). Since `fork` is archived, read `fork` as `main` in the commands below, and take the merge base
with `git merge-base main upstream/main`.

## Remotes

```
origin    https://github.com/SuspectOnTheLam/multiplex.git          (public; branch main)
upstream  https://github.com/get-bb/bb.git
```

The public `main` is bb's history up to the fork base `41ff00070` plus Multiplex's commits on top. The
pre-publication history (branch `fork`, and the native-era app on `snapshot/m2-m4-native`) stays in the
maintainers' private archive repository.

## CI on GitHub-hosted runners

bb's CI runs on paid Blacksmith runners and includes jobs that deploy or publish bb's own services. In
Multiplex:

- `ci.yml`, `build-desktop.yml`, `version-lockstep.yml` and `query-plan-audit.yml` use GitHub-hosted
  runners (`ubuntu-24.04`, `ubuntu-22.04`, `windows-2025`, `macos-15`): a public repository runs them
  for free. After a merge, re-apply the runner swap to any `blacksmith-*` label upstream adds:
  `sed -i '' -E -e 's/blacksmith-[0-9]+vcpu-ubuntu-2404/ubuntu-24.04/g' -e 's/blacksmith-[0-9]+vcpu-ubuntu-2204/ubuntu-22.04/g' -e 's/blacksmith-[0-9]+vcpu-windows-2025/windows-2025/g' -e 's/blacksmith-[0-9]+vcpu-macos-15/macos-15/g' .github/workflows/{ci,build-desktop,version-lockstep,query-plan-audit}.yml`.
- Sized for four-vCPU runners: Windows app shards use `VITEST_MAX_WORKERS=4`, `scripts/ci-test-shards.json`
  runs plugins-2 and packages-other at concurrency 2 (bb's sizing before #6981), the Windows dependency
  image save may take 10 minutes, the plugin SDK npm version guard runs only in `get-bb/bb`, and two slow
  tests have longer timeouts (`plugins/git/vitest.config.ts` 30 s, the bb-guide SDK typecheck example 30 s).
- Slow-runner adjustments from the 2026-12-05 merge (PR #2; that run also missed the Windows dependency
  image, so dependencies sat on C: instead of the dev drive and the Windows plugins-2 shard took 7m18s
  against 5m on `main`):
  - `plugins/bb-harness/src/pictures.test.ts`: the "preparing a picture for a model" tests encode
    multi-megapixel pictures in JavaScript (2-6 s each on ubuntu-24.04) and get 30 s.
  - `plugins/git/host/workspace-status-cache.test.ts` "keeps renamed files compact when comparing squash
    patches": the squash check has a fixed 1 s budget per refresh (`SQUASH_MERGE_TIMEOUT_MS`, no knob)
    and work is cached only per finished git step. When one step (diffing the two 600,000-line files)
    takes over 1 s on a loaded Windows runner, every refresh aborts at the same step and the test sees
    `squashMergeCheckComplete: false` (reproduced on macOS by setting the budget to 40 ms). The test
    checks the patch byte budget, so it holds `setTimeout` with fake timers while reading, as
    upstream's "cancels an over-budget squash command" test does; that test still covers the time
    budget. Not the fork: `plugins/git` and its dependencies are identical to `main`, and the Windows
    test jobs do not build `@multiplex/native`, so `withNativeGitReads` falls back to bb's `runGit`.
  - `packages/bb-app/scripts/smoke-boot.mjs`: the data-dir cleanup waits like `smoke-tarball.mjs`
    (`rm` with `maxRetries: 20`, `retryDelay: 250`, about 50 s) instead of a flat 5 s. Provider
    maintenance bridges run probes and provider CLIs in `<data dir>/provider-maintenance-workspace`;
    one started after `taskkill /T`'s snapshot of the tree (or, on macOS, a provider CLI in its own
    process group) outlives the forced stop until it exits by itself, and Windows refuses to remove a
    directory that is a process's working directory (`EBUSY`).
- The `Provider Model Listing` job runs only when the repository variable `MX_PROVIDER_PROBE` is `true`
  (it needs a `CLAUDE_CODE_OAUTH_TOKEN` secret).
- bb's operations workflows stay in the tree unchanged (bb's own tests read some of them) but are
  disabled in the repository settings with `gh workflow disable`: `deploy-*`, `publish-bb-app`,
  `marketplace-v2-live`, `telemetry-db-health`, `ci-health`, `ci-cache-maintenance`, `mobile-*`,
  `approve-contributor`, `pr-gate`, `close-stale-prs`, and `bb-box` (arrived with the 2026-12-05
  merge: bb box checks on Blacksmith runners plus a job that publishes the `bb-box-main` pre-release;
  disable it once that merge is on `main`). A
  workflow upstream adds later is enabled by default: check it after each merge and disable it if it
  deploys or publishes bb.
- `native.yml` (the add-on for five targets) and `native-fallback.yml` (the add-on's dependents with and
  without it on Linux and Windows) are Multiplex's own.

## Merging upstream/main

Merge, never rebase: `main` is pushed and shared.

```sh
export PATH="$HOME/.cache/multiplex/bin:/opt/homebrew/opt/rustup/bin:$PATH"
export TURBO_TELEMETRY_DISABLED=1 BB_TELEMETRY=false
git fetch upstream
git switch main
git switch -c merge/upstream-$(date +%Y%m%d)
git merge --no-ff upstream/main          # resolve conflicts (see hot spots below)
pnpm install                             # the lockfile usually changes
pnpm build && pnpm typecheck && pnpm lint
pnpm exec turbo run test --continue      # see "Known flaky tests" before chasing a failure
(cd cloud && npm run check)              # only if cloud/ or the wire formats changed
```

Then run the compatibility checks below, open a PR into `main`, and merge it once green.

Rules while resolving:

- Upstream wins for anything that is not product naming, the import-from-bb feature, the telemetry and
  account endpoints, or the bb-ai bring-your-own-key change. Re-apply our change on top of their new code
  instead of keeping our old copy of the file.
- New user-visible "bb" strings that upstream adds should be swept before the merge PR lands (see
  "Branding sweep" below); a few leftovers do not block a merge. Never rename plugin ids, RPC names, routes, `window.bbDesktop`, BB_* env vars, the
  `bb` key in plugin `package.json`, or `@get-bb/plugin-sdk` (see `compat-contract.md`).
- bb's repo forbids code comments (`bb(no-comments)` lint rule in most packages). Put explanations here
  or in a doc, not in source.

## The brand module (one source of truth)

`packages/domain/src/brand.ts`. It has no imports, so Node, the browser bundle and Electron can all load
it. Import it as `import { BRAND } from "@bb/config/brand"` (a one-line re-export in
`packages/config/src/brand.ts`, used by apps and most packages) or as `"@bb/domain/brand"` from packages
that sit below `@bb/config` in the dependency graph and so cannot depend on it: `@bb/domain` itself,
`agent-runtime`, `client-core`, `provider-bridge-protocol`, `provider-bridge-acp`, `desktop-contract`,
`host-daemon-contract`. The source lives in `@bb/domain` because `@bb/config` depends on `@bb/domain`;
the other way round would be a package cycle. It holds the product name, CLI name and `bb` alias, app
id `build.multiplex.desktop`, URL scheme `multiplex`, data dirs (`~/.multiplex`, dev `~/.multiplex-dev`),
default ports 38986/38987, the API base `https://api.multiplex.build`, the telemetry URL, the desktop
update feed base (`/api/desktop/v1`, same `…/releases/download/<tag>/` shape as bb's GitHub feed), site,
docs and repository URLs, and bb's own values under `BRAND.upstream` (for import and attribution).

It also holds `npmPackageName` (`multiplex-app`, not yet published). User-facing `npx …` hints and the
server's npm update check (`apps/server/src/services/system/app-version.ts`) use it, so a Multiplex install
never offers to "update" to stock bb's `bb-app` from npm; until the package is published the check finds
nothing and no npm update is offered.

Prefer changing a value here over editing call sites. When a call site must change, replace the literal
with a `BRAND.*` reference and nothing else.

### Branding sweep

User-visible strings name the product through `BRAND.productName` (prose: "the Multiplex server") or
`BRAND.cliName` (commands: "run `multiplex thread list`"). Desktop main-process code uses
`DESKTOP_BRAND` from `apps/desktop/src/desktop-brand.ts`, which derives from `BRAND`. `@bb/sdk`
(`packages/sdk/src/response.ts`, `areas/plugins.ts`) uses `BRAND` for its connection, timeout and
install/update errors, which the CLI prints.

Bundled plugins cannot import `@bb/config`, so they use the literal words "Multiplex" / `multiplex`:
- `plugins/connect`, `plugins/bb-account` and `plugins/bb-ai`: display names (`bb.name`) "Multiplex
  connect" and "Multiplex account" (ids unchanged).
- Every bundled plugin's `bb.description` (and the matching top-level `description`) that named the
  product, and `bb-guide`'s display name "Multiplex guide". `plugins/plugin-api-docs/src/{first-party-plugins.json,surfaces.ts}`
  mirror the names.
- UI copy that plugins render in Settings and on their pages: setting labels and descriptions, empty
  states, status and error messages, notifications (`bb-guide`, `storage-retention`, `tailscale`,
  `push-notifications`, `keep-awake`, `github`, `github-star`, `tasks`, `provider-*`, `custom-instructions`,
  `account-pool`, `memory`, `mcp`, `git`, `github-pr-status`, `environment-git-worktree`, `theme-preview`,
  `thread-list`, `composer`, `automations`, `docs`).

What deliberately still says bb:
- Anything that names stock bb: the import-from-bb feature, `BRAND.upstream`, "BB Official" (the publisher
  of bb's first-party plugins), the bb-official / bb-community marketplaces, getbb.app catalog and schema
  URLs, the bb mobile apps (Multiplex has none; the Mobile settings say "the bb mobile beta (it works with
  Multiplex)").
- Identifiers and formats: plugin ids, `bb.*` manifest keys, `@get-bb/plugin-sdk`, `BB_*` env vars,
  `bb.db`, `.bb/` project folders (`.bb/skills`, `.bb/plugins.json`), the `bb-app` package/bin, service
  and launch-agent names written by `install-machine.sh`, `~/.bb-machines`, and code strings such as the
  `(async (bb) => …)` browser-evaluation wrapper.
- Agent-facing plugin skills and references under `plugins/*/skills` keep `bb …` commands: agents get both
  `bb` and `multiplex` on PATH (`apps/cli/bin/{bb,multiplex}` in dev; `host-daemon/dist/{bb,multiplex}` in
  packaged builds, written by `apps/host-daemon/scripts/build-bundles.mjs`).
- Plugin CLI help built by `@get-bb/plugin-sdk` (`cli-spec.ts`: "bb connect status — …"); the SDK is
  compat-protected. Plugin-authored CLI usage lines and hints that name a `bb <command>` (for example
  `plugins/tasks/cli`, `plugins/docs` "run bb docs pull", `plugins/secrets`, `plugins/workflows`) stay too:
  agents run them, and `bb` is on every agent PATH.
- Agent-facing prompts and markers: the `bb-guide` introduction, MCP tool instructions
  (`plugins/mcp/src/mcp-handler.ts`), workflow worker prompts and the `[BB workflow …]` headers, the
  `[bb automation due:…]` marker (the app parses it), and `@bb/sdk` hints such as "Inspect it with 'bb
  thread show …'".
- Protocol values: `originator: "bb"` and Codex `clientInfo`, the MCP server name and OAuth scope,
  Tailscale `owner: "bb"`, Claude skill-plugin author `bb`, the desktop CDP browser target title.
- Agent-facing prompt templates in `packages/templates/src/templates/*.md` (the `bb-guide-*` chapters
  behind `bb guide`, `[bb system]` / `[bb message from thread:…]` system messages, commit and title
  prompts) and the ACP bridge's skill prompt (`packages/provider-bridge-acp/src/session-params.ts`,
  "Use the bb skill …" in `bridge.ts`).
- The plugin platform that Multiplex shares with bb: the plugin scaffold that `plugin new` writes
  (`packages/templates/src/plugin-scaffold.ts`: README, comments, `engines.bb`, `bb plugin build` /
  `bb plugin publish` steps, the `bb-plugin` topic), `packages/plugin-build` toolchain messages ("loaded
  by the BB app", "bb SDK typings") and `@get-bb/plugin-sdk`. Generated plugins install in both apps
  and are published to bb's marketplaces.
- Persisted or matched values: `RESTART_RESUME_RETRY_REASON = "bb restarted"` (stored on queued rows and
  matched by the app), code-theme ids `bb:nord:light` / `bb:dracula:light`, skill scopes `bb-user` /
  `bb-project` / `bb-builtin` (and the contract errors that name them), `bb-server-archive` (archive
  format id), IPC channels (`bb-app-update/*`, `bb-desktop-update/*`, `bb-desktop-runtime/ready`), CSS
  class names and DOM ids (`bb-sidebar-*`, `bb-access`, `bb-plugin-list`), temp-dir and lock-file
  prefixes, worker bundle and log-tag names (`bb-provider-bridge`, `bb connect thread load`), the
  `bb-app` package and the `bb-app` launcher named in env-var descriptions, `bb` in the blocked
  application-link schemes (next to `multiplex`).
- The provider thread-name tag is now `[Multiplex] `; `fromProviderExternalThreadName` also strips
  stock bb's `[bb] ` so threads imported from bb read back cleanly.
- "the bb plugin API" (`plugin-api-docs`, `plugin-api-tester` descriptions) names bb's plugin SDK, and the
  `github-star` card stars bb's repository, so it says "Multiplex is built on bb. A star on GitHub helps bb
  grow."
- Generated plugin-command skill text (`apps/server/src/services/plugins/plugin-commands-skill.ts`)
  matches plugins' `usage` strings, which start with `bb `.

To find new leftovers after a merge:

```sh
grep -rnP '(?<![\w@./\-$~])(bb|BB)(?![\w/]|\.\w)' apps/{cli,server,app,desktop,host-daemon}/src packages/*/src \
  --include='*.ts' --include='*.tsx' | grep -v -e test -e stories -e import-bb -e 'BRAND\.'
grep -rnP '(?<![\w@./\-$~`])(bb|BB)(?![\w\-/:]|\.\w)' plugins --include='*.ts' --include='*.tsx' \
  --exclude-dir=node_modules --exclude-dir=skills | grep -v -e '\.test\.' -e __tests__ -e '/cli'
for f in plugins/*/package.json; do node -e 'const b=require("./"+process.argv[1]).bb??{};
  for (const v of [b.name,b.description]) if (/(^|[^\w@.\/\-])(bb|BB)\b/.test(v??"")) console.log(process.argv[1], v)' $f; done
```

Expect only the categories listed above in the output. `packages/*/src` includes every shared package
(`domain`, `config`, `server-archive`, `agent-runtime`, `client-core`, `templates`, the provider bridges,
the contracts, `db`, `sdk`, `bb-app`, …). To see only string literals and skip comments and imports,
append this to the first command:

```sh
  | grep -vP '^\S+:\d+:\s*(\*|//|/\*|import|\} from)' | grep -P "[\"'\`][^\"'\`]*\b(bb|BB)\b"
```

One deliberate duplicate: `apps/desktop/scripts/desktop-release-channel.mjs` is plain Node run by
electron-builder and cannot import the TypeScript module, so it repeats the app id, product name,
executable name and feed URL. `apps/desktop/test/desktop-brand.test.ts` fails if they drift.

## Patch queue (upstream files we modify)

Generate the exact list at any time with:

```sh
git diff --stat $(git merge-base fork upstream/main) fork -- . ':!docs/multiplex' ':!native' ':!cloud' ':!site' ':!bench'
```

Grouped by purpose (wave F1):

**1. Branding constants and defaults**
- `packages/domain/src/brand.ts` (new, the source), `packages/domain/package.json` (`./brand` export),
  `packages/config/src/brand.ts` (new, re-export), `packages/config/package.json` (`./brand` export),
  `packages/config/src/runtime.ts` (data dir, dev root, ports; dev port mapping avoids bb's 38886/38887),
  `packages/config/src/env-vars.ts` (default telemetry URL), `packages/config/src/cli-command.ts`
  (CLI name and alias; `CLI_LAUNCHER_MARKER` kept byte-identical because `install-machine.sh` matches it).
- `packages/connect-client/src/base-url.ts` + `package.json` (default connect base from the brand),
  `plugins/bb-account/src/base-url.ts`.

**2. CLI `multiplex` and the `bb` alias**
- `apps/cli/package.json` (bin `multiplex`; `bin/bb` stays because the host daemon puts it on agent
  PATHs), `apps/cli/bin/multiplex` (new), `apps/cli/src/index.ts` (program name, usage, quick start),
  `apps/cli/src/commands/settings.ts`, `apps/cli/src/command-groups.ts` (`MULTIPLEX_COMMAND_GROUPS`, kept
  apart from bb's core list), `apps/cli/src/command-resolution.ts`, `apps/cli/src/client.ts`
  (`createCliApiClient`).
- `packages/bb-app/package.json` (bin `multiplex`), `packages/bb-app/src/cli-launcher.ts`,
  `packages/bb-app/src/launcher.ts` (launcher path `<dataDir>/bin/multiplex`, help text, startup banner).
- `apps/server/src/services/system/cli-command.ts` (installs `multiplex`; adds a `bb` alias only when no
  `bb` is on PATH; removes only aliases that point at a launcher named `multiplex`).

**3. Import from bb**
- New: `apps/server/src/services/multiplex/import-bb.ts`, `apps/server/src/routes/multiplex.ts`,
  `packages/server-contract/src/api/multiplex.ts`, `apps/cli/src/commands/import-bb.ts`,
  `apps/app/src/components/import-bb/*`.
- Hooks into upstream: `apps/server/src/server.ts` (route registration), `apps/server/src/start-server.ts`
  (`applyStagedBbImportAtBoot` before the DB opens), `packages/server-contract/src/public-api.ts`,
  `api-types.ts`, `api/system.ts` (optional `aliasPath`), `apps/app/src/components/onboarding/OnboardingFlow.tsx`
  (first-run offer), `apps/app/src/views/SettingsView.tsx`.

**4. Telemetry, account and connect endpoints**
- `packages/config/src/env-vars.ts` (telemetry), the connect/account base URL files above, and the
  getbb.app → multiplex.build wording in `plugins/bb-account/*` and `plugins/connect/*` (README,
  PLUGIN_OVERVIEW, package.json descriptions, UI copy). Plugin ids, RPC names and `bb.name` stay.

**5. AI: bring your own key**
- `plugins/bb-ai/src/server.ts` (rewritten), `plugins/bb-ai/src/providers.ts` (new),
  `account-contract.ts` and `format.ts` (deleted), the plugin's README/overview/skill, and its display
  name in `plugins/plugin-api-docs/src/first-party-plugins.json` and `surfaces.ts`. The plugin id `bb-ai`,
  its RPC contract and the `aiServices` registration are unchanged.

**6. Marketplace**
- `apps/server/src/services/plugin-catalog/multiplex-marketplace.ts` (new, `multiplex-official` catalog at
  `https://api.multiplex.build/marketplace/v2/multiplex-official.json`),
  `plugin-catalog-service.ts` (seeds it next to bb-official/bb-community, which are untouched).

**7. Desktop identity**
- `apps/desktop/src/desktop-brand.ts` (new, derives from `BRAND`), `electron-builder.config.json` (app id,
  product name, feed URL, Info.plist usage strings, `multiplex` URL scheme, Linux executable),
  `scripts/desktop-release-channel.{mjs,d.mts}`, `src/desktop-update-provider.ts`, `src/main.ts` (data
  dir via `resolveProdDataDir`, URL scheme, window/dialog titles) and product wording in about twenty
  other `apps/desktop/src/*.ts` files. Icons: `apps/desktop/assets/icon*.{png,icns}`.
  The packaged user-data folder is `Multiplex Desktop`, so it never collides with
  `~/Library/Application Support/Multiplex` (the retired native app) or bb's.

**8. Web app wording and icons**
- About 90 files under `apps/app/src` (settings, onboarding, sidebar, plugin management, updates,
  machines, access) swap the product name for `BRAND.productName`; `apps/app/index.html`,
  `apps/app/public/*.webmanifest` and the PWA/favicon PNGs; `apps/app/src/components/ui/product-logo.tsx`
  (new) with `assets/multiplex-logo.svg`.

**8b. Branding sweep (second F1 pass)**
- User-visible strings in about 150 files under `apps/cli/src`, `apps/server/src`, `apps/app/src`,
  `apps/desktop/src`, `apps/host-daemon/src` and `packages/bb-app/src` now use `BRAND.productName` /
  `BRAND.cliName` (CLI help and hints, server errors, the "automated commit" fallback message, update and
  server-move messages). `docs/configuration.md` has a Multiplex note on top and Multiplex paths, ports
  and command names.
- `apps/server/src/assets/install-machine{.sh,-windows.mjs}`: product wording in messages; the daemon
  port check also refuses 38986/38987. File names, the npm package and service labels are unchanged.
- `apps/host-daemon/src/server-move/service.ts`: the standalone data dir an incoming server move checks
  and archives is `BRAND.dataDirName` (`~/.multiplex`), so a move never renames stock bb's `~/.bb`.
- `apps/cli/src/commands/machine-enrollment.ts`: refuses `~/.bb` outright and guards `~/.multiplex` the
  way bb guarded `~/.bb`.
- `apps/host-daemon/scripts/build-bundles.mjs`, `packages/bb-app/scripts/build-host.mjs`,
  `packages/bb-app/package.json` (`files`): ship `multiplex` / `multiplex.cmd` next to the agent-PATH `bb`.

**8c. Branding sweep (third F1 pass)**
- `plugins/*/package.json`: `bb.description` / `description` of 20 bundled plugins and `bb-guide`'s
  `bb.name` (ids, package names and the `bb` key unchanged); `plugins/bb-guide/PLUGIN_OVERVIEW.md`.
- Plugin UI copy (about 40 files, string-only): see the plugin list under "Branding sweep".
- `apps/app/src/components/layout/{AppLayout,core-page-title}.tsx` (window-title fallback),
  `settings/MachineEnvironmentSettings.tsx`, `thread/timeline/ConversationMessageContent.tsx` (system
  message source name).
- `packages/sdk/src/response.ts`, `packages/sdk/src/areas/plugins.ts`;
  `apps/server/src/services/threads/workspace-path-claims.ts` and
  `services/plugins/plugin-registration.ts` ("Multiplex-managed workspace");
  `apps/cli/src/commands/import-bb.ts` ("Multiplex connect and Multiplex account stay off …").

**8d. Branding sweep (fourth F1 pass: shared packages)**
- `packages/domain/src`: `app-theme.ts` (default theme description), `plugin-catalog-category.ts`
  (fallback category descriptions), `plugin-id.ts` (reserved-id error), `plugin-cli.ts`
  (`pluginCliCall` defaults to `BRAND.cliName`; `apps/server/src/services/plugins/plugin-commands-skill.ts`
  passes `"bb"` so the agent skill still matches plugins' `bb …` usage strings), `ui-preferences.ts`
  (setting descriptions), `thread-name-tags.ts` (`[Multiplex] ` tag, still strips `[bb] `),
  `application-url.ts` (also blocks the `multiplex` scheme).
- `packages/server-archive/src/{archive-format,manifest}.ts` (archive errors shown by `server import`; the
  old-encrypted-archive error names stock bb through `BRAND.upstream`, because only an older bb wrote
  that format).
- `packages/agent-runtime/src/{bridge-protocol-adapter,runtime}.ts`, `packages/client-core/src/prompt/create-resource-prompts.ts`
  (plus the matching literals in `plugins/bb-guide/app.ts` and `plugins/automations/composer.ts`).
- `packages/provider-bridge-protocol/src/bridge-kit/unanswered-interaction.ts`,
  `packages/provider-bridge-acp/src/{elicitation,probe}.ts`, `src/bridge/{bridge,opencode-session-permissions,workspace-mcp-servers}.ts`,
  `src/client/capabilities.ts`; `plugins/provider-{codex,acp,pi}` (one message each).
- `packages/config/src/{app-update,managed-json-file,bb-app-managed-config,env-vars}.ts`,
  `packages/db/src/migrate.ts`, `packages/desktop-contract/src/servers.ts` ("Sign in to Multiplex
  connect…"), `packages/host-daemon-contract/src/desktop-browser-import.ts` (Full Disk Access hint),
  `packages/process-utils/src/{node-network,host-toolchain}.ts` (product-neutral wording: the package has
  no `@bb/domain` dependency).

**8e. Wave F2: performance (native addon and JS hot paths)**

New, ours (no conflicts): `packages/native` (`@multiplex/native`, the loader and its JS fallback),
`native/crates/mx-bb-native`, `native/crates/mx-pty/src/{raw,utf8}.rs`, `.github/workflows/native.yml`,
`apps/host-daemon/src/terminals/native-pty-adapter.ts`, `apps/host-daemon/src/server-launch-wait.ts`,
`apps/host-daemon/src/command-handlers/content-search.ts`, `packages/host-watcher/src/native-watcher-backend.ts`,
`apps/server/src/services/threads/timeline-head-state-memo.ts`, `packages/bb-app/src/node-compile-cache.ts`,
`packages/agent-runtime/src/shared/compile-cache-args.ts`, and their tests.

Hooks into upstream files (each keeps bb's code as the fallback; `MX_NATIVE=0` forces it):
- Native seams: `apps/host-daemon/src/command-handlers/file-list.ts` (quick-open walk and candidate pick),
  `apps/host-daemon/src/workspace-processes.ts` (libproc instead of `lsof` on macOS),
  `apps/host-daemon/src/terminals/terminal-manager.ts` (`resolveTerminalPtyAdapter`, byte-path DA
  queries, `outputCoalesced`), `packages/host-watcher/src/{index,parcel-watcher-backend}.ts`
  (`createHostWatcherBackend`), `apps/host-daemon/src/start-host-daemon.ts` (installs it, logs the
  addon state), `packages/environment-provider-host/src/{git,workspace-git}.ts` and
  `plugins/git/host/git.ts` (`withNativeGitReads`).
- Git host reads: `plugins/git/host/workspace-reads.ts` (one shared numstat per status snapshot,
  parallel pathspec chunks, listed numstat on capped diffs).
- Startup: `packages/bb-app/src/launcher.ts` (parallel server + daemon boot, compile cache flags,
  25 ms health poll), `apps/host-daemon/src/app.ts` (`beforeConnect` gate),
  `packages/agent-runtime/src/provider-registry.ts` (compile cache for bridges on the same runtime),
  `apps/host-daemon/src/runtime-manager.ts` (provider maintenance bridges exit after 15 s idle).
- Server: `apps/server/src/services/plugins/{app-bundle,plugin-runtime}.ts` (plugin CSS variants
  built on first request), `apps/server/src/internal/events.ts` (timeline sequence from the accepted
  events), `services/system/event-pruning.ts` (cheap checks first), `services/threads/{timeline,thread-timeline-windows}.ts`
  (head-state memo); `packages/db/src/data/{events,threads}.ts` (cached prepared statements on the
  ingest path).
- Import from bb: `packages/db/src/data/app-settings.ts` (`forgetServerIdInDatabaseFile`).
- F2 follow-up: `packages/process-utils/src/cwd-processes.ts` (`setProcessCwdLister`, an injection
  point shared through `Symbol.for("multiplex.processCwdLister")` so `killProcessesWithCwdUnder` uses
  libproc without `@get-bb/plugin-sdk` gaining a dependency; the host daemon installs it in
  `start-host-daemon.ts`, plugin host workers in `apps/host-daemon/src/plugin-host-worker.ts`);
  `packages/provider-bridge-protocol/src/bridge-kit/provider-maintenance-kit.ts` (install/update probes
  such as `npm view` are stopped when their bridge exits instead of outliving the runtime);
  `packages/db/src/connection.ts` (`SQLITE_CACHE_SIZE_KIB` 256 → 64 MiB; reads go through the 1 GiB
  mmap), `apps/server/src/services/threads/{timeline-cache,timeline-served-windows-cache,stored-event-decode-cache}.ts`
  (64 → 32 MiB, 32 → 16 MiB, 100k → 50k decoded entries); `packages/sdk/src/{realtime-client,realtime-url}.ts`
  (errors use `BRAND.productName`); `.github/workflows/native-fallback.yml` (new).
  Also: `apps/server/src/routes/environments.ts` (`DELETE` starts removing a thread-free environment
  at once via `sweepProviderEnvironment`), `apps/server/src/start-server.ts` (shutdown force-closes
  HTTP connections 250 ms after the WebSockets close), `apps/desktop/scripts/prepare-native-modules.cjs` (prunes runtime source maps,
  better-sqlite3 build sources, npm docs; writes `multiplex-build-info.json`), and `apps/host-daemon/src/command-handlers/{file-list,content-search}.ts`
  (bb's JS walk on Windows).
- Build: root `package.json` (`--filter=@multiplex/native`, `bench`), `turbo.json` (native tasks, `MX_*`
  pass-through env), `packages/plugin-build/src/build-plugin-host.ts` (host entries inline `@multiplex/native` from its
  `source` export: `workspace-source-resolution.ts`, new),
  `packages/bb-app/package.json` (dev dependency: the host-daemon bundles inline the loader, so the
  npm tarball never names the private package and falls back to JS; `scripts/build-utils.mjs` is
  upstream's again), `apps/desktop/package.json` (dependency, so the packaged app ships the addon's
  prebuilds in `node_modules/@multiplex/native`); `@multiplex/native` added to the
  `package.json` of `apps/host-daemon`, `packages/host-watcher`, `packages/environment-provider-host`,
  `plugins/git`.

**8f. Upstream merge 2026-12-05 (bb `2073deb79d`)**

Upstream c1df1e32eb moved the Skills and Marketplace UI from `apps/app` into the bundled plugins
`plugins/skills` (`bb--skills`) and `plugins/marketplace` (`bb--marketplace`); the browse-hero
archetypes moved to `packages/client-core/src/prompt/plugin-create-templates.ts`. Both plugins depend on
`@bb/domain` (they are not forkable), so they import `BRAND` from `"@bb/domain/brand"`, not
`@bb/config/brand`. Branding re-applied there:
- `plugins/skills/{SkillsBrowse,SkillsCollection,create-skill,edit-prompt,skill-taxonomy,skills-registry}.ts(x)`,
  `package.json` (description), and the new `plugins/skills/product-logo.tsx` (ours: an inline-SVG
  Multiplex mark, because the plugin bundle cannot import the app's `assets/multiplex-logo.svg`; it stands
  in for `BbLogo` on app-owned skills).
- `plugins/marketplace/{CatalogInstallDialog,CatalogPluginDetail,PluginCatalogInstallControl,plugins-collection-copy}.ts(x)`,
  `browse-hero/BrowseHeroCarousel.tsx`, `package.json` (description). `BbLogo` on the bb-official shelf
  and author avatar stays: it names stock bb's publisher.
- `packages/client-core/src/prompt/plugin-create-templates.ts` (archetype hooks and briefs).

New upstream plugin `plugins/bb-harness` (id `bb-harness`, experiment `bbHarness`): display name and
description in `package.json` ("Multiplex harness"), `src/declaration.ts` (provider display name and
sign-in hints), `src/ai-service.ts`, `src/models.ts` (`WHERE_TO_SIGN_IN`), `app.tsx` and
`settings-section.tsx` (settings copy); the experiment label in `apps/app/src/views/SettingsView.tsx`.
Its system prompt, tool descriptions and tool results are agent-facing and keep "bb" (the `bb` tool
name is protocol); its provider icon is still `icons/bb.svg`. Its generated SDK catalog
(`src/generated/sdk-catalog.snapshot.json`, `skills/bb-sdk/references/system.md`) includes our optional
`aliasPath` on the CLI-command results: after a merge that changes `@bb/sdk` or the server contract, run
`pnpm --filter bb-plugin-bb--harness generate:sdk` (its `sdk-catalog.test.ts` fails until you do).

Query-cost coverage: upstream's `@bb/db#check:query-costs` now requires a case for every exported
query function, so `packages/db/scripts/query-costs/settings-maintenance-cases.ts` has one for our
`forgetServerIdInDatabaseFile` (it stages a scratch copy of the history's `app_settings_values` table,
with a server id, as the file Import from bb would hand it). CI timing fixes in upstream tests and
scripts are listed under "CI on GitHub-hosted runners".

Other new upstream strings swept: `apps/server/src/services/threads/{lifecycle/machine,lifecycle/run,child-thread-notifications,dispatch-attempt,thread-create,thread-runtime-config}.ts`,
`apps/server/src/services/plugins/plugin-list-plan.ts`, `packages/thread-view/src/parse-operation-message.ts`
("the Multiplex server restarted" and similar). `apps/server/src/internal/events.ts`: the F2
timeline-sequence hook now sits in upstream's new `ingestThreadEvents`.

**8g. Wave F3: theme, default theme and onboarding**
- `plugins/mx-theme` (new, bundled, forkable): the Multiplex theme as a manifest theme
  (`plugin:mx-theme:multiplex`); it only sets bb's CSS variables. Its README describes the look and the
  variable mapping; `theme.test.ts` checks WCAG AA ratios in both variants.
- `apps/server/src/services/plugins/builtin-registry.ts`: `MULTIPLEX_PLUGINS` (bundled `mx-*` plugins,
  auto-installed) and `BB_OFFICIAL_BUNDLED_PLUGINS` (bb's own list). `BUNDLED_PLUGINS` is both.
  `apps/server/scripts/generate-bb-official-marketplace.ts` lists only bb's plugins, so `mx-*` never
  appear under "BB Official"; `packages/bundled-plugins/package.json` and `scripts/forkable-plugins.json`
  list them.
- `apps/server/src/services/plugin-catalog/multiplex-marketplace.ts`: `MULTIPLEX_CATALOG_ENTRIES` (git
  sources on this repository's `plugins-dist` branch, which `cloud/scripts/prepare-catalog-plugins.ts`
  fills with install-ready copies; see `cloud/README.md`); `cloud/catalog/multiplex-official.json` must stay equal to
  `BUNDLED_MULTIPLEX_MARKETPLACE` (`apps/server/test/services/plugin-catalog/multiplex-marketplace.test.ts`).
  `plugin-catalog-service.ts`: in the `multiplex-official` catalog an entry whose id is a bundled `mx-*`
  plugin is read as that bundled plugin (`withShippedMultiplexPlugins` in `catalogOf`) and is not
  dropped as a bundled-id collision on refresh; the icon route serves bundled icons for both shipped
  catalogs.
- `packages/plugin-build/src/prepare-plugin-runtime.ts`: the bundled runtime copy keeps the files a
  manifest's `bb.themes` declare (CSS and code-theme JSON). Before, a bundled plugin with themes lost
  them and failed to load. Upstreamable.
- Default theme: `BRAND.defaultThemeId`; `apps/server/src/services/multiplex/default-theme.ts`, called
  from `start-server.ts` right after `initDb`, stores it only when the database file did not exist
  before boot. bb imports (staged before the database opens) and server imports keep their theme.
  `packages/domain/src/app-theme.ts` labels bb's built-in palette "bb Default".
- Onboarding: `apps/app/src/components/onboarding/{onboarding-model.ts,OnboardingViews.tsx,OnboardingFlow.tsx}`
  add the "AI key" step (writes the `bb-ai` plugin's `provider` / `apiKey` / `baseUrl` settings) and the
  telemetry opt-out notice on the first step (it names the host of `BRAND.telemetryUrl` and points at
  Settings > General > Privacy & diagnostics).
  `packages/server-contract/src/api/system.ts` accepts `"ai"` as an onboarding telemetry step.
  On conflicts, take upstream's flow and re-add the step and the layout footer.

**8h. Wave F3: Workspaces layout (`mx-workspace`)**
- `plugins/mx-workspace` (new, bundled, forkable): started as a copy of bb's own workspace-layout
  plugin (the bundled plugin other than `thread-list` that registers `experimental_threadList`; find it
  with `grep -l experimental_threadList plugins/*/app.tsx`), which stays unchanged and keeps its id.
  It only uses public plugin slots (`experimental_threadList`
  `mx-workspace/workspaces`, `experimental_sidebarNavigation` `mx-workspace/navigation`,
  `experimental_threadHeaderTitle`, `experimental_threadHeaderRow`, a hidden
  `navPanel`, `messageAction`, `experimental_tab`, commands) plus its own host entry (`lsof` for the
  Ports tab) and server RPC; no bb core API changed. It reads `sidebar.threadListProvider` and
  `threadHeader.titleProvider` through `useSdk().system.uiPreferences` and draws its header and tabs
  only while its list is the chosen one, so picking bb's list in Settings gives bb's whole layout back.
  When upstream changes that plugin, check whether the same fix applies here (`app/sidebar`,
  `app/tabs`, `app/new-chat`, `app/scripts`).
- Default layout: `apps/server/src/services/multiplex/default-layout.ts`, called from `start-server.ts`
  next to the default theme, writes installation defaults once: `sidebar.threadListProvider` =
  `mx-workspace/workspaces` and `sidebar.navigationProvider` = `mx-workspace/navigation` (the plugin's
  own navigation provider: Home, New workspace and Search as rows above the list, bb's other
  destinations under More, no icon rail) for a new database; `thread-list/thread-list` (or
  `__automatic__` when it has non-builtin plugins installed) and no navigation default for one that
  existed (a bb import). A stored default is never overwritten, and a user's own choice (the
  `ui_preferences` row) always wins.
- `apps/app/src/lib/plugin-replacement-preference.ts` (`findAutomaticReplacement`): under Automatic,
  claimants from `BRAND.bundledPluginIds` rank after bb's own bundled claimants, so an Automatic pick
  resolves as it does in bb (bb's list, or a list the user installed). Test in
  `plugin-replacement-preference.test.ts`. On conflicts keep upstream's function and re-add the middle
  `find`.
- Default sizes follow the thread list on screen: `apps/app/src/lib/layout-defaults.ts` (new,
  Multiplex-only) holds bb's 320 px / 50% and picks `BRAND.layout` (260 px sidebar, side panel 32% of
  the content area) only while a Multiplex bundled list (`BRAND.bundledPluginIds`) is the resolved
  thread list; `useThreadListReplacement` in `apps/app/src/components/sidebar/threadListProvider.ts`
  reports the resolved list (one hook call). `AppLayout.tsx` stores the sidebar width as nullable
  (`storedSidebarWidthAtom`, null = "use the default") and derives `sidebarWidthAtom` from it;
  `threadSecondaryPanelAtoms.ts` does the same for `secondaryPanelWidthPercentAtom` (plugin pages keep
  bb's 50%). The localStorage keys and formats are bb's, so users' resized widths are kept. On
  conflicts, take upstream's atoms and re-wrap them. Test: `apps/app/src/lib/layout-defaults.test.ts`.
- Upstream files touched for it (one entry or line each, next to the theme's): `builtin-registry.ts`
  (`MULTIPLEX_PLUGINS`), `apps/server/test/services/plugins/builtin-registry.test.ts` (unprefixed
  bundled ids), `multiplex-marketplace.ts` and `cloud/catalog/multiplex-official.json` (catalog entry),
  `packages/bundled-plugins/package.json`, `scripts/forkable-plugins.json`, `turbo.json`
  (`bb-plugin-mx-workspace#typecheck` and `#test` depend on the SDK build like the other app plugins),
  `pnpm-lock.yaml` (workspace link; regenerate with `pnpm install`, never hand-merge).
- The theme (`plugins/mx-theme/themes/multiplex.css`) also sets two of bb's layout variables: the
  page-header surface `--surface-scrim` (sidebar tone, so every top strip matches the sidebar) and
  `--bb-app-chrome-row-height` (2.25rem for precise pointers). If upstream renames either, the theme
  silently stops applying it; `theme.test.ts` only checks the CSS itself.

**8i. Wave F3 follow-up: theme hooks in app code**
Four `--mx-*` CSS variables let a theme reach spots bb draws with fixed classes. Each class keeps bb's
value as the `var()` fallback, so bb's themes (and any theme that leaves them unset) look exactly as in
bb. `plugins/mx-theme/themes/multiplex.css` sets them; `apps/app/src/lib/multiplex-theme-hooks.test.ts`
checks the fallbacks.
- `apps/app/src/components/ui/markdown-preview.tsx`: the transcript link class adds
  `text-[color:var(--mx-markdown-link,currentColor)]` (bb: links take the text colour).
- `apps/app/src/components/thread/timeline/ThreadTimelineRows.tsx`: `PAST_ROW_DIM_CLASS_NAME` is
  `opacity-[var(--mx-past-row-opacity,0.4)]` (bb: `opacity-40`).
- `packages/shared-ui/src/components/ui/settings-section.tsx` (the four description lines) and
  `packages/shared-ui/src/components/ui/chrome-style-tokens.ts` (`CHROME_SECTION_LABEL_CLASS`) use
  `text-subtle-foreground/[var(--mx-faded-text-opacity,75%)]` (bb: `/75`); the registry copies
  `packages/plugin-registry/r/{settings-section,chrome-style-tokens}.json` are regenerated with
  `node packages/plugin-registry/scripts/build-registry.mjs`, and
  `apps/app/src/components/plugin/theme-preview-fixture-anatomy.test.ts` expects the new class.
- `apps/app/src/components/sidebar/SidebarChrome.tsx` (`SidebarTopReserveRow`) and
  `apps/app/src/components/secondary-panel/ThreadSecondaryPanel.tsx` (the side panel's top chrome):
  `shadow-[inset_0_-1px_0_var(--mx-strip-hairline,transparent)]`, a hairline that takes no layout space.
On conflicts, take upstream's class and re-add the `var()` with upstream's value as the fallback.
Candidates to offer upstream as named theme tokens.

**8j. Wave F3 polish: Home strip hook and fixed side-panel tab order**
- `apps/app/src/views/RootComposeSecondaryContent.tsx`: Home (the new-thread screen) gets a decorative
  band the height of the page headers (`ROOT_COMPOSE_TOP_STRIP_CLASS`, `aria-hidden`, not on compact
  layouts): `bg-[var(--mx-home-strip,transparent)] shadow-[inset_0_-1px_0_var(--mx-strip-hairline,transparent)]`.
  Both hooks fall back to transparent, so bb's themes draw nothing; the Multiplex theme sets
  `--mx-home-strip` to `--surface-scrim`. No plugin slot reaches Home's top edge, hence the app change.
  `apps/app/src/lib/multiplex-theme-hooks.test.ts` checks the fallbacks.
- `packages/client-core/src/panel/secondaryPanelTabState.ts` adds
  `insertFixedPanelTabInRegistrationOrder`; `reconcileFixedPanelViewTabsInState` uses it for fixed tabs
  that are not in the stored list yet (bb appended them), and `apps/app/src/views/thread-detail/ThreadDetailView.tsx`
  (`openRegisteredFixedTab`) uses it instead of appending. A new fixed tab lands next to the registered
  tab before it (or before the one after it), so a plugin tab opened early (the workspace inspector opens
  itself) ends up where the side panel's own reconciliation would have put it, and the tab order is the
  same in every chat. Stored orders are kept as bb keeps them. Test:
  `apps/app/src/components/secondary-panel/secondaryPanelTabState.test.ts`.
On conflicts, take upstream's code and re-apply the call (one line each in the reconcile loop and in
`openRegisteredFixedTab`). Both are candidates to offer upstream.

**8k. Wave F3: Mod+N is New workspace on desktop too**
- `apps/server/src/services/system/app-keybindings.ts` drops bb's desktop-only `thread.new` default on
  `Mod+N`; New thread keeps `Mod+Shift+O` on every client, as bb's web client already has it.
  `apps/desktop/src/desktop-menu-shortcuts.ts` changes the pre-config menu accelerator to match.
  This frees `Mod+N` for the `mx-workspace` "New workspace" command, which takes New thread's place
  in the default layout (bb leaves conflicting plugin defaults unbound). Tests:
  `apps/server/test/system/app-keybindings.test.ts`, `apps/desktop/test/desktop-menu-shortcuts.test.ts`;
  docs: `docs/configuration.md` keyboard table. On conflicts, keep upstream's list and delete the
  desktop `thread.new` `Mod+N` entry again.

**8l. Wave F4 (core-sdk-1): diff line annotations (G1)**
- New slot `app.slots.experimental_diffLineAnnotations` and `DiffProps.experimental_annotationSource`
  (`packages/plugin-sdk/src/app-contract.ts`, collector `internal/plugin-app-registration-collector.ts`,
  `internal/plugin-app-component-fields.ts`, testing `testing/app.tsx`: `CapturedPluginApp.diffLineAnnotations`
  and `data-annotation-source` on the fake `experimental_Diff`).
- Host: `apps/app/src/components/code/diff-line-annotations.tsx` (new: per-registration collectors calling
  `useAnnotations`, Pierre `lineAnnotations`/`renderAnnotation`, line actions), `BbDiff.tsx` (gutter `+`
  and line selection also on when a line action exists), `code-rendering.ts`, `DiffHost.tsx`,
  `apps/app/src/components/plugin/PluginDiff.tsx`, `apps/app/src/components/git-diff/PierreLineSelectionActions.tsx`
  (extra selection-menu actions), `apps/app/src/lib/plugin-slots.ts` (`diffLineAnnotations` kind),
  `apps/app/src/components/tools/PluginCapabilities.tsx`.
- `packages/shared-ui/src/components/git-diff/renderers.tsx`: `GitDiffAnnotationSourceProvider`, read by the SDK
  diff renderer; `plugins/git/ui/diff/DiffTab.tsx` provides environment, thread and view.
- Tests: `apps/app/src/components/code/BbDiff.annotations.test.tsx`, `plugins/git/ui/diff/DiffTab.test.tsx`,
  `packages/plugin-sdk/src/testing/__tests__/app-harness.test.tsx`. On conflicts in `BbDiff.tsx`, keep
  upstream's options and re-add the `useDiffLineAnnotations` call, `selectionEnabled` and the two `DiffView` props.

**8m. Wave F4 (core-sdk-1): Git Diff tab scope target (G2)**
- `plugins/git/contract.ts` `gitDiffTabTargetSchema` gains `{ kind: "scope", scope: "uncommitted" | "branch" | "all" }`;
  `ui/diff/{DiffTab.tsx,useGitDiffPanelState.ts,gitDiffPanelHelpers.ts}` select that view; README notes it.
  Tests: `ui/diff/{DiffTab,gitDiffPanelHelpers}.test.ts(x)`.

**8n. Wave F4 (core-sdk-1): github-pr-status full checks and manual link (G3)**
- `plugins/github-pr-status`: keyed RPC `checks` (every check with `required`, links, start, end and duration,
  plus the head commit's deployments, via one `gh api graphql` query on the machine: new `host/check-details.ts`,
  host method `checks`), RPCs `pullRequestLink` / `setPullRequestLink` (automatic, a pinned URL read by URL
  whatever the branch, or none; saved in a new `overrides` table appended to the plugin's migrations),
  CLI `bb pull-request checks|link`. Files: `contract.ts`, `server.ts`, `host.ts`, `host/git-host.ts` (exports
  its normalizers and `runPullRequestGraphQL`), `persistence.ts`, `README.md`, the skill. Tests:
  `server.test.ts`, `host/check-details.test.ts`. The existing `pullRequests` read and its polling are unchanged.

**8o. Wave F4 (core-sdk-1): project-scoped plugin settings (G4)**
- SDK: descriptor flag `experimental_projectScope`, handle `experimental_getForProject` /
  `experimental_setForProject`, `settingsSection.experimental_page: "project"` with
  `PluginSettingsSectionProps.experimental_projectId`, `ExperimentalSettingsTarget.experimental_projectId`
  (`app-contract.ts`, `backend-contract.ts`, `internal/host-policy.ts` shared validation and the
  `@project/<projectId>/<key>` storage key, collector, fake host `experimental_setProjectSettings`,
  `testing/navigation-hrefs.ts`).
- Server: `apps/server/src/services/plugins/{plugin-settings,plugin-service,plugin-api}.ts`,
  `apps/server/src/routes/plugins.ts` (`?projectId=` on GET/PUT `/plugins/:id/settings`);
  `packages/server-contract/src/api/plugins.ts` (`experimental_projectScope`, `projectOverrides`,
  `hasProjectSettings`); `packages/sdk/src/areas/plugins.ts` (`projectId` on `getSettings`/`updateSettings`).
  No DB schema change: project values are extra `plugin_settings` rows.
- App: `apps/app/src/components/plugin/PluginProjectSettings.tsx` (new), `PluginSettings.tsx` (project mode
  with "Use the global value"), `PluginSettingsSections.tsx`, `apps/app/src/views/ProjectDetailSettingsView.tsx`
  (one line), `hooks/queries/{plugin-settings-queries,query-keys}.ts`, `hooks/cache-owners/plugin-cache-owner.ts`,
  `lib/plugin-navigation-hooks.ts` (project settings target), `test/fixtures/plugins.ts`.
- Tests: `apps/server/test/services/plugins/plugin-project-settings.test.ts`,
  `apps/app/src/components/plugin/PluginProjectSettings.test.tsx`, `apps/app/src/lib/plugin-navigation-hooks.test.tsx`,
  `packages/plugin-sdk/src/testing/__tests__/{fake-plugin-host,app-harness}.test.ts(x)`.

**8p. Wave F4 (core-sdk-1): turn boundary events (G26)**
- `experimental_turn.started` / `experimental_turn.completed` (`backend-contract.ts`,
  `internal/thread-event-gate.ts`, fake host); emitted from `apps/server/src/internal/events.ts`
  (`emitInsertedTurnBoundaries` after the append) through `plugin-thread-events.ts`,
  `plugin-service-internal.ts` (two emitter methods) and `plugin-service.ts`; `plugin-api.ts` handler lists.
  Test emitters in `apps/server/test/**` gained the two no-op methods. Test:
  `apps/server/test/internal/internal-events-turn-boundaries.test.ts`.

**8q. Wave F4 (core-sdk-1): sidebar thread navigation helper (G27)**
- `experimental_sidebarThreadNavigationProps` (`app-contract.ts`, `app.ts`, testing fake,
  `apps/app/src/lib/plugin-sdk-app-impl.tsx`); `apps/app/src/components/sidebar/sidebarThreadShortcuts.ts`
  now accepts any element with the target attribute and reads `data-sidebar-thread-project-id`.
  Test: `sidebarThreadShortcuts.test.ts`.

**8r. Wave F4 (core-sdk-1): open Add project from a plugin (G30)**
- `BbNavigate.experimental_addProject` (`app-contract.ts`, testing fake and render option),
  `apps/app/src/lib/plugin-navigation-hooks.ts`, `apps/app/src/hooks/useQuickCreateProject.tsx`
  (exports the context, the controller type and `useOptionalQuickCreateProjectController`).
  Test: `plugin-navigation-hooks.test.tsx`.
- Docs for 8l-8r: `docs/api_to_audit.md` (five entries at the end) and the plugin authoring references
  (`frontend-renderer-slots.md`, `frontend-core-slots.md`, `frontend-navigation.md`, `frontend-thread-list.md`,
  `backend-foundation.md`, `backend-events.md`).

**8s. Wave F4: bundled `mx-checkpoints`, `mx-files` and `mx-linear`**
- The three plugins live in `plugins/mx-*` (no upstream counterpart). Core files touched to ship them:
  `apps/server/src/services/plugins/builtin-registry.ts` (`MULTIPLEX_PLUGINS`, auto-installed and
  enabled), `apps/server/src/services/plugin-catalog/multiplex-marketplace.ts` (catalog entries, mirrored in
  `cloud/catalog/multiplex-official.json`), `packages/bundled-plugins/package.json` and its `pnpm-lock.yaml`
  importer, `scripts/forkable-plugins.json`, and `packages/domain/src/brand.ts` (`bundledPluginIds`).
- Tests: `apps/server/test/services/plugins/builtin-registry.test.ts` (unprefixed id list),
  `packages/config/test/brand.test.ts`; the catalog tests read `MULTIPLEX_PLUGINS`, so they need no edit.
  On conflicts, keep upstream's lists and re-add the `mx-*` lines.

**9. Tests that assert the values above**
- Updated expectations in `packages/config/test`, `packages/bb-app/test`, `apps/cli/src/__tests__`,
  `packages/{domain,server-archive}/test`, `packages/provider-bridge-acp/src/**/*.test.ts`,
  `packages/agent-runtime/src/runtime.command-contract.test.ts`, `plugins/{bb-guide,automations,provider-claude-code}` tests,
  `apps/server/test/{system,public,services/plugin-catalog}`, `apps/desktop/test`,
  `packages/server-contract/test`, `packages/scripts/test` and the `apps/app` component tests.
- Wave F3: the shipped `mx-*` plugins change counts and orderings in
  `apps/server/test/services/plugin-catalog/{bb-official-generator,plugin-catalog-routes,plugin-catalog-service,third-party-marketplaces}.test.ts`
  (they read `MULTIPLEX_PLUGINS` / `BUNDLED_MULTIPLEX_MARKETPLACE` instead of hard-coded numbers) and
  `apps/server/test/services/plugins/builtin-registry.test.ts`; `packages/config/test/brand.test.ts`
  checks `defaultThemeId`, `bundledPluginIds` and `layout`;
  `apps/app/src/lib/plugin-replacement-preference.test.ts` has one added case for the Automatic
  ranking (`SecondaryPanelLayout.test.tsx` is upstream's again: plugin pages keep bb's 50%). New, Multiplex-only: `apps/server/test/multiplex/default-{theme,layout}.test.ts`,
  `apps/server/test/services/plugin-catalog/multiplex-marketplace.test.ts`,
  `apps/app/src/components/onboarding/OnboardingMultiplex.test.tsx`,
  `apps/app/src/lib/{layout-defaults,multiplex-theme-hooks}.test.ts`,
  `packages/plugin-build/src/prepare-plugin-runtime.test.ts`.

Not upstream files (no merge conflicts possible): `docs/multiplex/`, `native/`, `cloud/`, `site/`,
`bench/`, `assets/multiplex-*`.

## Conflict hot spots

Ranked by how often upstream touches them:

1. `apps/desktop/src/main.ts`: huge and busy upstream. Our edits are a few imports and string swaps;
   re-apply them by searching for `DESKTOP_BRAND` / `desktopUserDataDirName` / `isDesktopBrandUrl`.
2. `packages/bb-app/src/launcher.ts`: busy; our edits are `BRAND.*` in help text, the banner and the
   launcher file name.
3. `apps/app/src/components/settings/*` and `onboarding/*`: copy changes collide with upstream copy edits.
   Take upstream's text, then swap the product name for `BRAND.productName` again.
4. `plugins/bb-ai/src/server.ts`: rewritten for BYO keys. If upstream changes the plugin, re-derive our
   version from theirs; keep `bbAiRpcContract` and the `aiServices` registration shape identical.
5. `plugins/bb-account/*`, `plugins/connect/*`: getbb.app wording. Upstream copy edits will conflict;
   resolve by taking theirs and re-running the wording swap.
5b. Bundled plugin manifests (`plugins/*/package.json` descriptions) and plugin UI copy
   (`storage-retention/app.tsx`, `tailscale/app.tsx`, `push-notifications/server.ts`, provider settings):
   one-word swaps. Take upstream's text, then re-run the leftover greps under "Branding sweep".
6. `apps/server/src/start-server.ts` and `server.ts`: the boot hooks (staged bb import, then `databaseExisted`,
   `selectDefaultThemeForNewInstall` and `selectWorkspaceLayoutDefault` right after `initDb`) and one route
   registration.
6b. `apps/cli/src/commands/{server,plugin,updates,access,server-move}.ts` and other CLI/server message
   files: string-only edits from the branding sweep. Take upstream's text and re-sweep.
7. `apps/cli/src/command-groups.ts`, `apps/cli/src/index.ts`: our groups are separate
   (`MULTIPLEX_COMMAND_GROUPS`), so conflicts are usually limited to the import lines.
7b. F2 hot paths: `plugins/git/host/workspace-reads.ts`, `apps/host-daemon/src/terminals/terminal-manager.ts`,
   `apps/host-daemon/src/command-handlers/file-list.ts` and `packages/bb-app/src/launcher.ts` change often
   upstream. Take upstream's version, then re-apply the F2 hook (search for `loadNativeModule`,
   `withNativeGitReads`, `resolveTerminalPtyAdapter`, `trackedStatusNumstat`, `compileCacheNodeArgs`,
   `prepareParallelDaemon`) and re-run that package's tests with and without `MX_NATIVE=0`.
8. `pnpm-lock.yaml`: never hand-merge. Take upstream's, then `pnpm install` to re-add our workspace links.
9. Binary icons (`apps/desktop/assets`, `apps/app/public`): always keep ours.

## Compatibility checks to re-run after a merge

1. Build, typecheck, lint, unit tests (commands above). Compare failures with upstream: run the same test
   in a clean worktree of `upstream/main` (for example `git worktree add ~/code/mx-upstream-check upstream/main`)
   before treating it as ours.
2. Nothing compat-relevant renamed. These must show no output:
   ```sh
   B=$(git merge-base fork upstream/main)
   git diff $B fork -- 'plugins/*/package.json' | grep -E '^[-+]  "name":'   # package names (ids); bb.name display names may change
   git diff $B fork -- packages/plugin-sdk packages/host-daemon-contract packages/provider-bridge-protocol packages/tunnel-contract packages/db/src/schema \
     ':!packages/host-daemon-contract/src/desktop-browser-import.ts' \
     ':!packages/provider-bridge-protocol/src/bridge-kit/unanswered-interaction.ts'
   git diff $B fork -- apps/desktop/src/preload*.ts | grep -n bbDesktop
   ```
   The two excluded files carry only user-visible message text (the Full Disk Access hint and the
   "answered the agent without you" warning); check by eye that their diff still changes nothing but
   wording and the `BRAND` import.
3. Defaults: `pnpm --filter @bb/config test` (brand and runtime tests pin ports 38986/38987 and
   `~/.multiplex`).
4. Headless smoke on a temp data dir and non-default ports:
   ```sh
   D=$(mktemp -d); F=$(mktemp -d); sqlite3 $F/bb.db 'create table t(x)'
   BB_IMPORT_SOURCE_DIR=$F node packages/bb-app/dist/bb-app.js --data-dir $D \
     --server-port 48986 --host-daemon-port 48987 --bundled --no-in-app-updates &
   curl -s http://127.0.0.1:48986/health
   curl -s http://127.0.0.1:48986/api/v1/multiplex/import-bb
   BB_DATA_DIR=$D BB_SERVER_URL=http://127.0.0.1:48986 apps/cli/bin/multiplex import-bb --status
   node packages/bb-app/dist/bb-app.js stop --data-dir $D
   ```
5. Desktop: `CSC_IDENTITY_AUTO_DISCOVERY=false pnpm --filter @bb/desktop package`, then check
   `apps/desktop/release/mac-arm64/Multiplex.app/Contents/Info.plist` for `CFBundleIdentifier`
   `build.multiplex.desktop`, name `Multiplex`, and the `multiplex` URL scheme.
6. The F6 plugin compatibility suite (every bb-community plugin) once it exists.

## Known flaky tests

Recorded from the F1 integration run (2026-12-04, Node 26.12 on macOS, not the `.nvmrc` 22.19). Each
was re-run in a clean worktree of upstream `41ff00070` (`~/code/mx-upstream-check`) and fails there the
same way, so none is ours:

- Plugin app tests that use web storage fail under Node 26 (`Cannot read properties of undefined
  (reading 'getItem'/'setItem'/'clear')`): `plugins/tasks` (205), `theme-preview` (26), `account-pool`
  (36), `push-notifications` (29), `inline-vis` (32), `environment-git-worktree` (29),
  `github-pr-status` (23), `prompt-library` (22), `scheduled-send` (14), `provider-usage` (8),
  `bulk-reply` (5), `thread-list` (1). Expected to pass on Node 22.19.
- `packages/host-daemon-contract/test/payload-size.test.ts`: one payload-size snapshot.
- `apps/host-daemon/src/workspace-processes-darwin.test.ts`: one case.
- `apps/desktop/test/electron-builder-config.test.ts` "reuses the packaged appBinary in afterPack":
  missing `verified-by.txt` in the temp copy.
- `packages/scripts/test/ci-performance.test.mjs`: expects a pnpm lockfile error code this pnpm does not
  print, plus a 30 s timeout.
- Timeouts only under heavy machine load (pass when re-run alone, here and upstream):
  `apps/server/test/app/install-machine-script.test.ts`, `packages/agent-runtime` recovery/command
  tests, `tests/integration` fake-provider smoke, `apps/cli` command-index tests, `packages/db`
  pruning-resume seeds, `apps/app` markdown/scroll model tests.
- Seen again in the second F1 pass (2026-12-04, load average 80+), all passing when re-run alone:
  `plugins/browser-automation` installer/runtime (5 s timeouts), `plugins/provider-codex`
  `app-server-connection` (fixture exit), `plugins/push-notifications` `client.test.ts` (web storage).
- Wave F2 integration (2026-12-04, Node 26.12, load average 40-900 from other agents' Xcode,
  simulator and cargo builds, swap full at times; `turbo run test --concurrency=2`,
  `VITEST_MAX_WORKERS=3`, once normally and once with `MX_NATIVE=0`): besides the entries above,
  these failed under load and passed when re-run alone in the same mode:
  `apps/app` `ThreadInfo.test.tsx`, `thread-opening.model.test.tsx`; `packages/provider-bridge-acp`
  `bridge.test.ts`, `provider-maintenance.test.ts`, `shutdown.test.ts`; `packages/provider-parity`
  `scenarios.self.test.ts`; `apps/server` `performance-diagnostics.test.ts`; `packages/agent-runtime`
  `runtime.command-contract` / `runtime.process-lifecycle`; `packages/host-workspace`
  `host-workspace.test.ts`; `packages/process-utils` `process-tree`, `vcs-process-admission`,
  `cwd-process-scan-sharing`; `packages/bb-app` `index.test.ts`; `plugins/storage-retention`
  `storage.test.ts`; `apps/host-daemon` `native-pty-adapter.test.ts` (2 cases, timing under load).
  Running all packages at turbo's default concurrency on this 8-core Mac pushed the load past 400
  and failed far more; use `--concurrency=2` here.
- Wave F2 follow-up (2026-12-04, Node 26.12, load average 270-990 from other agents' Rust and Xcode
  builds, swap full; full `turbo run test --force --concurrency=2` once normally and once with
  `MX_NATIVE=0`): every failure outside the list above was a timeout that passed when the package was
  re-run alone (`--concurrency=1`): `@bb/agent-runtime`, `@bb/cli`, `@bb/thread-view`,
  `@get-bb/plugin-sdk` `kill-processes`, `bb-app`, `plugins/{storage-retention,automations,github,
  plugin-api-docs,provider-claude-code,provider-codex}`, `@bb/provider-parity`, `@bb/app`, and
  `@bb/server` (timeline read-equivalence seeds, plugin update, freeze fence). Still failing when re-run
  alone, all listed above: `install-machine-script`, `payload-size`, `workspace-processes-darwin`,
  `electron-builder-config` afterPack, `ci-performance`, `provider-bridge-acp` `bridge.test.ts`
  (30 s hooks), `apps/desktop` `log-viewer` (10 s hook), and the Node 26 web-storage plugin tests
  (`environment-git-worktree` and `thread-list` pass on Node 22.19).
