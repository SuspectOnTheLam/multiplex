# Multiplex

**The fastest IDE your agent can evolve.**

Multiplex runs coding agents in parallel, each in its own git worktree, and lets you follow, steer and review their work from one app. It is a performance-focused fork of [bb](https://github.com/get-bb/bb) by Terragon Labs (MIT), and it stays compatible with bb: every bb plugin and the bb plugin marketplace work unchanged.

> [!NOTE]
> Multiplex is in early development and has no release yet. The plan and its progress are in [`docs/multiplex/fork-plan.md`](docs/multiplex/fork-plan.md).

## How it differs from bb

- **Faster where it counts.** Hot paths (file search, the file watcher, terminals, git reads, process checks) run in a Rust add-on (`native/`), with bb's JavaScript as the fallback. Measured against stock bb in [`docs/multiplex/benchmarks.md`](docs/multiplex/benchmarks.md).
- **Fewer processes and less idle memory.** Helper processes start when used and stop when idle.
- **Its own identity.** Data in `~/.multiplex`, the `multiplex` command, separate ports, so Multiplex and bb can run side by side. Your bb data can be imported on first run (`multiplex import-bb`).
- **Bring your own AI key or subscription.** No hosted credits.
- **Anonymous usage telemetry, opt-out,** sent to Multiplex's own endpoint.

## Build from source

Requirements: Node 22 (`.nvmrc`), pnpm via corepack, and a stable Rust toolchain for the native add-on (optional: without it, bb's JavaScript paths are used).

```sh
corepack enable
pnpm install
pnpm build
```

bb's developer docs still apply: see [`docs/bb-README.md`](docs/bb-README.md) and [`docs/`](docs/). Multiplex-specific docs are in [`docs/multiplex/`](docs/multiplex/README.md).

## Upstream

Multiplex tracks bb's `main` branch; how merges work is in [`docs/multiplex/upstream.md`](docs/multiplex/upstream.md). Fixes that are not Multiplex-specific belong upstream in bb.

## License

MIT. See [`LICENSE`](LICENSE): bb's copyright notice is kept alongside the Multiplex contributors'.
