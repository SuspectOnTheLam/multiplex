# ADR-001: Multiplex is a performance-first fork of bb

Status: **accepted** (2026-12-03, owner decision: "go with the full fork").
Supersedes the native SwiftUI client direction (milestones M1–M4). That work is preserved on branch `snapshot/m2-m4-native` (commit 292815c).

## Context

Multiplex was a native macOS app (SwiftUI, Rust daemon `multiplexd`, Bun Agent-SDK sidecar, Cloudflare Worker) aiming for Conductor parity. bb (github.com/get-bb/bb, MIT) is an open-source agent IDE with an Electron shell, a Node/Hono server with SQLite, a host daemon, provider bridges for about 50 agents, and a plugin platform with 839 community plugins.

Tagline: **"The fastest IDE your agent can evolve. Missing none of the features from BB or Conductor."**

## Evidence (benchmarks, 2026-12-03, M1 MacBook Air; machine heavily loaded, so the numbers are directional)

Headless tier (servers only):

| Metric | Multiplex native | bb shipped | bb in a WKWebView shell |
|---|---|---|---|
| Idle memory, server and daemon only (MB) | 64 | 589 | ~1,062 |
| CLI round trip | 28 ms | 222–270 ms | n/a |
| PTY throughput, file search, worktree create | fastest | slower | slower |

Windowed tier (what a user feels):

| Metric | Multiplex SwiftUI | bb (Electron) | bb in a WKWebView shell |
|---|---|---|---|
| Launch to first usable click | 12.7 s | 6.5–7.9 s | 5.0 s |
| Load a 10,000-message chat | 96–117 s | 1.1 s | 1.0 s |
| Scroll that chat, frame time p95 | 383 ms (93% hitches) | 18 ms | 18 ms |
| Streamed text to screen, p50 / p95 | 14 s / 34 s | 0.13 s / 0.37 s | 0.10 s / 0.22 s |
| Memory with UI open | ~140 MB | 734 MB | 745 MB |
| Memory while streaming | ~143 MB | 1,265 MB | 1,443 MB |

Compatibility of the WKWebView shell with bb: 0 JS errors over 55 steps, 19/19 plugin bundles loaded, every `bbDesktop` member present.

Raw data: kept in the maintainers' private research folder, not in this repo.

## Decision

1. **Fork bb**, track upstream `main` (remote `upstream`), and keep a small, documented patch queue (`docs/multiplex/upstream.md`).
2. **Keep bb's Electron desktop app** (owner, 2026-12-03: "electron is fine if it makes it easier to maintain versions in other OSes"). The WKWebView shell used the same memory as Electron and saved only launch time, while Electron gives Linux and Windows builds, Chromium-only browser automation (CDP), the updater and the 61-channel `bbDesktop` bridge unchanged, and easy upstream merges.
3. **Performance work goes where the time and memory are**: the server's streaming ingest and timeline, SQLite on the main loop, the host daemon's PTY, watcher, git and file search, the number of Node processes and V8 heaps, and startup. Hot paths move to Rust (`native/`, napi-rs addon) behind bb's existing seams. Every change is benchmark-gated against stock bb.
4. **100% plugin and marketplace compatibility**: plugin contracts, bundled plugin ids, the `@get-bb/plugin-sdk` package, the bb marketplace catalogs (bb-official, bb-community from getbb.app) stay identical. Multiplex features ship as first-party `mx-*` plugins in a `multiplex-official` catalog. Contract rules: `docs/multiplex/compat-contract.md`.
5. **Product identity**: name Multiplex; data in `~/.multiplex` (with "import from bb"); command `multiplex`, plus a `bb` alias only when no real bb is installed; distinct default ports so Multiplex and bb can run side by side; default layout is the Conductor-style layout (`mx-workspace`), restyled to the Multiplex look (`mx-theme`), with bb's thread-first layout as a setting.
6. **Cloud**: `api.multiplex.build` (Cloudflare Worker `multiplex-api`, carried over from M1–M4) serves bb's account, connect, telemetry and update-feed route shapes. Anonymous usage data (opt-out) goes to our own endpoint. AI features are bring-your-own key; no hosted credits.
7. **Open source under MIT**, keeping bb's copyright notice. Before the repository goes public: scan history for secrets and keep the private Conductor research out of the repo.

## What carries over from Multiplex M1–M4

- Rust crates (`native/crates`: mx-git, mx-pty, mx-store, mxd) as the source for the Rust hot paths.
- The Cloudflare Worker (`cloud/`) and site (`site/`).
- Product knowledge: the parity rows of the native-era plans (kept private), re-mapped onto `mx-*` plugins in `docs/multiplex/parity.md` (`fork-plan.md` wave F4).
- Not carried over: the SwiftUI app and the Bun sidecar.

## Consequences

- Memory stays near bb's (~0.7 GB with the UI open) until the Rust work lands; the target is to cut it well below bb.
- We inherit bb's release cadence and experimental SDK; upstream merges are a recurring job.
- The fork must never rename bb's bundled plugin ids or change plugin-visible contracts.
