#!/usr/bin/env node
// Benchmark orchestrator, headless tier (H). Contestants: bb (stock), mx (this fork), bb-src (optional).
//
//   node run.ts doctor                       what is available (contestants, tools, ports, disk)
//   node run.ts list                         metrics, contestants, datasets
//   node run.ts seed [--tiny] [--datasets DS-0,DS-A,…] [--repos DS-C1,…] [--contestants bb,mx]
//   node run.ts smoke [--contestants bb,mx]  start each runtime on DS-0, probe ready, stop
//   node run.ts run --metric M1-h [--contestants bb,mx] [--dataset DS-A] [--iterations 20] [--warmup 5] …
//   node run.ts headless [--tiny] [--metrics M1-h,M3,…] [--contestants bb,mx] [--iterations N] [--warmup N]
//                                            the whole suite + a markdown report (pnpm bench:headless)
//
// Common flags: --out <jsonl>, --seed <n> (contestant order), --cooldown <s>, --quiet-load <load1>,
// --wait-quiet <s>, --keep (keep run dirs and runtime logs), plus metric options (--idle-s 60,
// --calls 20, --streams 4, --chunks 2000, --interval-ms 10, --payload p2.ansi, --trials 10, --runs 30).
//
// Interleaving: per iteration the contestants run in the next row of a Latin square built from a
// seeded random base order, so each contestant takes each slot equally often and ratios compare
// measurements taken in the same window. The environment (load, thermal state, Low Power Mode, top
// CPU consumers, free disk) is captured before and after every measurement and stored on every
// JSONL line; lines are marked noisy when load1 > --quiet-load (default 4).
import { mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import {
  DATA,
  MIN_FREE_GB,
  NODE,
  REPO,
  RESULTS,
  captureEnv,
  waitQuiet,
  checkDisk,
  harnessHash,
  latinOrder,
  log,
  parseArgs,
  runId,
  seededRandom,
  shuffle,
  sleep,
  which,
  writeResult,
} from "./lib/common.ts";
import {
  ALL_CONTESTANTS,
  DEFAULT_CONTESTANTS,
  PORT_HOST,
  PORT_SERVER,
  bbApp,
  findMxApp,
  portFree,
  runtime,
  start,
  stopAll,
  type ContestantId,
} from "./lib/contestants.ts";
import {
  TEMPLATE_IDS,
  ensureRepo,
  ensureTemplate,
  payload,
  prepareDataDir,
  queriesFor,
  tinyOf,
  REPO_FOR,
} from "./lib/datasets.ts";
import {
  METRICS,
  NOT_IMPLEMENTED,
  metricById,
  type Ctx,
} from "./metrics/index.ts";
import { tool } from "./lib/tools.ts";
import { writeReport } from "./report.ts";

const { cmd, opts } = parseArgs(process.argv.slice(2));

function contestantsFrom(
  o: Record<string, string | boolean>,
  fallback = DEFAULT_CONTESTANTS,
): ContestantId[] {
  const want = (
    o.contestants ? String(o.contestants).split(",") : fallback
  ) as ContestantId[];
  for (const c of want)
    if (!ALL_CONTESTANTS.includes(c))
      throw new Error(
        `unknown contestant ${c} (one of ${ALL_CONTESTANTS.join(", ")})`,
      );
  return want;
}
function available(cs: ContestantId[]): ContestantId[] {
  return cs.filter((c) => {
    const rt = runtime(c);
    if (!rt.available) log(`skip ${c}: ${rt.why}`);
    return rt.available;
  });
}

/** suite settings per metric for --tiny (smoke-sized data, short waits) */
const TINY_OPTS: Record<string, Record<string, string>> = {
  M3: { "idle-s": "10" },
  "M1-h": { "settle-ms": "1000" },
  M5: {},
  M6: { streams: "2", chunks: "200", "interval-ms": "10" },
  M12: { trials: "3" },
  M14: { runs: "5", "warmup-runs": "1" },
};

interface RunSpec {
  metric: string;
  dataset: string;
  contestants: ContestantId[];
  iterations: number;
  warmup: number;
  out: string;
  rid: string;
  mopts: Record<string, string | boolean>;
}

async function runMetric(s: RunSpec): Promise<void> {
  const metric = metricById(s.metric);
  if (!metric)
    throw new Error(`--metric one of ${METRICS.map((m) => m.id).join(", ")}`);
  const cooldown = Number(s.mopts.cooldown ?? 0) * 1000;
  const quietLoad = Number(s.mopts["quiet-load"] ?? 4);
  const seed = Number(s.mopts.seed ?? Date.now() % 100000);
  const base = shuffle(s.contestants, seededRandom(seed));
  log(
    `run ${s.rid}: ${metric.id} on ${s.dataset}; ${base.join(",")} (seed ${seed}); ${s.warmup} warm-up + ${s.iterations} measured -> ${s.out}`,
  );
  const builds = Object.fromEntries(
    s.contestants.map((c) => [c, runtime(c).version]),
  );
  const waitQuietS = Number(s.mopts["wait-quiet"] ?? 0);
  for (let it = 0; it < s.warmup + s.iterations; it++) {
    if (waitQuietS > 0) await waitQuiet(waitQuietS, quietLoad, log);
    const order = latinOrder(base, it);
    for (const c of order) {
      checkDisk();
      const runDir = join(
        DATA,
        "r",
        s.rid.slice(-4),
        `${metric.id}-${c}-${it}`,
      );
      mkdirSync(runDir, { recursive: true });
      const before = captureEnv("H");
      const emitted: {
        metric: string;
        value: number | null;
        unit: string;
        extra?: any;
        error?: string;
      }[] = [];
      const ctx: Ctx = {
        c,
        ds: s.dataset,
        iter: it,
        runDir,
        opts: s.mopts,
        log,
        emit: (m, value, unit, extra, error) =>
          emitted.push({ metric: m, value, unit, extra, error }),
      };
      let err: string | undefined;
      try {
        await metric.run(ctx);
      } catch (e: any) {
        err = String(e?.stack ?? e).slice(0, 3000);
        log(
          `ERROR ${metric.id}/${c}/it${it}: ${String(e?.message ?? e).slice(0, 600)}`,
        );
      } finally {
        const n = await stopAll();
        if (n) log(`stopped ${n} leftover instance(s)`);
      }
      const after = captureEnv("H");
      const noisy = before.load1 > quietLoad || after.load1 > quietLoad;
      const env = {
        host: before.host,
        macos: before.macos,
        thermalState: before.thermalState,
        thermalStateAfter: after.thermalState,
        cpuSpeedLimit: before.cpuSpeedLimit,
        lowPowerMode: before.lowPowerMode,
        load1: before.load1,
        load5: before.load5,
        load15: before.load15,
        load1After: after.load1,
        topCpu: before.topCpu,
        freeDiskGB: before.freeDiskGB,
        order: order.join(","),
        slot: order.indexOf(c),
        noisy,
      };
      if (err && emitted.length === 0)
        emitted.push({ metric: `${metric.id}.error`, value: null, unit: "" });
      for (const e of emitted) {
        writeResult(s.out, {
          run: s.rid,
          tier: "H",
          contestant: c,
          metric: e.metric,
          dataset: s.dataset,
          iteration: it - s.warmup,
          warmup: it < s.warmup,
          value:
            e.value === null || !Number.isFinite(e.value)
              ? null
              : +e.value.toFixed(3),
          unit: e.unit,
          build: { ...builds[c], harness: harnessHash() },
          env,
          extra: e.extra,
          ...(e.error || err ? { error: e.error ?? err } : {}),
        });
        log(
          `${it < s.warmup ? "(warm-up) " : ""}${c} ${e.metric} = ${e.value === null ? "null" : Number(e.value).toFixed(1)} ${e.unit}  [load1 ${before.load1}${noisy ? " NOISY" : ""}]`,
        );
      }
      if (!s.mopts.keep) {
        try {
          rmSync(runDir, {
            recursive: true,
            force: true,
            maxRetries: 5,
            retryDelay: 500,
          });
        } catch (e) {
          log(`warn: could not remove ${runDir}: ${e}`);
        }
      }
      if (cooldown) await sleep(cooldown);
    }
  }
  if (!s.mopts.keep) {
    try {
      rmSync(join(DATA, "r", s.rid.slice(-4)), {
        recursive: true,
        force: true,
        maxRetries: 5,
        retryDelay: 500,
      });
    } catch {}
  }
}

async function cmdRun() {
  const metric = metricById(String(opts.metric));
  if (!metric)
    throw new Error(`--metric one of ${METRICS.map((m) => m.id).join(", ")}`);
  const cs = available(contestantsFrom(opts));
  if (!cs.length)
    throw new Error("no contestant available (see `node run.ts doctor`)");
  const rid = runId();
  const dataset = String(
    opts.dataset ??
      (opts.tiny ? tinyOf(metric.datasets[0]) : metric.datasets[0]),
  );
  await runMetric({
    metric: metric.id,
    dataset,
    contestants: cs,
    iterations: Number(opts.iterations ?? 1),
    warmup: Number(opts.warmup ?? 0),
    out: String(opts.out ?? join(RESULTS, `run-${rid}.jsonl`)),
    rid,
    mopts: opts,
  });
}

async function cmdHeadless() {
  const tiny = !!opts.tiny;
  const cs = available(contestantsFrom(opts));
  if (!cs.length)
    throw new Error("no contestant available (see `node run.ts doctor`)");
  const ids = opts.metrics
    ? String(opts.metrics).split(",")
    : METRICS.map((m) => m.id);
  const rid = runId();
  const out = String(
    opts.out ?? join(RESULTS, `headless-${tiny ? "tiny-" : ""}${rid}.jsonl`),
  );
  const iterations = Number(opts.iterations ?? (tiny ? 1 : 20)),
    warmup = Number(opts.warmup ?? (tiny ? 0 : 5));
  log(
    `headless suite ${rid}: ${ids.join(",")} x ${cs.join(",")}; ${warmup} warm-up + ${iterations} measured${tiny ? " (tiny datasets)" : ""}`,
  );
  for (const id of ids) {
    const m = metricById(id);
    if (!m) {
      log(`skip unknown metric ${id}`);
      continue;
    }
    const dataset = String(
      opts.dataset ?? (tiny ? tinyOf(m.datasets[0]) : m.datasets[0]),
    );
    const mopts = { ...(tiny ? (TINY_OPTS[id] ?? {}) : {}), ...opts };
    try {
      await runMetric({
        metric: id,
        dataset,
        contestants: cs,
        iterations,
        warmup,
        out,
        rid,
        mopts,
      });
    } catch (e: any) {
      log(`metric ${id} aborted: ${e?.message ?? e}`);
    }
  }
  const md = writeReport(out);
  log(`results: ${out}`);
  log(`report:  ${md}`);
}

async function cmdSeed() {
  const cs = available(contestantsFrom(opts));
  const tiny = !!opts.tiny;
  const dss = opts.datasets
    ? String(opts.datasets).split(",")
    : tiny
      ? ["DS-0", "DS-A-tiny", "DS-B-tiny"]
      : (TEMPLATE_IDS as readonly string[]).filter((d) => !d.endsWith("-tiny"));
  for (const c of cs)
    for (const ds of dss) {
      checkDisk();
      await ensureTemplate(c, ds);
    }
  const repos = opts.repos
    ? String(opts.repos).split(",")
    : tiny
      ? ["DS-C1-tiny", "DS-C3-tiny"]
      : ["DS-C1", "DS-C2", "DS-C3"];
  for (const r of repos) {
    checkDisk();
    await ensureRepo(REPO_FOR[r] ?? r);
  }
  if (tiny) await queriesFor("DS-C2-tiny");
  payload(tiny ? "DS-D-tiny" : "DS-D");
  log("seed done");
}

async function cmdSmoke() {
  for (const c of available(contestantsFrom(opts))) {
    const dir = await prepareDataDir(
      c,
      String(opts.dataset ?? "DS-0"),
      join(DATA, "r", "smoke", c),
    );
    const inst = await start(c, dir, { waitHost: true });
    const s = await inst.stop();
    console.log(
      JSON.stringify({
        contestant: c,
        healthMs: +(inst.t.health - inst.t.exec).toFixed(1),
        readyMs: +(inst.t.ready - inst.t.exec).toFixed(1),
        hostMs: inst.t.host
          ? +(inst.t.host - inst.t.exec).toFixed(1)
          : undefined,
        stopMs: +s.stopMs.toFixed(1),
        killed: s.killed.length,
        version: runtime(c).version,
      }),
    );
    rmSync(dir, { recursive: true, force: true });
  }
}

async function cmdDoctor() {
  const e = captureEnv();
  const rows: [string, string][] = [];
  rows.push(["repo", REPO]);
  rows.push([
    "data dir",
    `${DATA} (${e.freeDiskGB} GB free; minimum ${MIN_FREE_GB})`,
  ]);
  rows.push([
    "node (runtimes, seeders)",
    `${NODE} ${runtime("mx").version.node ?? ""}`,
  ]);
  for (const c of ALL_CONTESTANTS) {
    const rt = runtime(c);
    rows.push([
      `contestant ${c}`,
      rt.available
        ? `ok ${JSON.stringify(rt.version)}`
        : `unavailable: ${rt.why}`,
    ]);
  }
  rows.push(["bb.app (BENCH_BB_APP)", bbApp()]);
  rows.push([
    "mx desktop app (windowed)",
    findMxApp() ??
      "not packaged (pnpm --filter @bb/desktop package, or BENCH_MX_APP)",
  ]);
  for (const t of ["proctree", "sysstate", "disclaim"]) {
    try {
      rows.push([`tool ${t}`, tool(t)]);
    } catch (err: any) {
      rows.push([
        `tool ${t}`,
        `build failed: ${String(err?.message ?? err).slice(0, 200)}`,
      ]);
    }
  }
  for (const b of ["git", "python3", "hyperfine", "swiftc"])
    rows.push([b, which(b) ?? "missing"]);
  rows.push([
    "ports",
    `${PORT_SERVER}: ${(await portFree(PORT_SERVER)) ? "free" : "BUSY"}, ${PORT_HOST}: ${(await portFree(PORT_HOST)) ? "free" : "BUSY"}`,
  ]);
  rows.push([
    "load / thermal",
    `load1 ${e.load1}, thermal ${e.thermalState}, low power ${e.lowPowerMode}`,
  ]);
  for (const [k, v] of rows) console.log(`${k.padEnd(28)} ${v}`);
}

if (cmd === "list") {
  for (const m of METRICS)
    console.log(
      `${m.id.padEnd(6)} datasets ${m.datasets.join("|")}\n       ${m.title}`,
    );
  for (const [k, v] of Object.entries(NOT_IMPLEMENTED))
    console.log(`${k.padEnd(6)} not implemented: ${v}`);
  console.log(
    `contestants: ${ALL_CONTESTANTS.join(", ")} (default ${DEFAULT_CONTESTANTS.join(",")})`,
  );
  console.log(
    `runtime datasets: ${TEMPLATE_IDS.join(", ")}; repos: ${Object.keys(REPO_FOR).join(", ")}; PTY: DS-D, DS-D-tiny; DS-F built per run`,
  );
} else if (cmd === "run") await cmdRun();
else if (cmd === "headless") await cmdHeadless();
else if (cmd === "seed") await cmdSeed();
else if (cmd === "smoke") await cmdSmoke();
else if (cmd === "doctor") await cmdDoctor();
else
  console.log(
    "usage: node run.ts doctor | list | seed | smoke | run --metric <id> | headless   (see README.md)",
  );
