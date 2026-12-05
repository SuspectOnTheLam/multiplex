// Windowed tier (W) orchestrator: real, visible windows of the Electron apps (bb.app vs the
// fork's packaged desktop app), driven over CDP. Needs a logged-in GUI session with a display;
// windows appear (non-activating, floating) only while measured. Run when nobody is using the
// machine, or on a dedicated bench Mac / VM.
//
//   node windowed/run-w.ts [--steps 0,1,3,4,5,6] [--contestants bb,mx] [--cap-min 25]
//        [--reps-m1 2] [--reps-m5 2] [--mem-after-s 60] [--scroll-s 10] [--seed N]
//        [--out results/windowed-<run>.jsonl] [--tiny] [--keep]
//
// Steps:
//   0  gate: env (load, thermal, AC, display), caffeinate -d for the run only
//   1  M1 cold TTI on DS-A (landmarks painted + a composer echo <= 50 ms), M11b plugin asset timings,
//      M3 with UI (N s after TTI, first rep), then M2 warm TTI (relaunch on the same data dir and
//      Electron profile within 30 s of the clean quit)
//   3  M5a open the DS-B thread -> settled (500 ms without layout change); M5b scroll up at 3,000 px/s
//   4  M5a/M5b on DS-B-tools
//   5  M6a: 4 threads stream 2,000 stamped deltas 10 ms apart; stamp -> painted (open thread);
//      M4 (partial): tree footprint at the end of the streams
//   6  M7 DS-C3: open the Diff tab -> first card painted -> list complete; scroll 10 s
// M10b (terminal render throughput) is not implemented for Electron UIs yet.
// Order: per step and rep, contestants run in a seeded random order. Hard wall-clock cap: a step
// that does not fit the remaining budget is skipped; a timer kills everything we started at the cap.
// Prepare templates first: node windowed/prepare-data.ts [--tiny]
import { spawn } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import {
  DATA,
  RESULTS,
  captureEnv,
  checkDisk,
  harnessHash,
  hr,
  parseArgs,
  runId,
  sh,
  sleep,
  writeResult,
  type Result,
} from "../lib/common.ts";
import { tinyOf } from "../lib/datasets.ts";
import { writeReport } from "../report.ts";
import {
  OWN_ROOTS,
  PORTS,
  SERVER_URL,
  cloneTemplate,
  frontApp,
  killOwn,
  launchElectron,
  wApp,
  wuiDir,
  type UiInstance,
  type WId,
} from "./lib-w.ts";
import { mxAppProvenance, portFree } from "../lib/contestants.ts";

const { opts } = parseArgs(process.argv.slice(2));
const STEPS = new Set(
  String(opts.steps ?? "0,1,3,4,5,6")
    .split(",")
    .map(Number),
);
const CONTESTANTS = String(opts.contestants ?? "bb,mx").split(",") as WId[];
const CAP_MS = Number(opts["cap-min"] ?? 25) * 60_000;
const REPS_M1 = Number(opts["reps-m1"] ?? 2),
  REPS_M5 = Number(opts["reps-m5"] ?? 2);
const MEM_AFTER_S = Number(opts["mem-after-s"] ?? 60);
const SCROLL_S = Number(opts["scroll-s"] ?? 10);
const TINY = !!opts.tiny;
const KEEP = !!opts.keep;
let seed = Number(opts.seed ?? Date.now() % 100000);
const rnd = () => {
  seed = (seed * 1103515245 + 12345) % 2147483648;
  return seed / 2147483648;
};
const RUN = runId() + "-w";
const OUT = String(
  opts.out ?? join(RESULTS, `windowed-${TINY ? "tiny-" : ""}${RUN}.jsonl`),
);
const T_START = Date.now();
const DEADLINE = T_START + CAP_MS;
const WORK = join(DATA, "w", RUN);
mkdirSync(WORK, { recursive: true });
const log = (...a: unknown[]) =>
  console.error(`[w ${((Date.now() - T_START) / 1000).toFixed(0)}s]`, ...a);

