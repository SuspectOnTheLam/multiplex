// Profiling probes (not benchmarks): where time and memory go inside one contestant's runtime.
// Same isolation as run.ts (fake HOME, temp data dirs, ports 48886/48887). Output: one JSON file
// per phase plus a short text summary under results/profile-<run>/.
//
//   node profile.ts <phase> [--contestant mx] [--dataset DS-A] [--keep]
//
//   tree      [--node-options "<extra flags>"] DS-A idle 60 s: process tree with phys_footprint per process, and each Node process's
//             V8 heap (node report via SIGUSR2, NODE_OPTIONS=--report-on-signal)
//   startup   DS-A cold start with --cpu-prof on every Node process: process spawn times, /health,
//             sidebar ready, host connected, all plugins settled, top functions per process
//   stream    DS-F (4 x stream:2000:10 on the fake provider) with --cpu-prof; CPU per process and top
//             functions inside the streaming window only
//   timeline  DS-B: 1 cold + 20 warm timeline pages with --cpu-prof; server functions in the window
//   git       DS-C3: bb--git files + diff RPCs with --cpu-prof and git trace2 (every git process)
//   watcher   DS-C1 worktree: idle CPU, then 200 file writes; git processes and CPU per process
//
// --no-prof skips --cpu-prof (the sampler costs ~40 ms/s per process), for clean CPU numbers.
//
// NODE_OPTIONS reaches every Node child (launcher, server, host daemon, watcher child, plugin
// workers, bridges). Electron-as-Node (stock bb.app) may ignore NODE_OPTIONS (fuse), so the CPU
// and heap phases are meant for source runtimes (mx, bb-src).
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { execFileSync } from "node:child_process";
import { join } from "node:path";
import {
  DATA,
  RESULTS,
  ensureFakeHome,
  hr,
  log,
  parseArgs,
  runId,
  sh,
  shOk,
  sleep,
} from "./lib/common.ts";
import {
  SERVER_URL,
  proctree,
  start,
  type ContestantId,
  type Instance,
} from "./lib/contestants.ts";
import {
  addRepo,
  bbJson,
  echoThread,
  installEcho,
  plugins,
  waitEnv,
} from "./lib/bbapi.ts";
import { manifest, prepareDataDir, prepareRepo } from "./lib/datasets.ts";

const { cmd, opts } = parseArgs(process.argv.slice(2));
const C = String(opts.contestant ?? "mx") as ContestantId;
const RID = runId();
const OUT = join(RESULTS, `profile-${RID}`);
const RUN = join(DATA, "r", `profile-${RID}`);
const MB = 1048576;

// ------------------------------------------------------------------ helpers

/** monotonic offset between V8 profile timestamps (us) and process.hrtime (ms) */
function calibrate(): number {
  const dir = join(RUN, "calib");
  mkdirSync(dir, { recursive: true });
  const t0 = hr();
  execFileSync(process.execPath, ["-e", "0"], {
    env: { ...process.env, NODE_OPTIONS: `--cpu-prof --cpu-prof-dir=${dir}` },
  });
  const f = readdirSync(dir).find((x) => x.endsWith(".cpuprofile"))!;
  const p = JSON.parse(readFileSync(join(dir, f), "utf8"));
  return p.startTime / 1000 - t0; // profile_ms = hr_ms + offset (+ a few ms of node boot)
}

function cmdlines(): Map<number, string> {
  const m = new Map<number, string>();
  for (const l of sh("ps", ["-Ao", "pid=,command="]).split("\n")) {
    const mm = l.trim().match(/^(\d+)\s+(.*)$/);
    if (mm) m.set(Number(mm[1]), mm[2]);
  }
  return m;
}

function role(cmd: string): string {
  const c = cmd ?? "";
  if (/bb-plugin-host-worker/.test(c)) {
    const id = c.match(/host\.mjs (\S+)/)?.[1];
    return `plugin-worker${id ? `:${id}` : ""}`;
  }
  if (/bb-provider-bridge-worker/.test(c)) {
    const id = c.match(/(?:host|server)\.m?js (\S+)/)?.[1];
    return `provider-bridge${id ? `:${id}` : ""}`;
  }
  if (/parcel-watcher-child/.test(c)) return "watcher-child";
  if (/bb-app\.js start/.test(c)) return "launcher";
  if (/host-daemon|daemon-bundle/.test(c)) return "host-daemon";
  if (/apps\/server|server\/dist|start-server|bb-server/.test(c))
    return "server";
  if (/bb-app\.js/.test(c)) return "launcher";
  if (/(^|\/)git( |$)/.test(c)) return "git";
  if (/zsh|bash|(^|\/)sh /.test(c)) return "shell";
  return c.split(" ")[0].split("/").pop() ?? "?";
}

