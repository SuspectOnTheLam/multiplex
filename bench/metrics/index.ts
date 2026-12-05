// Headless-tier (H) metrics. Each metric runs ONE measurement for ONE contestant
// (prepare -> start -> measure -> stop) and reports values through ctx.emit();
// run.ts owns iteration, interleaving, environment capture and JSONL output.
// bb and the fork share the public API, so every metric runs the same requests
// against every contestant.
import { appendFileSync, existsSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import {
  ensureFakeHome,
  hr,
  sh,
  shOk,
  sleep,
  stats,
  which,
} from "../lib/common.ts";
import {
  addRepo,
  bbJson,
  echoThread,
  installEcho,
  plugins,
  waitEnv,
} from "../lib/bbapi.ts";
import {
  manifest,
  payload,
  prepareDataDir,
  prepareRepo,
  queriesFor,
} from "../lib/datasets.ts";
import {
  PORT_SERVER,
  SERVER_URL,
  proctree,
  runtime,
  runtimeEnv,
  start,
  type ContestantId,
  type Instance,
} from "../lib/contestants.ts";

export interface Ctx {
  c: ContestantId;
  ds: string;
  iter: number;
  runDir: string; // scratch dir for this measurement (deleted afterwards unless --keep)
  opts: Record<string, string | boolean>;
  emit(
    metric: string,
    value: number | null,
    unit: string,
    extra?: Record<string, unknown>,
    error?: string,
  ): void;
  log(msg: string): void;
}

export interface Metric {
  id: string;
  title: string;
  /** first = default; the suite runs the default only */
  datasets: string[];
  /** lower is better (false for throughput) */
  lowerIsBetter?: boolean;
  run(ctx: Ctx): Promise<void>;
}

const num = (ctx: Ctx, k: string, d: number) =>
  ctx.opts[k] !== undefined ? Number(ctx.opts[k]) : d;
const AGENT_CLI =
  /(^|\/)(claude|codex|pi|gemini|opencode|grok|cursor-agent|amp)$/;
const MB = 1048576;

async function startOn(
  ctx: Ctx,
  ds: string,
  o: Parameters<typeof start>[2] = {},
): Promise<Instance> {
  const dir = await prepareDataDir(ctx.c, ds, join(ctx.runDir, "d"));
  return start(ctx.c, dir, o);
}

/** whole-tree footprint, agent CLIs excluded (reported separately) */
function tree(inst: Instance) {
  const j = proctree(inst.rootPid, true);
  const agents = j.processes.filter((p) => AGENT_CLI.test(p.name));
  const ex = agents.reduce((a, p) => a + p.physFootprint, 0);
  return {
    ...j,
    agentFootprint: ex,
    footprintExclAgents: j.physFootprint - ex,
  };
}

function gitInitRepo(dir: string) {
  sh("/bin/sh", [
    "-c",
    `mkdir -p "$0" && cd "$0" && git init -q --initial-branch=main && printf 'x\\n' > a.txt && git add a.txt && git -c user.name=b -c user.email=b@x.invalid commit -q -m init`,
    dir,
  ]);
}

// ------------------------------------------------------------------ metrics

export const METRICS: Metric[] = [
  {
    id: "M1-h",
    title:
      "Startup, runtime only: exec -> GET /health 200 -> GET /api/v1/sidebar-bootstrap 200 (+ host daemon connected); cold (fresh clone), then warm restart on the same dir",
    datasets: ["DS-A", "DS-0"],
    async run(ctx) {
      const dir = await prepareDataDir(ctx.c, ctx.ds, join(ctx.runDir, "d"));
      const cold = await start(ctx.c, dir, { waitHost: true });
      ctx.emit("M1-h.cold.health_ms", cold.t.health - cold.t.exec, "ms");
      ctx.emit("M1-h.cold.ready_ms", cold.t.ready - cold.t.exec, "ms");
      ctx.emit("M1-h.cold.host_ms", cold.t.host! - cold.t.exec, "ms", {
        definition: "exec -> host daemon connected",
      });
      await sleep(num(ctx, "settle-ms", 5000));
      const s1 = await cold.stop();
      ctx.emit("M1-h.stop_ms", s1.stopMs, "ms", { killed: s1.killed.length });
      await sleep(num(ctx, "gap-ms", 2000));
      // waitHost: stopping while the host daemon still boots can leave it holding its port
      const warm = await start(ctx.c, dir, { waitHost: true });
      ctx.emit("M1-h.warm.health_ms", warm.t.health - warm.t.exec, "ms");
      ctx.emit("M1-h.warm.ready_ms", warm.t.ready - warm.t.exec, "ms");
      await warm.stop();
    },
  },
  {
    id: "M3",
    title:
      "Idle footprint of the whole tree (phys_footprint, children + responsible-pid attribution) N s after ready; agent CLIs excluded",
    datasets: ["DS-A", "DS-0"],
    async run(ctx) {
      const idle = num(ctx, "idle-s", 60);
      const inst = await startOn(ctx, ctx.ds, { waitHost: true });
      await sleep(idle * 1000);
      const t = tree(inst);
      const top = [...t.processes]
        .sort((a, b) => b.physFootprint - a.physFootprint)
        .slice(0, 12)
        .map((p) => ({
          pid: p.pid,
          mb: +(p.physFootprint / MB).toFixed(1),
          name: p.name.split("/").slice(-3).join("/"),
          via: p.via,
        }));
      ctx.emit("M3.idle_footprint_mb", t.footprintExclAgents / MB, "MB", {
        idleS: idle,
        processes: t.count,
        residentMb: t.resident / MB,
        agentCliMb: t.agentFootprint / MB,
        top,
      });
      ctx.emit("M3.idle_processes", t.count, "count");
      ctx.emit("M3.idle_cpu_s", t.cpuNs / 1e9, "s", {
        note: "cumulative CPU of the tree since exec (startup + idle)",
      });
      await inst.stop();
    },
  },
  {
    id: "M5-h",
    title:
      "Timeline page cost: GET /threads/:id/timeline?deferContent=true&segmentLimit=20 on the huge thread; first call (cold) then N warm",
    datasets: ["DS-B", "DS-B-tools"],
    async run(ctx) {
      const inst = await startOn(ctx, ctx.ds, {});
      const n = num(ctx, "calls", 20);
      const tid = manifest(ctx.c, ctx.ds)?.result?.threadId;
      if (!tid) throw new Error(`${ctx.ds} manifest has no threadId`);
      const url = `${SERVER_URL}/api/v1/threads/${tid}/timeline?deferContent=true&segmentLimit=${num(ctx, "segment-limit", 20)}`;
      const samples: { ms: number; bytes: number }[] = [];
      for (let i = 0; i <= n; i++) {
        const t0 = hr();
        const r = await fetch(url);
        const b = await r.arrayBuffer();
        const ms = hr() - t0;
        if (!r.ok) throw new Error(`timeline ${r.status}`);
        samples.push({ ms, bytes: b.byteLength });
      }
      ctx.emit("M5-h.cold_ms", samples[0].ms, "ms", {
        bytes: samples[0].bytes,
      });
      const st = stats(samples.slice(1).map((s) => s.ms));
      ctx.emit("M5-h.warm_median_ms", st.median, "ms", {
        n: st.n,
        p95: st.p95,
        bytes: samples[1]?.bytes,
        samples: samples.slice(1).map((s) => +s.ms.toFixed(2)),
      });
      await inst.stop();
    },
  },
  {
    id: "M6",
    title:
      "Streaming (DS-F): N threads on the fake provider each stream `stream:<chunks>:<ms>` at once; (b) tree CPU-seconds, wall time, (c) p99 latency of GET /health probed every 50 ms + stall-monitor log lines",
    datasets: ["DS-F"],
    async run(ctx) {
      const N = num(ctx, "streams", 4),
        chunks = num(ctx, "chunks", 2000),
        every = num(ctx, "interval-ms", 10);
      const prompt = `stream:${chunks}:${every}`;
      const repo = join(ctx.runDir, "repo-f");
      gitInitRepo(repo);
      const inst = await startOn(ctx, "DS-0", { waitHost: true });
      const echo = await installEcho({ url: inst.url, id: ctx.c });
      const { projectId, envId } = await addRepo(inst, repo, "dsf");
      const ids: string[] = [];
      for (let i = 0; i < N; i++)
        ids.push(
          await echoThread(inst, projectId, envId, `stream ${i}`, false),
        );
      const statusOf = async (id: string) =>
        (await bbJson(inst, "GET", `/threads/${id}`)).status;
      // the warm-up turn ("hello") must finish everywhere
      const tW = hr();
      for (;;) {
        const st = await Promise.all(ids.map(statusOf));
        if (st.every((x) => x === "idle") && hr() - tW > 500) break;
        if (hr() - tW > 120_000)
          throw new Error(`warm-up turns not idle: ${st}`);
        await sleep(250);
      }
      await sleep(2000);
      const snap = () =>
        new Map<number, number>(
          proctree(inst.rootPid, true).processes.map((p) => [p.pid, p.cpuNs]),
        );
      const s0 = snap();
      const lat: number[] = [];
      let probing = true;
      const prober = (async () => {
        while (probing) {
          const t = hr();
          try {
            const r = await fetch(`${SERVER_URL}/health`);
            await r.arrayBuffer();
            lat.push(hr() - t);
          } catch {
            lat.push(NaN);
          }
          const rest = 50 - (hr() - t);
          if (rest > 0) await sleep(rest);
        }
      })();
      const wall0 = Date.now(),
        t0 = hr();
      await Promise.all(
        ids.map((id) =>
          bbJson(inst, "POST", `/threads/${id}/send`, {
            input: [{ type: "text", text: prompt, mentions: [] }],
            mode: "auto",
          }),
        ),
      );
      const seen = new Set<string>(),
        done = new Set<string>();
      while (done.size < ids.length) {
        const st = await Promise.all(ids.map(statusOf));
        st.forEach((x, i) => {
          if (x !== "idle") seen.add(ids[i]);
          else if (seen.has(ids[i]) || hr() - t0 > 5000) done.add(ids[i]);
        });
        if (hr() - t0 > 600_000) throw new Error(`streams not done: ${st}`);
        await sleep(250);
      }
      const t1 = hr();
      probing = false;
      await prober;
      const s1 = snap();
      let cpu = 0;
      for (const [pid, ns] of s1) cpu += ns - (s0.get(pid) ?? 0);
      const tl = await (
        await fetch(
          `${SERVER_URL}/api/v1/threads/${ids[0]}/timeline?segmentLimit=3`,
        )
      ).text();
      const ok = tl.includes(`Streamed chunk ${chunks}`);
      let stallLines = 0,
        stallMaxMs = 0;
      const out = shOk("/bin/sh", [
        "-c",
        `grep -rh "Event loop stalled" "$0/logs" 2>/dev/null || true`,
        inst.dataDir,
      ]).out;
      for (const l of out.split("\n").filter(Boolean)) {
        try {
          const j = JSON.parse(l);
          if ((j.time ?? 0) >= wall0) {
            stallLines++;
            stallMaxMs = Math.max(stallMaxMs, j.maxDelayMs ?? 0);
          }
        } catch {}
      }
      const sorted = lat.filter(Number.isFinite).sort((a, b) => a - b);
      const ls = stats(sorted);
      const p99 = sorted.length
        ? sorted[
            Math.min(sorted.length - 1, Math.ceil(0.99 * sorted.length) - 1)
          ]
        : NaN;
      const extra = {
        streams: N,
        prompt,
        wallS: (t1 - t0) / 1000,
        verified: ok,
        probes: ls.n,
        probeP50: ls.median,
        probeP95: ls.p95,
        probeMax: ls.max,
        stallLogLines: stallLines,
        stallLogMaxMs: stallMaxMs,
        processes: s1.size,
        echoInstallMs: Math.round(echo.ms),
      };
      if (!ok)
        throw new Error(
          `stream content not found after the turn (${JSON.stringify(extra)})`,
        );
      ctx.emit("M6b.tree_cpu_s", cpu / 1e9, "s", extra);
      ctx.emit("M6.wall_s", (t1 - t0) / 1000, "s");
      ctx.emit("M6c.probe_p99_ms", p99, "ms");
      ctx.emit("M6c.probe_max_ms", ls.max, "ms");
      await inst.stop();
    },
  },
  {
    id: "M7-h",
    title:
      "Diff data cost on DS-C3 (uncommitted): git plugin RPC bb--git/files and bb--git/diff on a project-checkout environment",
    datasets: ["DS-C3"],
    async run(ctx) {
      const repo = await prepareRepo(ctx.ds, join(ctx.runDir, "repo"));
      // an APFS clone has new inodes/ctimes: refresh the index like a user's checkout has (not timed)
      shOk("git", ["-C", repo, "update-index", "-q", "--refresh"]);
      const inst = await startOn(ctx, "DS-0", { waitHost: true });
      const { envId } = await addRepo(inst, repo, "bigdiff");
      const call = async (method: string, body: object) => {
        const t0 = hr();
        const r = await fetch(
          `${SERVER_URL}/api/v1/plugins/bb--git/rpc/${method}`,
          {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(body),
          },
        );
        const text = await r.text();
        const ms = hr() - t0;
        if (!r.ok)
          throw new Error(`rpc ${method} ${r.status}: ${text.slice(0, 300)}`);
        return { ms, bytes: text.length, j: JSON.parse(text) };
      };
      const files = await call("files", {
        environmentId: envId,
        target: { type: "uncommitted" },
        ignoreWhitespace: false,
      });
      const nFiles = (
        files.j.result?.files ??
        files.j.files ??
        files.j.result?.repos?.[0]?.files ??
        []
      ).length;
      ctx.emit("M7-h.files_ms", files.ms, "ms", {
        bytes: files.bytes,
        files: nFiles,
      });
      const diff = await call("diff", {
        environmentId: envId,
        target: { type: "uncommitted" },
      });
      ctx.emit("M7-h.diff_ms", diff.ms, "ms", { bytes: diff.bytes });
      await inst.stop();
    },
  },
  {
    id: "M8",
    title:
      "Worktree create: POST /environments (worktree provider) -> ready, and M8b archive: DELETE -> destroyed + worktree gone. Dataset DS-C1|DS-C2[/poolN]: with /poolN a thread on the fake provider takes a worktree from a warm pool of N",
    datasets: ["DS-C1", "DS-C2"],
    async run(ctx) {
      const [dsBase, poolPart] = String(ctx.ds).split("/");
      const pool = poolPart ? Number(poolPart.replace("pool", "")) : 0;
      const repo = await prepareRepo(dsBase, join(ctx.runDir, "repo"));
      const inst = await startOn(ctx, "DS-0", { waitHost: true });
      const { projectId } = await addRepo(inst, repo, "m8");
      let poolInfo: any = { size: pool };
      const rpc = (m: string, b: object) =>
        bbJson(inst, "POST", `/plugins/environment-git-worktree/rpc/${m}`, b);
      if (pool > 0) {
        await rpc("setWarmPoolSize", { projectId, size: pool });
        const tp = hr();
        for (;;) {
          const st = await rpc("warmPoolStatus", {});
          const ps = (st.result ?? st).pools?.find(
            (x: any) => x.projectId === projectId,
          );
          const ready =
            ps?.checkouts?.reduce((a: number, c: any) => a + c.ready, 0) ?? 0;
          if (ready >= pool) {
            poolInfo = { size: pool, ready, fillMs: hr() - tp };
            break;
          }
          if (hr() - tp > 600_000)
            throw new Error(`warm pool not filled: ${JSON.stringify(ps)}`);
          await sleep(250);
        }
        await sleep(1000);
      }
      let env: any, ready: any, ms: number;
      if (poolPart) {
        // the warm pool is used when a THREAD gets a new worktree, not by POST /environments
        await installEcho({ url: inst.url, id: ctx.c });
        const t0 = hr();
        const th = await bbJson(inst, "POST", "/threads", {
          projectId,
          providerId: "scripted-echo",
          origin: "sdk",
          title: "bench m8",
          input: [{ type: "text", text: "hello", mentions: [] }],
          model: "fake-model",
          environment: {
            type: "provider",
            environmentProviderId: "git-worktree",
            machine: { type: "existing", hostId: inst.hostId },
            inputs: { branch: { kind: "default" }, folders: [] },
          },
        });
        let envId = th.environmentId ?? th.environment?.id;
        while (!envId) {
          const t = await bbJson(inst, "GET", `/threads/${th.id}`);
          envId = t.environmentId ?? t.environment?.id;
          if (hr() - t0 > 600_000) throw new Error("thread has no environment");
          if (!envId) await sleep(20);
        }
        ready = await waitEnv(inst, envId, (e) => e?.status === "ready");
        ms = hr() - t0;
        env = { id: envId };
        const st = await rpc("warmPoolStatus", {});
        const ps = (st.result ?? st).pools?.find(
          (x: any) => x.projectId === projectId,
        );
        poolInfo = {
          ...poolInfo,
          via: "thread",
          handedOff: ps?.handedOff,
          missed: ps?.missed,
        };
      } else {
        const t0 = hr();
        env = await bbJson(inst, "POST", "/environments", {
          projectId,
          heldBy: "user",
        });
        ready = await waitEnv(inst, env.id, (e) => e?.status === "ready");
        ms = hr() - t0;
      }
      ctx.emit("M8.create_ms", ms, "ms", {
        provider: ready.environmentProviderId,
        pool: poolInfo,
      });
      if (!poolPart) {
        const t1 = hr();
        await bbJson(inst, "DELETE", `/environments/${env.id}`);
        await waitEnv(
          inst,
          env.id,
          (e) => e === null || e?.status === "destroyed",
          300_000,
          false,
        );
        while (existsSync(ready.path)) {
          if (hr() - t1 > 300_000) break;
          await sleep(20);
        }
        ctx.emit("M8b.archive_ms", hr() - t1, "ms", {
          worktreeRemoved: !existsSync(ready.path),
        });
      }
      await inst.stop();
    },
  },
  {
    id: "M9a",
    title:
      "Quick-open path search on DS-C2 (queries/paths.txt): GET /environments/:id/paths?query=&limit=50; cold pass (first calls after start) then warm pass",
    datasets: ["DS-C2"],
    async run(ctx) {
      const qs = (await queriesFor(ctx.ds)).slice(0, num(ctx, "queries", 50));
      const repo = await prepareRepo(ctx.ds, join(ctx.runDir, "repo"));
      const inst = await startOn(ctx, "DS-0", { waitHost: true });
      const { envId } = await addRepo(inst, repo, "search");
      const q1 = async (q: string) => {
        const j = await bbJson(
          inst,
          "GET",
          `/environments/${envId}/paths?query=${encodeURIComponent(q)}&limit=50&includeFiles=true&includeDirectories=false`,
        );
        const arr = j.paths ?? j.results ?? j.entries ?? j;
        return (Array.isArray(arr) ? arr : [])
          .slice(0, 10)
          .map((x: any) => x.path ?? x.relativePath ?? String(x));
      };
      for (const pass of ["cold", "warm"]) {
        const ms: number[] = [];
        const top: Record<string, string[]> = {};
        for (const q of qs) {
          const t0 = hr();
          top[q] = await q1(q);
          ms.push(hr() - t0);
        }
        const st = stats(ms);
        ctx.emit(`M9a.${pass}.first_ms`, ms[0], "ms");
        ctx.emit(`M9a.${pass}.p50_ms`, st.median, "ms", { n: st.n });
        ctx.emit(`M9a.${pass}.p95_ms`, st.p95, "ms", {
          samples: ms.map((x) => +x.toFixed(2)),
          ...(pass === "warm" ? { top10: top } : {}),
        });
      }
      await inst.stop();
    },
  },
  {
    id: "M10a",
    title:
      "PTY end-to-end throughput: `cat <payload>` in a shell terminal, bytes delivered to a /ws/terminals client with acks; + tree CPU",
    datasets: ["DS-D"],
    lowerIsBetter: false,
    async run(ctx) {
      const file = payload(
        ctx.ds,
        ctx.opts.payload ? String(ctx.opts.payload) : undefined,
      );
      const size = statSync(file).size;
      const cwd = join(ctx.runDir, "cwd");
      gitInitRepo(cwd);
      const inst = await startOn(ctx, "DS-0", { waitHost: true });
      // the typed text must not contain the sentinel contiguously
      const cmd = `cat '${file}'; printf '%s%s\\n' __BENCH_ DONE__\r`;
      const SENT = Buffer.from("__BENCH_DONE__");
      let tail = Buffer.alloc(0),
        bytes = 0,
        done = false,
        t0 = 0;
      const onData = (b: Buffer) => {
        bytes += b.length;
        const t = Buffer.concat([tail, b]);
        if (t.indexOf(SENT) >= 0) done = true;
        tail = t.subarray(Math.max(0, t.length - SENT.length));
      };
      // CPU = sum over processes alive at the end of (cpu_end - cpu_start); `cat` itself exits and is not counted
      const snap = () =>
        new Map<number, number>(
          proctree(inst.rootPid, true).processes.map((p) => [p.pid, p.cpuNs]),
        );
      const term = await bbJson(inst, "POST", "/terminals", {
        cols: 120,
        rows: 40,
        target: { kind: "host_path", hostId: inst.hostId, cwd },
        start: { mode: "shell" },
      });
      const ws = new WebSocket(
        `ws://127.0.0.1:${PORT_SERVER}/ws/terminals/${term.id}?outputAcks=1`,
      );
      ws.binaryType = "arraybuffer";
      let attached = false;
      ws.onmessage = (ev) => {
        const m = JSON.parse(
          typeof ev.data === "string"
            ? ev.data
            : Buffer.from(ev.data as ArrayBuffer).toString(),
        );
        if (m.type === "attached") attached = true;
        if (m.type === "output") {
          if (t0) onData(Buffer.from(m.chunk.dataBase64, "base64"));
          ws.send(JSON.stringify({ type: "ack", nextSeq: m.chunk.seq + 1 }));
        }
      };
      const ta = hr();
      while (!attached) {
        if (hr() - ta > 60_000) throw new Error("terminal not attached");
        await sleep(10);
      }
      await sleep(1500); // let the shell print its prompt
      const s0 = snap();
      t0 = hr();
      ws.send(
        JSON.stringify({
          type: "input",
          dataBase64: Buffer.from(cmd).toString("base64"),
        }),
      );
      while (!done) {
        if (hr() - t0 > 900_000) throw new Error("PTY timeout");
        await sleep(2);
      }
      const t1 = hr();
      const s1 = snap();
      ws.close();
      let cpu = 0;
      for (const [pid, ns] of s1) cpu += ns - (s0.get(pid) ?? 0);
      const secs = (t1 - t0) / 1000;
      ctx.emit("M10a.throughput_MBps", bytes / MB / secs, "MB/s", {
        payload: file.split("/").pop(),
        payloadBytes: size,
        deliveredBytes: bytes,
        seconds: secs,
      });
      ctx.emit("M10a.tree_cpu_s", cpu / 1e9, "s", {
        note: "CPU of the contestant tree (incl. the shell) during the transfer",
      });
      await inst.stop();
    },
  },
  {
    id: "M11a",
    title:
      "Plugin load (server): exec -> every enabled plugin reports a settled status (bundled set, E0)",
    datasets: ["DS-0", "DS-A"],
    async run(ctx) {
      const inst = await startOn(ctx, ctx.ds, {});
      let list: any[] = [];
      for (;;) {
        list = await plugins(inst);
        const pending = list.filter(
          (p: any) =>
            p.enabled !== false &&
            !["running", "error", "failed", "disabled", "stopped"].includes(
              String(p.status ?? p.state ?? p.runtime?.status),
            ),
        );
        if (list.length && pending.length === 0) break;
        if (hr() - inst.t.exec > 300_000) break;
        await sleep(20);
      }
      const statuses: Record<string, number> = {};
      for (const p of list) {
        const s = String(p.status ?? p.state ?? p.runtime?.status);
        statuses[s] = (statuses[s] ?? 0) + 1;
      }
      ctx.emit("M11a.all_settled_ms", hr() - inst.t.exec, "ms", {
        plugins: list.length,
        statuses,
      });
      ctx.emit("M11a.plugins", list.length, "count", { statuses });
      await inst.stop();
    },
  },
  {
    id: "M12",
    title:
      "Git status refresh latency on a worktree of DS-C1: append to a tracked docs/*.md -> environment work-status-changed on /ws -> bb--git files invalidation -> files RPC lists it",
    datasets: ["DS-C1"],
    async run(ctx) {
      const trials = num(ctx, "trials", 10);
      const repo = await prepareRepo(ctx.ds, join(ctx.runDir, "repo"));
      const files = sh("git", ["-C", repo, "ls-files", "--", "docs/*.md"])
        .split("\n")
        .filter(Boolean)
        .slice(0, trials);
      if (files.length < trials)
        throw new Error(
          `not enough tracked docs/*.md files (${files.length} < ${trials})`,
        );
      const inst = await startOn(ctx, "DS-0", { waitHost: true });
      const evs: { t: number; kind: string }[] = [];
      const { projectId } = await addRepo(inst, repo, "m12");
      const env = await bbJson(inst, "POST", "/environments", {
        projectId,
        heldBy: "user",
      });
      const e = await waitEnv(inst, env.id, (x) => x?.status === "ready");
      const wtPath = e.path;
      const ws = new WebSocket(`ws://127.0.0.1:${PORT_SERVER}/ws`);
      await new Promise<void>((res, rej) => {
        ws.onopen = () => res();
        ws.onerror = () => rej(new Error("ws error"));
      });
      ws.onmessage = (m) => {
        const t = hr();
        let j: any;
        try {
          j = JSON.parse(String(m.data));
        } catch {
          return;
        }
        if (
          j.type === "changed" &&
          j.entity === "environment" &&
          j.id === env.id &&
          (j.changes ?? []).includes("work-status-changed")
        )
          evs.push({ t, kind: "env" });
        if (
          j.type === "changed" &&
          j.entity === "plugin" &&
          j.pluginId === "bb--git" &&
          (j.tags === null || (j.tags ?? []).includes(`files:${env.id}`))
        )
          evs.push({ t, kind: "inval" });
      };
      // plugin invalidations are delivered to plugin-read subscribers: subscribe to the Diff tab's read
      ws.send(
        JSON.stringify({
          type: "subscribe",
          targets: [
            { kind: "environment-detail", environmentId: env.id },
            { kind: "plugin", pluginId: "bb--git" },
            {
              kind: "plugin-read",
              pluginId: "bb--git",
              method: "files",
              read: {
                input: {
                  environmentId: env.id,
                  target: { type: "uncommitted" },
                  ignoreWhitespace: false,
                },
              },
            },
          ],
        }),
      );
      const refetch = async (file: string) => {
        const r = await fetch(
          `${SERVER_URL}/api/v1/plugins/bb--git/rpc/files`,
          {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({
              environmentId: env.id,
              target: { type: "uncommitted" },
              ignoreWhitespace: false,
            }),
          },
        );
        return (await r.text()).includes(file);
      };
      await refetch("__warm__");
      await sleep(3000);
      const notify: number[] = [],
        inval: number[] = [],
        visible: number[] = [];
      for (let i = 0; i < trials; i++) {
        const f = files[i];
        const n0 = evs.length;
        const t0 = hr();
        appendFileSync(join(wtPath, f), `\nbench m12 edit ${i}\n`);
        let tEv = NaN,
          tInv = NaN,
          tVis = NaN;
        while (hr() - t0 < 30_000) {
          for (const x of evs.slice(n0)) {
            if (x.kind === "env" && isNaN(tEv)) tEv = x.t - t0;
            if (x.kind === "inval" && isNaN(tInv)) tInv = x.t - t0;
          }
          if (!isNaN(tEv) && !isNaN(tInv)) break;
          await sleep(5);
        }
        while (hr() - t0 < 60_000) {
          if (await refetch(f)) {
            tVis = hr() - t0;
            break;
          }
          await sleep(20);
        }
        notify.push(tEv);
        inval.push(tInv);
        visible.push(tVis);
        await sleep(2500);
      }
      ws.close();
      const r2 = (xs: number[]) =>
        xs.map((x) => (Number.isFinite(x) ? +x.toFixed(1) : null));
      const sN = stats(notify),
        sI = stats(inval),
        sV = stats(visible);
      ctx.emit("M12.notify_ms", sN.median, "ms", {
        p95: sN.p95,
        n: sN.n,
        of: trials,
        samples: r2(notify),
        what: "environment work-status-changed on /ws",
      });
      ctx.emit("M12.invalidate_ms", sI.median, "ms", {
        p95: sI.p95,
        n: sI.n,
        samples: r2(inval),
        what: "bb--git plugin change with files:<env> tag (what the Diff tab refetches on)",
      });
      ctx.emit("M12.refresh_ms", sV.median, "ms", {
        p95: sV.p95,
        n: sV.n,
        of: trials,
        samples: r2(visible),
        what: "bb--git files RPC lists the edited file",
      });
      await inst.stop();
    },
  },
  {
    id: "M13",
    title:
      "Disk footprint: installed runtime size (packaged app, or the built dist folders for a source checkout) and data dir size after a 5 s start",
    datasets: ["DS-A"],
    async run(ctx) {
      const du = (p: string) =>
        existsSync(p) ? Number(sh("du", ["-sk", p]).split("\t")[0]) / 1024 : 0;
      const rt = runtime(ctx.c);
      ctx.emit(
        "M13.app_mb",
        rt.sizePaths.reduce((a, p) => a + du(p), 0),
        "MB",
        {
          paths: rt.sizePaths,
          from: rt.version.from,
          note:
            rt.version.from === "source checkout"
              ? "dist folders only (no Electron, no node_modules): indicative"
              : "",
        },
      );
      const inst = await startOn(ctx, ctx.ds, {});
      await sleep(5000);
      await inst.stop();
      ctx.emit("M13.data_mb", du(inst.dataDir), "MB");
    },
  },
  {
    id: "M14",
    title:
      "CLI latency: `bb status --json` of the contestant's own CLI (hyperfine -N) with its server running on the dataset",
    datasets: ["DS-A"],
    async run(ctx) {
      if (!which("hyperfine"))
        throw new Error("hyperfine not installed (brew install hyperfine)");
      const inst = await startOn(ctx, ctx.ds, { waitHost: true });
      const runs = num(ctx, "runs", 30),
        warm = num(ctx, "warmup-runs", 5);
      const rt = runtime(ctx.c);
      const q = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;
      const env = runtimeEnv(rt, inst.dataDir, {
        BB_SERVER_URL: SERVER_URL,
        HOME: ensureFakeHome(),
      });
      const envStr = Object.entries(env)
        .filter(([, v]) => v !== undefined)
        .map(([k, v]) => `${k}=${q(String(v))}`)
        .join(" ");
      const cmd = `env -i ${envStr} ${q(rt.cli.cmd)} ${rt.cli.args.map(q).join(" ")} status --json`;
      const out = join(ctx.runDir, "hyperfine.json");
      const r = shOk("hyperfine", [
        "-N",
        "--style",
        "none",
        "--warmup",
        String(warm),
        "--runs",
        String(runs),
        "--export-json",
        out,
        "--",
        cmd,
      ]);
      if (r.code !== 0) throw new Error(`hyperfine: ${r.err.slice(0, 500)}`);
      const j = JSON.parse(readFileSync(out, "utf8")).results[0];
      const wall: number[] = (
        j.measurements
          ? j.measurements.map((m: any) => m.time_wall_clock.value)
          : j.times
      ).map((x: number) => x * 1000);
      const st = stats(wall);
      const peakRss = j.measurements
        ? stats(
            j.measurements.map((m: any) => m.memory_peak_resident?.value / MB),
          ).median
        : null;
      ctx.emit("M14.status_median_ms", st.median, "ms", {
        p95: st.p95,
        min: st.min,
        max: st.max,
        runs: st.n,
        cliPeakRssMb: peakRss,
      });
      await inst.stop();
    },
  },
];

/** metrics of the plan's headless tier that are not implemented (and why) */
export const NOT_IMPLEMENTED: Record<string, string> = {
  M9b: "content search: neither stock bb nor the fork exposes a host content-search API yet (planned as a Rust addon in Wave F2); add it here when the route exists",
  M11c: "marketplace install wall time: needs the network and a pinned plugin corpus (E1 lock)",
};

export function metricById(id: string): Metric | undefined {
  return METRICS.find((m) => m.id === id);
}
