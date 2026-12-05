// Shared helpers: paths (all overridable by env), process exec, environment
// capture (load / thermal / top CPU), JSONL results, ordering, statistics.
// Runs on Node >= 22.19 (type stripping, node:sqlite); no npm dependencies.
import { execFileSync, spawnSync } from "node:child_process";
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { hostname } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { tool } from "./tools.ts";

/** bench/ */
export const BENCH = resolve(dirname(fileURLToPath(import.meta.url)), "..");
/** repository root (the fork under test); BENCH_REPO overrides */
export const REPO = resolve(process.env.BENCH_REPO ?? join(BENCH, ".."));
/** generated data (datasets, repos, payloads, run dirs, compiled tools). Spotlight skips *.noindex */
export const DATA = resolve(
  process.env.BENCH_DATA ?? join(BENCH, "data.noindex"),
);
export const RESULTS = resolve(
  process.env.BENCH_RESULTS ?? join(BENCH, "results"),
);
/** Node used to run node-based contestants (mx from source, bb from source) and seeders */
export const NODE = process.env.BENCH_NODE ?? process.execPath;
/** refuse to start a measurement below this much free disk (GB) */
export const MIN_FREE_GB = Number(process.env.BENCH_MIN_FREE_GB ?? 15);

/** Contestants run with HOME pointing here: no user shell profile, no agent CLI
 * credentials (~/.claude, ~/.codex), no user git config, no ~/.bb or ~/.multiplex. */
export const FAKE_HOME = join(DATA, "home");
export function ensureFakeHome(): string {
  mkdirSync(FAKE_HOME, { recursive: true });
  const gc = join(FAKE_HOME, ".gitconfig");
  if (!existsSync(gc))
    writeFileSync(
      gc,
      "[user]\n\tname = bench\n\temail = bench@example.invalid\n[init]\n\tdefaultBranch = main\n[advice]\n\tdetachedHead = false\n",
    );
  return FAKE_HOME;
}

export const sleep = (ms: number) =>
  new Promise<void>((r) => setTimeout(r, ms));
export const hr = () => Number(process.hrtime.bigint()) / 1e6; // monotonic ms

export function sh(
  cmd: string,
  args: string[],
  opts: {
    cwd?: string;
    env?: NodeJS.ProcessEnv;
    input?: string;
    timeout?: number;
  } = {},
): string {
  return execFileSync(cmd, args, {
    encoding: "utf8",
    maxBuffer: 256 << 20,
    stdio: ["pipe", "pipe", "pipe"],
    ...opts,
  });
}
export function shOk(
  cmd: string,
  args: string[],
  opts: { cwd?: string; env?: NodeJS.ProcessEnv } = {},
): { code: number; out: string; err: string } {
  const r = spawnSync(cmd, args, {
    encoding: "utf8",
    maxBuffer: 256 << 20,
    ...opts,
  });
  return { code: r.status ?? -1, out: r.stdout ?? "", err: r.stderr ?? "" };
}
export function which(cmd: string): string | null {
  const r = shOk("/bin/sh", ["-c", `command -v "$0"`, cmd]);
  return r.code === 0 ? r.out.trim() : null;
}