const capTimer = setTimeout(() => {
  log(`HARD CAP ${CAP_MS / 60000} min reached: killing own processes`);
  finalTeardown();
  process.exit(3);
}, CAP_MS);
capTimer.unref();
const remaining = () => DEADLINE - Date.now();
const fits = (ms: number) => remaining() > ms + 30_000;

// ------------------------------------------------------------------ results
let lastEnv: any = null;
const envW = (extra: Record<string, unknown> = {}) => ({
  ...captureEnv("W"),
  frontApp: frontApp(),
  ...extra,
});
function emit(
  c: WId,
  metric: string,
  dataset: string,
  iteration: number,
  value: number | null,
  unit: string,
  extra: Record<string, unknown> = {},
  error?: string,
) {
  const r: Result = {
    run: RUN,
    tier: "W",
    contestant: c,
    metric,
    dataset,
    iteration,
    value:
      value === null || value === undefined || !Number.isFinite(value)
        ? null
        : Math.round(value * 100) / 100,
    unit,
    extra,
    env: { ...(lastEnv ?? {}) },
    build: {
      app: wApp(c).app,
      version: wApp(c).version,
      ...(c === "mx" && wApp(c).app ? mxAppProvenance(wApp(c).app!) : {}),
      harness: harnessHash(),
    },
  };
  if (error) r.error = error;
  writeResult(OUT, r);
  log(
    `${c} ${metric} ${dataset}#${iteration} = ${r.value}${unit ? " " + unit : ""}${error ? " ERROR " + error.slice(0, 160) : ""}`,
  );
}
function order(): WId[] {
  const base = [...CONTESTANTS];
  for (let i = base.length - 1; i > 0; i--) {
    const j = Math.floor(rnd() * (i + 1));
    [base[i], base[j]] = [base[j], base[i]];
  }
  return base;
}

const dsName = (ds: string) =>
  TINY ? (ds === "DS-B-tools" ? "DS-B-tiny" : tinyOf(ds)) : ds;
const template = (c: WId, ds: string) => wuiDir(DATA, c, dsName(ds));
const manifestW = (c: WId, ds: string) => {
  try {
    return (
      JSON.parse(readFileSync(join(template(c, ds), "manifest.json"), "utf8"))
        .windowed ?? {}
    );
  } catch {
    return {};
  }
};

async function launch(
  c: WId,
  runDir: string,
  dataDir: string,
): Promise<UiInstance> {
  return launchElectron(c, { runDir, dataDir });
}

/** landmarks painted + an echo <= 50 ms (retry every 100 ms, max 20) -> TTI from exec */
async function tti(inst: UiInstance) {
  const lm = await inst.evalBody(
    "return await window.__mxW.waitLandmarks(180000)",
    200_000,
  );
  if (!lm?.ok) return { ok: false, lm };
  const echoes: any[] = [];
  let good: any = null;
  for (let i = 0; i < 20 && !good; i++) {
    const e = await inst.evalBody("return await window.__mxW.echoExec('x')");
    echoes.push({ ok: e.ok, echoMs: e.echoMs, domMs: e.domMs });
    if (e.ok && e.echoMs <= 50) good = e;
    else await sleep(100);
  }
  const landmarkMs = lm.ready.paintedAt - inst.t0;
  const ttiMs = good
    ? Math.max(lm.ready.paintedAt, good.paintedAt) - inst.t0
    : null;
  return {
    ok: !!good,
    landmarkMs,
    ttiMs,
    echoMs: good?.echoMs ?? echoes.at(-1)?.echoMs,
    echoes,
    lm: {
      dom: lm.dom,
      visible: lm.visible,
      hasFocus: lm.hasFocus,
      visibility: lm.visibility,
    },
  };
}
async function stopInst(inst: UiInstance | null) {
  if (!inst) return null;
  try {
    return await inst.stop();
  } catch (e) {
    return { error: String(e) };
  }
}
const mb = (parts: Record<string, number>) =>
  Object.fromEntries(
    Object.entries(parts).map(([k, v]) => [k, Math.round(v / 1048576)]),
  );

