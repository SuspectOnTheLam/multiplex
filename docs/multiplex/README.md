# Multiplex docs

Multiplex is a fork of [bb](https://github.com/get-bb/bb) (MIT). These docs cover what the fork adds or changes; bb's own docs in `docs/` still apply.

| Doc | What it holds |
|---|---|
| [`adr-001-fork-bb.md`](adr-001-fork-bb.md) | Why Multiplex forks bb, and the decisions that follow |
| [`fork-plan.md`](fork-plan.md) | The plan: waves F1–F6, each a checklist, plus the status log |
| [`compat-contract.md`](compat-contract.md) | What must stay identical to bb so every bb plugin keeps working |
| [`upstream.md`](upstream.md) | How to merge upstream bb, the patch queue and conflict hot spots |
| [`benchmarks.md`](benchmarks.md) | Multiplex vs stock bb, measured with `bench/` |
| [`perf-baseline.md`](perf-baseline.md) | Where time and memory went before the performance work |

Code under `native/` and `cloud/` comes from Multiplex's earlier native app. Its comments cite specs from that era (`protocols.md`, `design.md`, `m3-parity`, `m4-plan`), which are kept private and are not in this repository.