interface Prof {
  file: string;
  pid: number;
  nodes: any[];
  samples: number[];
  timeDeltas: number[];
  startTime: number;
  endTime: number;
}
function loadProfiles(dir: string): Prof[] {
  if (!existsSync(dir)) return [];
  return readdirSync(dir)
    .filter((f) => f.endsWith(".cpuprofile"))
    .map((f) => {
      const p = JSON.parse(readFileSync(join(dir, f), "utf8"));
      return {
        file: f,
        pid: Number(f.split(".")[3]),
        nodes: p.nodes,
        samples: p.samples,
        timeDeltas: p.timeDeltas,
        startTime: p.startTime,
        endTime: p.endTime,
      };
    });
}

const shortUrl = (u: string) =>
  !u
    ? ""
    : u
        .replace(/^file:\/\//, "")
        .replace(/.*\/node_modules\/(\.pnpm\/)?/, "nm:")
        .replace(/.*\/(apps|packages|plugins)\//, "$1/")
        .replace(/.*\/data\.noindex\//, "data:");

/** summarise samples inside [from, to] (profile us; undefined = whole profile) */
function summarise(p: Prof, from?: number, to?: number, top = 25) {
  const byId = new Map<number, any>();
  const parent = new Map<number, number>();
  for (const n of p.nodes) {
    byId.set(n.id, n);
    for (const c of n.children ?? []) parent.set(c, n.id);
  }
  const self = new Map<string, number>();
  const incl = new Map<string, number>();
  const byUrl = new Map<string, number>();
  let total = 0,
    t = p.startTime;
  const key = (n: any) =>
    `${n.callFrame.functionName || "(anon)"} ${shortUrl(n.callFrame.url)}${n.callFrame.url ? ":" + (n.callFrame.lineNumber + 1) : ""}`;
  for (let i = 0; i < p.samples.length; i++) {
    t += p.timeDeltas[i];
    const dt = (p.timeDeltas[i + 1] ?? 0) / 1000; // ms
    if (from !== undefined && t < from) continue;
    if (to !== undefined && t > to) continue;
    const n = byId.get(p.samples[i]);
    if (!n) continue;
    const name = n.callFrame.functionName;
    if (name === "(idle)") continue;
    total += dt;
    const k = key(n);
    self.set(k, (self.get(k) ?? 0) + dt);
    const u = shortUrl(n.callFrame.url) || name || "(native)";
    byUrl.set(u, (byUrl.get(u) ?? 0) + dt);
    const seen = new Set<string>();
    for (let id: number | undefined = n.id; id !== undefined; id = parent.get(id)) {
      const kk = key(byId.get(id));
      if (seen.has(kk)) continue;
      seen.add(kk);
      incl.set(kk, (incl.get(kk) ?? 0) + dt);
    }
  }
  const topOf = (m: Map<string, number>, n = top) =>
    [...m.entries()]
      .sort((a, b) => b[1] - a[1])
      .slice(0, n)
      .map(([k, v]) => ({ fn: k, ms: +v.toFixed(1), pct: +((100 * v) / (total || 1)).toFixed(1) }));
  return {
    busyMs: +total.toFixed(1),
    gcMs: +(self.get("(garbage collector) ") ?? 0).toFixed(1),
    self: topOf(self),
    inclusive: topOf(
      new Map([...incl].filter(([k]) => !/^\((root|program)\)/.test(k))),
      top,
    ),
    files: topOf(byUrl, 15),
  };
}

function summariseAll(
  dir: string,
  roles: Map<number, string>,
  win?: [number, number],
) {
  return loadProfiles(dir)
    .map((p) => ({
      pid: p.pid,
      role: roles.get(p.pid) ?? "?",
      ...summarise(p, win?.[0], win?.[1]),
    }))
    .sort((a, b) => b.busyMs - a.busyMs);
}

function printSummary(title: string, sums: any[], fns = 12) {
  const lines = [`## ${title}`];
  for (const s of sums) {
    if (s.busyMs < 5) continue;
    lines.push(
      `\n### pid ${s.pid} ${s.role}: busy ${s.busyMs} ms (GC ${s.gcMs} ms)`,
    );
    lines.push("self:");
    for (const f of s.self.slice(0, fns))
      lines.push(`  ${String(f.ms).padStart(9)} ms ${String(f.pct).padStart(5)}%  ${f.fn}`);
    lines.push("inclusive:");
    for (const f of s.inclusive.slice(0, fns))
      lines.push(`  ${String(f.ms).padStart(9)} ms ${String(f.pct).padStart(5)}%  ${f.fn}`);
    lines.push("files (self):");
    for (const f of s.files.slice(0, 8))
      lines.push(`  ${String(f.ms).padStart(9)} ms ${String(f.pct).padStart(5)}%  ${f.fn}`);
  }
  return lines.join("\n");
}

/** pid -> role for every process we have seen (polled during the run) */
class Roles {
  m = new Map<number, string>();
  first = new Map<number, { role: string; t: number; cmd: string }>();
  timer: ReturnType<typeof setInterval> | null = null;
  snap(rootPid: number, t0 = 0) {
    const tree = proctree(rootPid, false).processes;
    const cl = cmdlines();
    for (const p of tree) {
      if (this.m.has(p.pid)) continue;
      const c = cl.get(p.pid) ?? p.name;
      const r = role(c);
      this.m.set(p.pid, r);
      this.first.set(p.pid, { role: r, t: +(hr() - t0).toFixed(0), cmd: c.slice(0, 300) });
    }
  }
}

function writeOut(name: string, data: unknown, text?: string) {
  mkdirSync(OUT, { recursive: true });
  writeFileSync(join(OUT, `${name}.json`), JSON.stringify(data, null, 1));
  if (text) writeFileSync(join(OUT, `${name}.txt`), text);
  log(`wrote ${join(OUT, name)}.{json${text ? ",txt" : ""}}`);
}

function nodeOpts(dir: string, extra = ""): Record<string, string> {
  mkdirSync(dir, { recursive: true });
  if (opts["no-prof"]) return {};
  return {
    NODE_OPTIONS: `--cpu-prof --cpu-prof-dir=${dir} --cpu-prof-interval=500 ${extra}`.trim(),
  };
}

/** a fake HOME whose git config sends a trace2 line for every git process to `dir` */
function traceHome(dir: string): string {
  const home = join(RUN, "home-trace");
  mkdirSync(home, { recursive: true });
  mkdirSync(dir, { recursive: true });
  const base = readFileSync(join(ensureFakeHome(), ".gitconfig"), "utf8");
  writeFileSync(
    join(home, ".gitconfig"),
    `${base}[trace2]\n\teventTarget = ${dir}\n\teventBrief = false\n`,
  );
  // share the plugin toolchain cache of the normal fake home
  for (const e of readdirSync(ensureFakeHome()))
    if (e !== ".gitconfig" && !existsSync(join(home, e)))
      shOk("ln", ["-s", join(ensureFakeHome(), e), join(home, e)]);
  return home;
}

/** git trace2 event files -> per-subcommand counts and wall time */
function gitTrace(dir: string, win?: [number, number]) {
  const procs: { argv: string[]; start: number; ms: number }[] = [];
  if (!existsSync(dir)) return { count: 0, bySub: [] as any[], procs };
  for (const f of readdirSync(dir)) {
    let argv: string[] = [],
      start = NaN,
      ms = NaN;
    for (const l of readFileSync(join(dir, f), "utf8").split("\n")) {
      if (!l) continue;
      try {
        const j = JSON.parse(l);
        if (j.event === "start") {
          argv = j.argv;
          start = Date.parse(j.time);
        }
        if (j.event === "exit" || j.event === "atexit")
          ms = Math.max(Number.isFinite(ms) ? ms : 0, j.t_abs * 1000);
      } catch {}
    }
    if (!argv.length) continue;
    if (win && (start < win[0] || start > win[1])) continue;
    procs.push({ argv, start, ms });
  }
  const by = new Map<string, { n: number; ms: number; max: number }>();
  for (const p of procs) {
    const sub = p.argv.slice(1).filter((a) => !a.startsWith("-") && !a.includes("="))[0] ?? "?";
    const k = sub === "status" || sub === "diff" || sub === "ls-files" || sub === "check-ignore"
      ? `${sub} ${p.argv.filter((a) => a.startsWith("--")).slice(0, 3).join(" ")}`
      : sub;
    const e = by.get(k) ?? { n: 0, ms: 0, max: 0 };
    e.n++;
    e.ms += p.ms || 0;
    e.max = Math.max(e.max, p.ms || 0);
    by.set(k, e);
  }
  // peak concurrency
  const ev = procs.flatMap((p) => [
    [p.start, 1],
    [p.start + (p.ms || 0), -1],
  ]).sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  let cur = 0,
    peak = 0;
  for (const [, d] of ev) peak = Math.max(peak, (cur += d));
  return {
    count: procs.length,
    totalMs: +procs.reduce((a, p) => a + (p.ms || 0), 0).toFixed(0),
    peakConcurrency: peak,
    bySub: [...by.entries()]
      .sort((a, b) => b[1].ms - a[1].ms)
      .map(([k, v]) => ({ sub: k, n: v.n, ms: +v.ms.toFixed(0), maxMs: +v.max.toFixed(0) })),
    procs,
  };
}

function cpuSnap(inst: Instance) {
  return new Map(
    proctree(inst.rootPid, true).processes.map((p) => [p.pid, p] as const),
  );
}
function cpuDelta(a: Map<number, any>, b: Map<number, any>, roles: Roles) {
  const by = new Map<string, number>();
  for (const [pid, p] of b) {
    const d = (p.cpuNs - (a.get(pid)?.cpuNs ?? 0)) / 1e6;
    const r = roles.m.get(pid) ?? role(p.name);
    by.set(r, (by.get(r) ?? 0) + d);
  }
  return Object.fromEntries(
    [...by.entries()].sort((x, y) => y[1] - x[1]).map(([k, v]) => [k, +v.toFixed(0)]),
  );
}

async function settledPlugins(inst: Instance, timeoutMs = 120_000) {
  const t0 = hr();
  for (;;) {
    const ps = await plugins(inst).catch(() => []);
    if (
      ps.length &&
      ps.every((p: any) => !["starting", "installing", "building", "pending", "loading"].includes(p.status))
    )
      return { ms: hr() - t0, n: ps.length };
    if (hr() - t0 > timeoutMs) return { ms: NaN, n: ps.length };
    await sleep(25);
  }
}

async function stopAndWait(inst: Instance) {
  const r = await inst.stop();
  await sleep(1500); // profiles are written at exit
  return r;
}

// ------------------------------------------------------------------ phases

async function phaseTree() {
  const ds = String(opts.dataset ?? "DS-A");
  const repDir = join(RUN, "reports");
  mkdirSync(repDir, { recursive: true });
  const dir = await prepareDataDir(C, ds, join(RUN, "d"));
  const inst = await start(C, dir, {
    waitHost: true,
    env: {
      NODE_OPTIONS: `--report-on-signal --report-dir=${repDir} --report-compact ${opts["node-options"] ?? ""}`.trim(),
    },
  });
  const roles = new Roles();
  roles.snap(inst.rootPid);
  const idle = Number(opts["idle-s"] ?? 60);
  await sleep(idle * 1000);
  roles.snap(inst.rootPid);
  const t = proctree(inst.rootPid, true);
  const cl = cmdlines();
  const nodePids = t.processes
    .filter((p) => /node|bb$|Electron|Multiplex/.test(p.name) && !/(^|\/)(git|zsh|sh|bash)$/.test(p.name))
    .map((p) => p.pid);
  for (const pid of nodePids) {
    try {
      process.kill(pid, "SIGUSR2");
    } catch {}
  }
  await sleep(4000);
  const heaps = new Map<number, any>();
  for (const f of readdirSync(repDir)) {
    try {
      const r = JSON.parse(readFileSync(join(repDir, f), "utf8"));
      const h = r.javascriptHeap;
      heaps.set(Number(r.header.processId), {
        heapTotalMb: +(h.totalMemory / MB).toFixed(1),
        heapUsedMb: +(h.usedMemory / MB).toFixed(1),
        externalMb: +((h.externalMemory ?? 0) / MB).toFixed(1),
        mallocMb: +((h.mallocedMemory ?? 0) / MB).toFixed(1),
        rssMb: +(r.resourceUsage.rss / MB).toFixed(1),
        workers: (r.workers ?? []).map((w: any) => ({
          heapTotalMb: +(w.javascriptHeap?.totalMemory / MB).toFixed(1),
          heapUsedMb: +(w.javascriptHeap?.usedMemory / MB).toFixed(1),
        })),
        node: r.header.nodejsVersion,
        spaces: Object.fromEntries(
          (h.heapSpaces ? Object.entries(h.heapSpaces) : []).map(([k, v]: any) => [
            k,
            +(v.memorySize / MB).toFixed(1),
          ]),
        ),
      });
    } catch {}
  }
  const rows = t.processes
    .map((p) => ({
      pid: p.pid,
      ppid: p.ppid,
      role: roles.m.get(p.pid) ?? role(cl.get(p.pid) ?? p.name),
      footprintMb: +(p.physFootprint / MB).toFixed(1),
      residentMb: +(p.resident / MB).toFixed(1),
      cpuS: +(p.cpuNs / 1e9).toFixed(2),
      via: p.via,
      heap: heaps.get(p.pid) ?? null,
      cmd: (cl.get(p.pid) ?? p.name).slice(0, 800),
    }))
    .sort((a, b) => b.footprintMb - a.footprintMb);
  const totalHeap = rows.reduce((a, r) => a + (r.heap?.heapTotalMb ?? 0), 0);
  const text = [
    `# ${C} ${ds} idle ${idle}s: ${t.count} processes, footprint ${(t.physFootprint / MB).toFixed(0)} MB, V8 heaps (main isolates) ${totalHeap.toFixed(0)} MB in ${heaps.size} reports`,
    "pid    role                               footprint  resident  heapTot heapUsed  ext  cpu_s",
    ...rows.map(
      (r) =>
        `${String(r.pid).padEnd(6)} ${r.role.padEnd(34)} ${String(r.footprintMb).padStart(8)} ${String(r.residentMb).padStart(9)} ${String(r.heap?.heapTotalMb ?? "-").padStart(8)} ${String(r.heap?.heapUsedMb ?? "-").padStart(8)} ${String(r.heap?.externalMb ?? "-").padStart(4)} ${String(r.cpuS).padStart(6)}`,
    ),
  ].join("\n");
  console.log(text);
  writeOut(`tree-${C}-${ds}`, { contestant: C, dataset: ds, idle, nodeOptions: opts["node-options"] ?? null, total: { footprintMb: t.physFootprint / MB, count: t.count, heapTotalMb: totalHeap }, rows }, text);
  await stopAndWait(inst);
}

async function phaseStartup() {
  const ds = String(opts.dataset ?? "DS-A");
  const prof = join(RUN, "cpu-startup");
  const off = calibrate();
  const dir = await prepareDataDir(C, ds, join(RUN, "d"));
  const roles = new Roles();
  let polling = true;
  const t0 = hr();
  let root = 0;
  const poller = (async () => {
    while (polling) {
      if (!root) {
        const r = shOk("pgrep", ["-f", `start --data-dir ${dir}`]).out.trim().split("\n")[0];
        if (r) root = Number(r);
      }
      if (root) roles.snap(root, t0);
      await sleep(30);
    }
  })();
  const inst = await start(C, dir, { waitHost: true, env: nodeOpts(prof) });
  const pl = await settledPlugins(inst);
  const tSettled = hr() - t0;
  await sleep(3000);
  polling = false;
  await poller;
  // log-derived marks
  const logs = join(dir, "logs");
  const logFiles = existsSync(logs) ? readdirSync(logs) : [];
  await stopAndWait(inst);
  const marks = {
    healthMs: +(inst.t.health - inst.t.exec).toFixed(0),
    readyMs: +(inst.t.ready - inst.t.exec).toFixed(0),
    hostMs: +(inst.t.host! - inst.t.exec).toFixed(0),
    pluginsSettledMs: +tSettled.toFixed(0),
    plugins: pl.n,
  };
  const spawns = [...roles.first.entries()]
    .map(([pid, v]) => ({ pid, ...v }))
    .sort((a, b) => a.t - b.t);
  const win: [number, number] = [(t0 + off) * 1000, (t0 + tSettled + off) * 1000];
  const sums = summariseAll(prof, roles.m, win);
  const sumsExit = summariseAll(prof, roles.m, [(t0 + tSettled + 3000 + off) * 1000, Infinity]);
  const text = [
    `# ${C} ${ds} cold start with --cpu-prof (profiling adds overhead; read ratios, not absolutes)`,
    JSON.stringify(marks),
    "process first seen (ms after exec):",
    ...spawns.map((s) => `  ${String(s.t).padStart(6)}  ${s.pid} ${s.role}`),
    `logs: ${logFiles.join(", ")}`,
    printSummary("CPU profiles, exec -> all plugins settled", sums),
    printSummary("CPU profiles, shutdown (SIGTERM -> exit)", sumsExit.slice(0, 2), 6),
  ].join("\n");
  console.log(text.slice(0, 6000));
  writeOut(`startup-${C}-${ds}`, { marks, spawns, sums, sumsExit }, text);
}

async function phaseStream() {
  const N = Number(opts.streams ?? 4),
    chunks = Number(opts.chunks ?? 2000),
    every = Number(opts["interval-ms"] ?? 10);
  const prof = join(RUN, "cpu-stream");
  const off = calibrate();
  const repo = join(RUN, "repo-f");
  sh("/bin/sh", [
    "-c",
    `mkdir -p "$0" && cd "$0" && git init -q --initial-branch=main && printf 'x\\n' > a.txt && git add a.txt && git -c user.name=b -c user.email=b@x.invalid commit -q -m init`,
    repo,
  ]);
  const dir = await prepareDataDir(C, "DS-0", join(RUN, "d"));
  const inst = await start(C, dir, { waitHost: true, env: nodeOpts(prof) });
  await installEcho({ url: inst.url, id: C });
  const { projectId, envId } = await addRepo(inst, repo, "dsf");
  const ids: string[] = [];
  for (let i = 0; i < N; i++)
    ids.push(await echoThread(inst, projectId, envId, `stream ${i}`, true));
  await sleep(2000);
  const roles = new Roles();
  roles.snap(inst.rootPid);
  const c0 = cpuSnap(inst);
  const tA = hr();
  await Promise.all(
    ids.map((id) =>
      bbJson(inst, "POST", `/threads/${id}/send`, {
        input: [{ type: "text", text: `stream:${chunks}:${every}`, mentions: [] }],
        mode: "auto",
      }),
    ),
  );
  const seen = new Set<string>(),
    done = new Set<string>();
  while (done.size < ids.length) {
    const st = await Promise.all(
      ids.map(async (id) => (await bbJson(inst, "GET", `/threads/${id}`)).status),
    );
    st.forEach((x, i) => {
      if (x !== "idle") seen.add(ids[i]);
      else if (seen.has(ids[i]) || hr() - tA > 5000) done.add(ids[i]);
    });
    roles.snap(inst.rootPid);
    await sleep(200);
  }
  const tB = hr();
  const c1 = cpuSnap(inst);
  const cpu = cpuDelta(c0, c1, roles);
  const evCount = Number(
    shOk("sqlite3", [join(dir, "bb.db"), "select count(*) from events"]).out.trim() || NaN,
  );
  await stopAndWait(inst);
  const win: [number, number] = [(tA + off) * 1000, (tB + off) * 1000];
  const sums = summariseAll(prof, roles.m, win);
  const text = [
    `# ${C} DS-F ${N} x stream:${chunks}:${every}: wall ${((tB - tA) / 1000).toFixed(1)} s; events rows after: ${evCount}`,
    `CPU ms by role in the window (proctree): ${JSON.stringify(cpu)}`,
    printSummary("CPU profiles inside the streaming window", sums, 18),
  ].join("\n");
  console.log(text.slice(0, 8000));
  writeOut(`stream-${C}`, { wallMs: tB - tA, cpuByRole: cpu, sums }, text);
}

async function phaseTimeline() {
  const ds = String(opts.dataset ?? "DS-B");
  const prof = join(RUN, "cpu-timeline");
  const off = calibrate();
  const dir = await prepareDataDir(C, ds, join(RUN, "d"));
  const inst = await start(C, dir, { env: nodeOpts(prof) });
  const roles = new Roles();
  roles.snap(inst.rootPid);
  await sleep(3000);
  const tid = manifest(C, ds)?.result?.threadId;
  const url = `${SERVER_URL}/api/v1/threads/${tid}/timeline?deferContent=true&segmentLimit=20`;
  const tA = hr();
  const ms: number[] = [];
  let bytes = 0;
  for (let i = 0; i <= Number(opts.calls ?? 20); i++) {
    const t = hr();
    const r = await fetch(url);
    bytes = (await r.arrayBuffer()).byteLength;
    ms.push(+(hr() - t).toFixed(2));
  }
  const tB = hr();
  // older pages: walk back 10 pages from the newest (scroll-up cost)
  const tC = hr();
  const pages: number[] = [];
  let before: string | undefined;
  for (let i = 0; i < 10; i++) {
    const t = hr();
    const j: any = await (
      await fetch(`${url}${before ? `&before=${encodeURIComponent(before)}` : ""}`)
    ).json();
    pages.push(+(hr() - t).toFixed(2));
    before = j?.pageInfo?.olderCursor ?? j?.olderCursor ?? j?.cursor?.older;
    if (!before) break;
  }
  const tD = hr();
  await stopAndWait(inst);
  const sums = summariseAll(prof, roles.m, [(tA + off) * 1000, (tB + off) * 1000]);
  const sumsOlder = summariseAll(prof, roles.m, [(tC + off) * 1000, (tD + off) * 1000]);
  const text = [
    `# ${C} ${ds} timeline: cold ${ms[0]} ms, warm ${JSON.stringify(ms.slice(1))}, ${bytes} bytes; older pages ${JSON.stringify(pages)}`,
    printSummary("newest page x21", sums.slice(0, 1), 20),
    printSummary("older pages", sumsOlder.slice(0, 1), 12),
  ].join("\n");
  console.log(text.slice(0, 6000));
  writeOut(`timeline-${C}-${ds}`, { ms, pages, bytes, sums, sumsOlder }, text);
}

async function phaseGit() {
  const ds = String(opts.dataset ?? "DS-C3");
  const prof = join(RUN, "cpu-git");
  const trace = join(RUN, "trace2-git");
  const off = calibrate();
  const repo = await prepareRepo(ds, join(RUN, "repo"));
  shOk("git", ["-C", repo, "update-index", "-q", "--refresh"]);
  const dir = await prepareDataDir(C, "DS-0", join(RUN, "d"));
  const home = traceHome(trace);
  const inst = await start(C, dir, { waitHost: true, env: { ...nodeOpts(prof), HOME: home } });
  const roles = new Roles();
  roles.snap(inst.rootPid);
  const wallA0 = Date.now();
  const { envId } = await addRepo(inst, repo, "bigdiff");
  roles.snap(inst.rootPid);
  await sleep(5000); // let the post-open refreshes settle
  const wallA1 = Date.now();
  const call = async (method: string, body: object) => {
    const t = hr();
    const r = await fetch(`${SERVER_URL}/api/v1/plugins/bb--git/rpc/${method}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(body),
    });
    const text = await r.text();
    return { ms: +(hr() - t).toFixed(0), bytes: text.length, ok: r.ok };
  };
  const c0 = cpuSnap(inst);
  const tA = hr(),
    wA = Date.now();
  const files = await call("files", { environmentId: envId, target: { type: "uncommitted" }, ignoreWhitespace: false });
  roles.snap(inst.rootPid);
  const diff = await call("diff", { environmentId: envId, target: { type: "uncommitted" } });
  const files2 = await call("files", { environmentId: envId, target: { type: "uncommitted" }, ignoreWhitespace: false });
  const tB = hr(),
    wB = Date.now();
  const c1 = cpuSnap(inst);
  await sleep(1000);
  await stopAndWait(inst);
  const sums = summariseAll(prof, roles.m, [(tA + off) * 1000, (tB + off) * 1000]);
  const gOpen = gitTrace(trace, [wallA0, wallA1]);
  const gRpc = gitTrace(trace, [wA, wB + 50]);
  const gAll = gitTrace(trace);
  const text = [
    `# ${C} ${ds} git: files ${files.ms} ms (${files.bytes} B), diff ${diff.ms} ms (${diff.bytes} B), files again ${files2.ms} ms`,
    `CPU ms by role during RPCs: ${JSON.stringify(cpuDelta(c0, c1, roles))}`,
    `git processes: whole run ${gAll.count} (${gAll.totalMs} ms); project open + 5 s ${gOpen.count} (${gOpen.totalMs} ms, peak ${gOpen.peakConcurrency}); RPCs ${gRpc.count} (${gRpc.totalMs} ms, peak ${gRpc.peakConcurrency})`,
    "RPC window by subcommand:",
    ...gRpc.bySub.map((s: any) => `  ${String(s.n).padStart(4)} x ${String(s.ms).padStart(7)} ms (max ${s.maxMs})  ${s.sub}`),
    "project open window by subcommand:",
    ...gOpen.bySub.map((s: any) => `  ${String(s.n).padStart(4)} x ${String(s.ms).padStart(7)} ms (max ${s.maxMs})  ${s.sub}`),
    printSummary("CPU profiles during the RPCs", sums, 15),
  ].join("\n");
  console.log(text.slice(0, 8000));
  writeOut(`git-${C}-${ds}`, { files, diff, files2, gOpen: { ...gOpen, procs: undefined }, gRpc: { ...gRpc, procs: undefined }, gAll: { ...gAll, procs: undefined }, sums }, text);
}

async function phaseWatcher() {
  const ds = String(opts.dataset ?? "DS-C1");
  const prof = join(RUN, "cpu-watch");
  const trace = join(RUN, "trace2-watch");
  const off = calibrate();
  const repo = await prepareRepo(ds, join(RUN, "repo"));
  const dir = await prepareDataDir(C, "DS-0", join(RUN, "d"));
  const home = traceHome(trace);
  const inst = await start(C, dir, { waitHost: true, env: { ...nodeOpts(prof), HOME: home } });
  const { projectId } = await addRepo(inst, repo, "watch");
  const env = await bbJson(inst, "POST", "/environments", { projectId, heldBy: "user" });
  const e = await waitEnv(inst, env.id, (x) => x?.status === "ready");
  // a Diff-tab-like subscriber so git refreshes are live
  const ws = new WebSocket(`ws://127.0.0.1:${SERVER_URL.split(":").pop()}/ws`);
  await new Promise<void>((res) => (ws.onopen = () => res()));
  let msgs = 0;
  ws.onmessage = () => void msgs++;
  ws.send(
    JSON.stringify({
      type: "subscribe",
      targets: [
        { kind: "environment-detail", environmentId: env.id },
        { kind: "plugin", pluginId: "bb--git" },
        { kind: "plugin-read", pluginId: "bb--git", method: "files", read: { input: { environmentId: env.id, target: { type: "uncommitted" }, ignoreWhitespace: false } } },
      ],
    }),
  );
  await sleep(8000);
  const roles = new Roles();
  roles.snap(inst.rootPid);
  // idle window
  const i0 = cpuSnap(inst),
    wI0 = Date.now();
  await sleep(20_000);
  const i1 = cpuSnap(inst),
    wI1 = Date.now();
  // burst: 200 new files + 50 edits to tracked files over ~2 s, then 10 s to settle
  const tracked = sh("git", ["-C", e.path, "ls-files", "--", "docs/*.md"]).split("\n").filter(Boolean).slice(0, 50);
  const m0 = msgs;
  const tA = hr(),
    wA = Date.now();
  const b0 = cpuSnap(inst);
  mkdirSync(join(e.path, "bench-burst"), { recursive: true });
  for (let i = 0; i < 200; i++) {
    writeFileSync(join(e.path, "bench-burst", `f${i}.txt`), `burst ${i}\n`);
    if (i % 4 === 0 && tracked[i / 4]) appendFileSync(join(e.path, tracked[i / 4]), `\nburst ${i}\n`);
    await sleep(10);
  }
  // also churn in an ignored dir (node_modules-like): should cost nothing
  mkdirSync(join(e.path, "node_modules", "bench"), { recursive: true });
  for (let i = 0; i < 200; i++) writeFileSync(join(e.path, "node_modules", "bench", `n${i}.js`), "x\n");
  await sleep(10_000);
  roles.snap(inst.rootPid);
  const b1 = cpuSnap(inst);
  const tB = hr(),
    wB = Date.now();
  ws.close();
  await stopAndWait(inst);
  const idleCpu = cpuDelta(i0, i1, roles);
  const burstCpu = cpuDelta(b0, b1, roles);
  const gIdle = gitTrace(trace, [wI0, wI1]);
  const gBurst = gitTrace(trace, [wA, wB]);
  const sums = summariseAll(prof, roles.m, [(tA + off) * 1000, (tB + off) * 1000]);
  const text = [
    `# ${C} ${ds} worktree watcher`,
    `idle 20 s: CPU ms by role ${JSON.stringify(idleCpu)}; git processes ${gIdle.count} (${gIdle.totalMs} ms)`,
    `burst (200 new + 50 edits over ~2.5 s, 200 writes in node_modules, +10 s): CPU ms by role ${JSON.stringify(burstCpu)}; ws messages ${msgs - m0}`,
    `git processes in burst window: ${gBurst.count} (${gBurst.totalMs} ms, peak ${gBurst.peakConcurrency})`,
    ...gBurst.bySub.map((s: any) => `  ${String(s.n).padStart(4)} x ${String(s.ms).padStart(7)} ms (max ${s.maxMs})  ${s.sub}`),
    printSummary("CPU profiles during the burst", sums, 12),
  ].join("\n");
  console.log(text.slice(0, 8000));
  writeOut(`watcher-${C}-${ds}`, { idleCpu, burstCpu, gIdle: { ...gIdle, procs: undefined }, gBurst: { ...gBurst, procs: undefined }, sums }, text);
}

const PHASES: Record<string, () => Promise<void>> = {
  tree: phaseTree,
  startup: phaseStartup,
  stream: phaseStream,
  timeline: phaseTimeline,
  git: phaseGit,
  watcher: phaseWatcher,
};

const phase = PHASES[cmd ?? ""];
if (!phase) {
  console.error(`usage: node profile.ts <${Object.keys(PHASES).join("|")}> [--contestant mx] [--dataset D] [--keep]`);
  process.exit(2);
}
try {
  await phase();
} finally {
  if (!opts.keep) rmSync(RUN, { recursive: true, force: true });
}
process.exit(0);