// ------------------------------------------------------------------ steps
async function stepM1M2(rep: number, c: WId, slot: number, ord: WId[]) {
  const ds = "DS-A";
  lastEnv = { ...envW(), order: ord.join(","), slot, cold: true };
  checkDisk();
  const runDir = join(WORK, `${c}-M1-${rep}`);
  mkdirSync(runDir, { recursive: true });
  const dataDir = cloneTemplate(template(c, ds), join(runDir, "d"));
  let inst: UiInstance | null = null;
  try {
    inst = await launch(c, runDir, dataDir);
    const r = await tti(inst);
    lastEnv = { ...lastEnv, after: envW() };
    emit(c, "M1.landmark_ms", dsName(ds), rep, r.landmarkMs ?? null, "ms", {
      lm: r.lm,
      notes: inst.notes,
    });
    emit(c, "M1.echo_ms", dsName(ds), rep, r.echoMs ?? null, "ms", {
      echoes: r.echoes,
    });
    emit(
      c,
      "M1.tti_ms",
      dsName(ds),
      rep,
      r.ttiMs ?? null,
      "ms",
      {
        definition:
          "exec -> landmarks painted AND an echo painted within 50 ms (max of the two)",
      },
      r.ok ? undefined : "no echo <= 50 ms",
    );
    const res = await inst.evalBody("return window.__mxW.resources()");
    emit(
      c,
      "M11b.plugin_assets_last_end_ms",
      dsName(ds),
      rep,
      res?.pluginLastEnd != null
        ? res.timeOrigin + res.pluginLastEnd - inst.t0
        : null,
      "ms",
      {
        count: res?.pluginCount,
        bytes: res?.pluginBytes,
        dclFromNav: res?.dcl,
        assets: res?.pluginAssets?.slice(0, 80),
      },
    );
    if (rep === 0 && MEM_AFTER_S > 0) {
      const target =
        inst.t0 + (r.ttiMs ?? r.landmarkMs ?? 0) + MEM_AFTER_S * 1000;
      while (Date.now() < target) await sleep(250);
      const m = await inst.memory(`${MEM_AFTER_S}s_after_tti`);
      emit(
        c,
        "M3.ui_footprint_mb",
        dsName(ds),
        rep,
        m.exclAgentsBytes / 1048576,
        "MB",
        {
          parts: mb(m.parts),
          count: m.count,
          top: m.top,
          agentsMb: Math.round(m.agentBytes / 1048576),
          afterS: MEM_AFTER_S,
        },
      );
    }
  } catch (e: any) {
    emit(
      c,
      "M1.tti_ms",
      dsName(ds),
      rep,
      null,
      "ms",
      { notes: inst?.notes },
      String(e?.message ?? e),
    );
  } finally {
    await stopInst(inst);
    inst = null;
  }
  if (!fits(60_000)) return;
  lastEnv = { ...envW(), order: ord.join(","), slot, cold: false };
  try {
    inst = await launch(c, runDir, dataDir);
    const r = await tti(inst);
    lastEnv = { ...lastEnv, after: envW() };
    emit(c, "M2.landmark_ms", dsName(ds), rep, r.landmarkMs ?? null, "ms", {
      lm: r.lm,
    });
    emit(c, "M2.echo_ms", dsName(ds), rep, r.echoMs ?? null, "ms", {
      echoes: r.echoes,
    });
    emit(
      c,
      "M2.tti_ms",
      dsName(ds),
      rep,
      r.ttiMs ?? null,
      "ms",
      { electronProfile: "same --user-data-dir as cold" },
      r.ok ? undefined : "no echo <= 50 ms",
    );
  } catch (e: any) {
    emit(
      c,
      "M2.tti_ms",
      dsName(ds),
      rep,
      null,
      "ms",
      { notes: inst?.notes },
      String(e?.message ?? e),
    );
  } finally {
    await stopInst(inst);
  }
  if (!KEEP) rmSync(runDir, { recursive: true, force: true });
}