export function seededRandom(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
export function shuffle<T>(xs: T[], rnd: () => number = Math.random): T[] {
  const a = xs.slice();
  for (let i = a.length - 1; i > 0; i--) {
    const j = Math.floor(rnd() * (i + 1));
    [a[i], a[j]] = [a[j], a[i]];
  }
  return a;
}
/** Balanced order for iteration i: a rotation of a per-run random base order
 * (Latin square rows), so every contestant takes every slot equally often. */
export function latinOrder<T>(base: T[], i: number): T[] {
  const k = i % base.length;
  return base.slice(k).concat(base.slice(0, k));
}

// ---------------------------------------------------------------- env capture

export interface EnvSnapshot {
  ts: string;
  host: string;
  macos: string;
  tier: string;
  load1: number;
  load5: number;
  load15: number;
  thermalState: string | null;
  cpuSpeedLimit: number | null;
  lowPowerMode: boolean | null;
  topCpu: { pid: number; pcpu: number; comm: string }[];
  freeDiskGB: number | null;
}

let macosCache: string | null = null;
let sysstatePath: string | null | undefined;
export function captureEnv(tier = "H"): EnvSnapshot {
  const la = sh("sysctl", ["-n", "vm.loadavg"])
    .replace(/[{}]/g, "")
    .trim()
    .split(/\s+/)
    .map(Number);
  let thermalState: string | null = null,
    lowPowerMode: boolean | null = null;
  if (sysstatePath === undefined) {
    // compiled on demand (lib/tools.ts); no Swift compiler -> null fields
    try {
      sysstatePath = tool("sysstate");
    } catch {
      sysstatePath = null;
    }
  }
  if (sysstatePath) {
    try {
      const j = JSON.parse(sh(sysstatePath, []));
      thermalState = j.thermalState;
      lowPowerMode = j.lowPowerMode;
    } catch {}
  }
  let cpuSpeedLimit: number | null = null;
  try {
    const m = /CPU_Speed_Limit\s*=\s*(\d+)/.exec(sh("pmset", ["-g", "therm"]));
    cpuSpeedLimit = m ? Number(m[1]) : null;
  } catch {}
  const top = sh("ps", ["-Ao", "pcpu=,pid=,comm=", "-r"])
    .split("\n")
    .slice(0, 6)
    .filter(Boolean)
    .map((l) => {
      const m = /^\s*([\d.]+)\s+(\d+)\s+(.*)$/.exec(l)!;
      return {
        pcpu: Number(m[1]),
        pid: Number(m[2]),
        comm: m[3].split("/").pop()!.slice(0, 60),
      };
    });
  let freeDiskGB: number | null = null;
  try {
    mkdirSync(DATA, { recursive: true });
    freeDiskGB = Number(
      sh("df", ["-g", DATA]).split("\n")[1].trim().split(/\s+/)[3],
    );
  } catch {}
  macosCache ??=
    sh("sw_vers", ["-productVersion"]).trim() +
    "+" +
    sh("sw_vers", ["-buildVersion"]).trim();
  return {
    ts: new Date().toISOString(),
    host: hostname(),
    macos: macosCache,
    tier,
    load1: la[0],
    load5: la[1],
    load15: la[2],
    thermalState,
    cpuSpeedLimit,
    lowPowerMode,
    topCpu: top,
    freeDiskGB,
  };
}

/** Wait (poll every 30 s, up to maxWaitS) for load1 < target; return the snapshot either way. */
export async function waitQuiet(
  maxWaitS: number,
  target = 4,
  log = console.error,
): Promise<EnvSnapshot> {
  const t0 = Date.now();
  for (;;) {
    const e = captureEnv();
    if (e.load1 < target || (Date.now() - t0) / 1000 >= maxWaitS) return e;
    log(
      `[quiet] load1=${e.load1} >= ${target}; waiting (${Math.round((Date.now() - t0) / 1000)}/${maxWaitS} s)`,
    );
    await sleep(
      Math.max(1_000, Math.min(30_000, maxWaitS * 1000 - (Date.now() - t0))),
    );
  }
}

export function checkDisk(minGB = MIN_FREE_GB): void {
  const e = captureEnv();
  if (e.freeDiskGB !== null && e.freeDiskGB < minGB)
    throw new Error(
      `only ${e.freeDiskGB} GB free (< ${minGB} GB); refusing to continue`,
    );
}

// ---------------------------------------------------------------- build ids

let harnessCache: string | null = null;
/** sha256 (first 12) over the harness sources */
export function harnessHash(): string {
  if (harnessCache) return harnessCache;
  try {
    harnessCache = sh("/bin/sh", [
      "-c",
      "cd \"$0\" && find run.ts report.ts lib metrics seed windowed plugins queries tools -type f \\( -name '*.ts' -o -name '*.mts' -o -name '*.js' -o -name '*.cjs' -o -name '*.py' -o -name '*.txt' -o -name '*.json' -o -name '*.swift' -o -name '*.c' \\) 2>/dev/null | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256 | cut -c1-12",
      BENCH,
    ]).trim();
  } catch {
    harnessCache = "?";
  }
  return harnessCache;
}
export function gitRev(dir: string): string {
  try {
    return sh("git", ["-C", dir, "rev-parse", "--short=9", "HEAD"]).trim();
  } catch {
    return "?";
  }
}

// ---------------------------------------------------------------- results

export interface Result {
  run: string;
  phase?: number;
  tier: "H" | "W";
  contestant: string;
  metric: string;
  dataset: string;
  iteration: number;
  value: number | null;
  unit: string;
  warmup?: boolean;
  build?: Record<string, unknown>;
  env?: Record<string, unknown>;
  extra?: Record<string, unknown>;
  error?: string;
}

export function writeResult(file: string, r: Result): void {
  mkdirSync(dirname(file), { recursive: true });
  appendFileSync(file, JSON.stringify(r) + "\n");
}

export function readResults(file: string): Result[] {
  return readFileSync(file, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l));
}