async function stepTimeline(
  ds: "DS-B" | "DS-B-tools",
  rep: number,
  c: WId,
  slot: number,
  ord: WId[],
) {
  lastEnv = { ...envW(), order: ord.join(","), slot, cold: true };
  checkDisk();
  const runDir = join(WORK, `${c}-${ds}-${rep}`);
  mkdirSync(runDir, { recursive: true });
  const dataDir = cloneTemplate(template(c, ds), join(runDir, "d"));
  const metric = ds === "DS-B" ? "M5a" : "M5a-tools";
  let inst: UiInstance | null = null;
  try {
    inst = await launch(c, runDir, dataDir);
    const lm = await inst.evalBody(
      "return await window.__mxW.waitLandmarks(180000)",
      200_000,
    );
    if (!lm?.ok) throw new Error("landmarks not painted");
    await sleep(1000);
    const open = await inst.evalBody("return window.__mxW.openThread(null)");
    const st = await inst.evalBody(
      "return await window.__mxW.waitSettled({ quietMs: 500, timeoutMs: 600000 })",
      620_000,
    );
    emit(
      c,
      `${metric}.settled_ms`,
      dsName(ds),
      rep,
      st?.ok ? st.settledAt - open.at : null,
      "ms",
      {
        firstRowsMs: st?.firstRowsAt ? st.firstRowsAt - open.at : null,
        rows: st?.rows,
        scrollHeight: st?.scrollHeight,
        atBottom: st?.atBottom,
        definition:
          "click on the sidebar row -> last change before 500 ms without layout change",
      },
      st?.ok ? undefined : st?.reason,
    );
    const sc = await inst.evalBody(
      `return await window.__mxW.scrollRun({ pxPerSec: 3000, durationMs: ${SCROLL_S * 1000}, direction: "up" })`,
      120_000,
    );
    lastEnv = { ...lastEnv, after: envW() };
    const ex = {
      frames: sc?.frames,
      pctOver16_7: sc?.pctOver16_7,
      max: sc?.max,
      meanFps: sc?.meanFps,
      blankPct: sc?.blankPct,
      achievedPxPerSec: sc?.achievedPxPerSec,
      pxMoved: sc?.pxMoved,
      hitEdge: sc?.hitEdge,
      scrollHeight: sc?.scrollHeight,
    };
    const m5b = ds === "DS-B" ? "M5b" : "M5b-tools";
    emit(c, `${m5b}.p50_frame_ms`, dsName(ds), rep, sc?.p50 ?? null, "ms", ex);
    emit(c, `${m5b}.p95_frame_ms`, dsName(ds), rep, sc?.p95 ?? null, "ms");
    emit(c, `${m5b}.p99_frame_ms`, dsName(ds), rep, sc?.p99 ?? null, "ms");
    emit(c, `${m5b}.hitch_pct`, dsName(ds), rep, sc?.pctOver33 ?? null, "%", {
      definition: "% of frame intervals > 33.4 ms",
    });
    emit(
      c,
      `${m5b}.blank_frames`,
      dsName(ds),
      rep,
      sc?.blankFrames ?? null,
      "count",
      {
        definition:
          "frames whose row-uncovered fraction of the scroller exceeds the static baseline by > 25% of the viewport",
      },
    );
  } catch (e: any) {
    emit(
      c,
      `${metric}.settled_ms`,
      dsName(ds),
      rep,
      null,
      "ms",
      { notes: inst?.notes },
      String(e?.message ?? e),
    );
  } finally {
    await stopInst(inst);
  }
  if (!KEEP) rmSync(runDir, { recursive: true, force: true });
}

async function post(path: string, body: unknown) {
  const r = await fetch(`${SERVER_URL}/api/v1${path}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const t = await r.text();
  if (!r.ok) throw new Error(`${path} ${r.status} ${t.slice(0, 200)}`);
  return t;
}
async function get(path: string) {
  const r = await fetch(`${SERVER_URL}/api/v1${path}`);
  return r.json();
}

async function stepM6a(c: WId, slot: number, ord: WId[]) {
  const ds = "DS-F";
  lastEnv = { ...envW(), order: ord.join(","), slot, cold: true };
  checkDisk();
  const m = manifestW(c, ds);
  const chunks = TINY ? 200 : 2000;
  const runDir = join(WORK, `${c}-M6a`);
  mkdirSync(runDir, { recursive: true });
  const dataDir = cloneTemplate(template(c, ds), join(runDir, "d"));
  let inst: UiInstance | null = null;
  try {
    if (!m.stamp)
      throw new Error(
        "echo provider has no `stamp` directive (patch did not apply to this bridge version)",
      );
    inst = await launch(c, runDir, dataDir);
    const lm = await inst.evalBody(
      "return await window.__mxW.waitLandmarks(180000)",
      200_000,
    );
    if (!lm?.ok) throw new Error("landmarks not painted");
    const ids: string[] = m.threadIds ?? [];
    if (ids.length !== 4)
      throw new Error("DS-F-wui manifest has no 4 threadIds");
    await inst.evalBody(
      `return window.__mxW.openThread(${JSON.stringify(ids[0])})`,
    );
    await inst.evalBody(
      "return await window.__mxW.waitSettled({ quietMs: 500, timeoutMs: 60000 })",
      70_000,
    );
    await inst.evalBody(
      "window.__mxW.startStamps(); return window.__mxW.startFrames()",
    );
    const t0 = hr();
    const prompt = `stream:${chunks}:10 stamp`;
    await Promise.all(
      ids.map((id) =>
        post(`/threads/${id}/send`, {
          input: [{ type: "text", text: prompt, mentions: [] }],
          mode: "auto",
        }),
      ),
    );
    let seenBusy = false;
    for (;;) {
      const s = (await get(`/threads/${ids[0]}`)).status;
      if (s !== "idle") seenBusy = true;
      else if (seenBusy || hr() - t0 > 10_000) break;
      if (hr() - t0 > 180_000) break;
      await sleep(250);
    }
    await sleep(1000);
    const fr = await inst.evalBody("return window.__mxW.stopFrames()");
    const st = await inst.evalBody("return await window.__mxW.stopStamps()");
    const mem = await inst.memory("streaming_end");
    lastEnv = { ...lastEnv, after: envW() };
    emit(c, "M6a.p50_ms", ds, 0, st?.paint?.p50 ?? null, "ms", {
      paint: st?.paint,
      dom: st?.dom,
      stamps: st?.stamps,
      streams: 4,
      prompt,
      definition:
        "bridge Date.now() in the delta -> first rAF+setTimeout(0) after the stamp's text entered the DOM (open thread only)",
    });
    emit(c, "M6a.p95_ms", ds, 0, st?.paint?.p95 ?? null, "ms");
    emit(c, "M6a.frames.p95_frame_ms", ds, 0, fr?.p95 ?? null, "ms", {
      ...fr,
      intervals: undefined,
    });
    emit(
      c,
      "M4.streaming_footprint_mb",
      ds,
      0,
      mem.exclAgentsBytes / 1048576,
      "MB",
      {
        parts: mb(mem.parts),
        top: mem.top,
        note: "single sample at the end of 4 streams (M4 partial: no terminals, no diff tab)",
      },
    );
  } catch (e: any) {
    emit(
      c,
      "M6a.p50_ms",
      ds,
      0,
      null,
      "ms",
      { notes: inst?.notes },
      String(e?.message ?? e),
    );
  } finally {
    await stopInst(inst);
  }
  if (!KEEP) rmSync(runDir, { recursive: true, force: true });
}

async function stepM7(c: WId, slot: number, ord: WId[]) {
  const ds = "DS-C3";
  lastEnv = { ...envW(), order: ord.join(","), slot, cold: true };
  checkDisk();
  const m = manifestW(c, ds);
  const runDir = join(WORK, `${c}-M7`);
  mkdirSync(runDir, { recursive: true });
  const dataDir = cloneTemplate(template(c, ds), join(runDir, "d"));
  // a clone has new inodes/ctimes, so the git index is stale; a user's checkout has a fresh one (not timed)
  try {
    sh("git", [
      "-C",
      join(dataDir, "repo-bigdiff"),
      "update-index",
      "-q",
      "--refresh",
    ]);
  } catch {}
  let inst: UiInstance | null = null;
  try {
    inst = await launch(c, runDir, dataDir);
    const lm = await inst.evalBody(
      "return await window.__mxW.waitLandmarks(180000)",
      200_000,
    );
    if (!lm?.ok) throw new Error("landmarks not painted");
    await inst.evalBody(
      `return window.__mxW.openThread(${JSON.stringify(m.threadId ?? null)})`,
    );
    await inst.evalBody(
      "return await window.__mxW.waitSettled({ quietMs: 500, timeoutMs: 60000 })",
      70_000,
    );
    const tab = await inst.evalBody(
      "return await window.__mxW.tryOpenDiffTab()",
    );
    if (!tab?.clicked)
      throw new Error(
        `Diff tab not found ${JSON.stringify(tab).slice(0, 200)}`,
      );
    const d = await inst.evalBody(
      `return await window.__mxW.waitDiff({ since: ${tab.at}, expectFiles: ${Number(m.changedFiles ?? 0)}, timeoutMs: 300000 })`,
      320_000,
    );
    emit(
      c,
      "M7.first_card_ms",
      dsName(ds),
      0,
      d?.firstCardMs ?? null,
      "ms",
      { ...d, via: tab.via, expectFiles: m.changedFiles },
      d?.ok ? undefined : d?.reason,
    );
    emit(
      c,
      "M7.list_complete_ms",
      dsName(ds),
      0,
      d?.ok ? d.listCompleteMs : null,
      "ms",
      {
        files: d?.files,
        capped: d?.capped,
        summaryText: d?.summaryText,
        note: "the Diff list may be capped (summary 'N+ files'): complete = count shown and list stable 500 ms",
      },
    );
    const sc = await inst.evalBody(
      `return await window.__mxW.scrollRun({ rowSelector: "[data-index]", pxPerSec: 3000, durationMs: ${SCROLL_S * 1000}, direction: "down" })`,
      120_000,
    );
    lastEnv = { ...lastEnv, after: envW() };
    emit(
      c,
      "M7.scroll.p95_frame_ms",
      dsName(ds),
      0,
      sc?.p95 ?? null,
      "ms",
      {
        p50: sc?.p50,
        p99: sc?.p99,
        hitchPct: sc?.pctOver33,
        blankFrames: sc?.blankFrames,
        achievedPxPerSec: sc?.achievedPxPerSec,
        frames: sc?.frames,
        hitEdge: sc?.hitEdge,
      },
      sc?.ok ? undefined : sc?.reason,
    );
  } catch (e: any) {
    emit(
      c,
      "M7.first_card_ms",
      dsName(ds),
      0,
      null,
      "ms",
      { notes: inst?.notes, info: await inst?.info().catch(() => null) },
      String(e?.message ?? e),
    );
  } finally {
    await stopInst(inst);
  }
  if (!KEEP) rmSync(runDir, { recursive: true, force: true });
}

// ------------------------------------------------------------------ teardown / main
let caff = 0;
function finalTeardown() {
  killOwn();
  try {
    if (caff) process.kill(caff, "SIGTERM");
  } catch {}
  if (!KEEP) rmSync(WORK, { recursive: true, force: true });
}

const summary: Record<string, unknown> = {
  run: RUN,
  seed,
  capMin: CAP_MS / 60000,
  contestants: CONTESTANTS,
  steps: [...STEPS],
  skipped: [] as string[],
};
const skip = (s: string) => {
  (summary.skipped as string[]).push(s);
  log(`SKIP ${s} (remaining ${(remaining() / 1000).toFixed(0)} s)`);
};

for (const c of [...CONTESTANTS]) {
  const a = wApp(c);
  if (!a.available) {
    log(`${c} unavailable: ${a.why}`);
    CONTESTANTS.splice(CONTESTANTS.indexOf(c), 1);
    (summary as any)[`${c}Unavailable`] = a.why;
    continue;
  }
  if (!existsSync(template(c, "DS-A"))) {
    log(
      `${c}: no windowed templates (run: node windowed/prepare-data.ts --contestants ${c}${TINY ? " --tiny" : ""})`,
    );
    CONTESTANTS.splice(CONTESTANTS.indexOf(c), 1);
  }
}
if (!CONTESTANTS.length) {
  log("no windowed contestant available");
  finalTeardown();
  process.exit(2);
}
for (const p of Object.values(PORTS))
  if (!(await portFree(p)))
    throw new Error(`port ${p} busy: refusing to start`);

if (STEPS.has(0)) {
  const e = envW();
  let ac = "?";
  try {
    ac = /AC Power/.test(sh("pmset", ["-g", "batt"])) ? "AC" : "battery";
  } catch {}
  const cf = spawn("caffeinate", ["-d", "-i", "-w", String(process.pid)], {
    stdio: "ignore",
  });
  caff = cf.pid ?? 0;
  summary.gate = {
    load1: e.load1,
    thermal: e.thermalState,
    lowPower: e.lowPowerMode,
    power: ac,
    freeDiskGB: e.freeDiskGB,
    frontApp: e.frontApp,
    displaySleepPrevented: !!caff,
  };
  log("gate", JSON.stringify(summary.gate));
  checkDisk();
}

const est = {
  m1: 75_000 + MEM_AFTER_S * 1000,
  m1NoMem: 75_000,
  m5: 120_000,
  m6: 150_000,
  m7: 240_000,
};
if (STEPS.has(1)) {
  for (let rep = 0; rep < REPS_M1; rep++) {
    const ord = order();
    for (const [slot, c] of ord.entries()) {
      if (!fits(rep === 0 ? est.m1 : est.m1NoMem)) {
        skip(`M1 ${c} rep ${rep}`);
        continue;
      }
      await stepM1M2(rep, c, slot, ord);
    }
  }
}
async function timelineStep(
  step: number,
  ds: "DS-B" | "DS-B-tools",
  reps: number,
  from = 0,
) {
  if (!STEPS.has(step)) return;
  for (let rep = from; rep < reps; rep++) {
    const ord = order();
    for (const [slot, c] of ord.entries()) {
      if (!fits(est.m5)) {
        skip(`M5 ${ds} ${c} rep ${rep}`);
        continue;
      }
      await stepTimeline(ds, rep, c, slot, ord);
    }
  }
}
await timelineStep(3, "DS-B", Math.min(1, REPS_M5));
if (STEPS.has(6)) {
  const ord = order();
  for (const [slot, c] of ord.entries()) {
    if (!fits(est.m7)) {
      skip(`M7 ${c}`);
      continue;
    }
    await stepM7(c, slot, ord);
  }
}
if (STEPS.has(5)) {
  const ord = order();
  for (const [slot, c] of ord.entries()) {
    if (!fits(est.m6)) {
      skip(`M6a ${c}`);
      continue;
    }
    await stepM6a(c, slot, ord);
  }
}
if (!TINY) await timelineStep(4, "DS-B-tools", 1);
await timelineStep(3, "DS-B", REPS_M5, 1);

const leftovers = [...OWN_ROOTS];
finalTeardown();
const busy: number[] = [];
for (const p of Object.values(PORTS)) if (!(await portFree(p))) busy.push(p);
summary.teardown = {
  leftoverRoots: leftovers,
  busyPorts: busy,
  wallS: Math.round((Date.now() - T_START) / 1000),
};
log("summary", JSON.stringify(summary));
writeFileSync(
  OUT.replace(/\.jsonl$/, "") + ".summary.json",
  JSON.stringify(summary, null, 2),
);
if (existsSync(OUT)) log(`report: ${writeReport(OUT)}`);
clearTimeout(capTimer);
process.exit(0);