export function runId(): string {
  // no ':' (bb's log roller rejects paths containing it)
  return (
    new Date()
      .toISOString()
      .replace(/\.\d+Z$/, "Z")
      .replace(/[-:]/g, "") +
    "-" +
    Math.random().toString(36).slice(2, 6)
  );
}

// ---------------------------------------------------------------- stats

export function quantile(sorted: number[], f: number): number {
  if (!sorted.length) return NaN;
  const pos = (sorted.length - 1) * f;
  const lo = Math.floor(pos);
  return (
    sorted[lo] +
    (sorted[Math.min(lo + 1, sorted.length - 1)] - sorted[lo]) * (pos - lo)
  );
}
export function stats(xs: number[]): {
  n: number;
  median: number;
  p95: number;
  min: number;
  max: number;
  iqr: number;
} {
  const a = xs.filter((x) => Number.isFinite(x)).sort((p, q) => p - q);
  const nearest = (f: number) =>
    a.length
      ? a[Math.min(a.length - 1, Math.max(0, Math.ceil(f * a.length) - 1))]
      : NaN;
  return {
    n: a.length,
    median: quantile(a, 0.5),
    p95: nearest(0.95),
    min: a[0],
    max: a[a.length - 1],
    iqr: quantile(a, 0.75) - quantile(a, 0.25),
  };
}
/** 95% bootstrap CI of median(a) / median(b) (percentile method, seeded) */
export function ratioCI(
  a: number[],
  b: number[],
  reps = 2000,
  seed = 1,
): { ratio: number; lo: number; hi: number } {
  const A = a.filter(Number.isFinite),
    B = b.filter(Number.isFinite);
  const med = (xs: number[]) =>
    quantile(
      [...xs].sort((p, q) => p - q),
      0.5,
    );
  const ratio = med(A) / med(B);
  if (A.length < 2 || B.length < 2) return { ratio, lo: NaN, hi: NaN };
  const rnd = seededRandom(seed);
  const draw = (xs: number[]) =>
    xs.map(() => xs[Math.floor(rnd() * xs.length)]);
  const rs: number[] = [];
  for (let i = 0; i < reps; i++) rs.push(med(draw(A)) / med(draw(B)));
  rs.sort((p, q) => p - q);
  return { ratio, lo: quantile(rs, 0.025), hi: quantile(rs, 0.975) };
}

export function parseArgs(argv: string[]): {
  cmd: string;
  opts: Record<string, string | boolean>;
  rest: string[];
} {
  const opts: Record<string, string | boolean> = {};
  const rest: string[] = [];
  let cmd = "";
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--") continue;
    if (!a.startsWith("--")) {
      if (!cmd) cmd = a;
      else rest.push(a);
      continue;
    }
    const k = a.slice(2);
    const eq = k.indexOf("=");
    if (eq > 0) {
      opts[k.slice(0, eq)] = k.slice(eq + 1);
      continue;
    }
    const v = argv[i + 1];
    if (v === undefined || v.startsWith("--")) opts[k] = true;
    else {
      opts[k] = v;
      i++;
    }
  }
  return { cmd, opts, rest };
}

export const log = (m: string) =>
  console.error(`[${new Date().toISOString().slice(11, 19)}] ${m}`);
