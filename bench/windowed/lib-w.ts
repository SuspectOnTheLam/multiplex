// Windowed tier (W): launch an Electron contestant with a real, visible window,
// drive its app page over CDP, sample memory, tear down.
//
//   bb   stock bb.app (BENCH_BB_APP, default /Applications/bb.app)
//   mx   this fork's packaged desktop app (BENCH_MX_APP, or the first *.app under
//        apps/desktop/release/ after `pnpm --filter @bb/desktop package`)
//
// Both are Electron apps that spawn their own runtime (server + host daemon), so one
// driver serves both: --remote-debugging-port for CDP, bench-w.js injected with
// Page.addScriptToEvaluateOnNewDocument on every page target (auto-attach,
// waitForDebuggerOnStart) so it runs at document start; --inspect on the main process
// once, to apply electron-w-preload.cjs (show without activating, floating, fixed bounds).
//
// Isolation (same as the headless tier): fake HOME, private data dir per measurement (APFS
// clone of a *-wui template), env -i style env, telemetry off, non-default ports
// (BENCH_W_PORT_BASE, default 48890: runtime 48890/48891, CDP 48892, inspector 48893),
// --user-data-dir=<run dir> (never the user's Electron profile), --use-mock-keychain (no
// login keychain access), --proxy-server=127.0.0.1:9 (updater and any other non-loopback
// Chromium request fail fast), BB_DESKTOP_VERSION_FEED_URL=http://127.0.0.1:9/.
// Every app is exec'd through tools/disclaim so it is its own *responsible* process and its
// helpers are attributed to it (proctree --responsible). Windows: never activated, never key;
// floating level so other windows do not occlude them (an occluded window pauses rAF); on
// screen only while measured; quit right after. No global input is ever posted.
import { spawn } from "node:child_process";
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  rmSync,
} from "node:fs";
import { join } from "node:path";
import { BENCH, ensureFakeHome, hr, sh, sleep } from "../lib/common.ts";
import { bbApp, findMxApp, portFree, proctree } from "../lib/contestants.ts";
import { relocateDb } from "../lib/datasets.ts";
import { tool } from "../lib/tools.ts";

export const W = join(BENCH, "windowed");
export const BENCH_W_JS = join(W, "bench-w.js");
export const PRELOAD = join(W, "electron-w-preload.cjs");
const PB = Number(process.env.BENCH_W_PORT_BASE ?? 48890);
export const PORTS = {
  server: PB,
  hostDaemon: PB + 1,
  cdp: PB + 2,
  inspect: PB + 3,
};
export const SERVER_URL = `http://127.0.0.1:${PORTS.server}`;
/** Same logical window for every contestant (top-left x,y in points, w,h). */
export const WINDOW = { x: 40, y: 40, w: 1280, h: 800 };
const BASE_PATH = "/usr/bin:/bin:/usr/sbin:/sbin";
const AGENT_CLI =
  /(^|\/)(claude|codex|pi|gemini|opencode|grok|cursor-agent|amp)$/;

export type WId = "bb" | "mx";

export function wApp(c: WId): {
  app: string | null;
  exe: string | null;
  available: boolean;
  why?: string;
  version?: string;
} {
  const app = c === "bb" ? bbApp() : findMxApp();
  if (!app || !existsSync(app))
    return {
      app,
      exe: null,
      available: false,
      why:
        c === "bb"
          ? `no bb.app at ${app} (BENCH_BB_APP)`
          : "no packaged desktop app (pnpm --filter @bb/desktop package, or BENCH_MX_APP)",
    };
  let name = "bb",
    version = "?";
  try {
    name = sh("plutil", [
      "-extract",
      "CFBundleExecutable",
      "raw",
      "-o",
      "-",
      join(app, "Contents/Info.plist"),
    ]).trim();
  } catch {}
  try {
    version = sh("plutil", [
      "-extract",
      "CFBundleShortVersionString",
      "raw",
      "-o",
      "-",
      join(app, "Contents/Info.plist"),
    ]).trim();
  } catch {}
  const exe = join(app, "Contents/MacOS", name);
  return existsSync(exe)
    ? { app, exe, available: true, version }
    : { app, exe, available: false, why: `no executable ${exe}` };
}

// ------------------------------------------------------------------ process helpers

/** name of the frontmost app (lsappinfo; read-only) — to verify no focus was stolen */
export function frontApp(): string {
  try {
    const asn = sh("lsappinfo", ["front"]).trim();
    const m = /"([^"]+)"/.exec(sh("lsappinfo", ["info", "-only", "name", asn]));
    return m ? m[1] : "?";
  } catch {
    return "?";
  }
}
export function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}
function pidsMentioning(s: string): number[] {
  try {
    return sh("pgrep", ["-f", s])
      .split("\n")
      .filter(Boolean)
      .map(Number)
      .filter((p) => p !== process.pid);
  } catch {
    return [];
  }
}

/** Every pid this harness started (roots) and unique run-dir markers, for the exit hook. */
export const OWN_ROOTS = new Set<number>();
const OWN_MARKERS = new Set<string>();
let hooked = false;
function hookExit() {
  if (hooked) return;
  hooked = true;
  const killAll = () => {
    for (const r of OWN_ROOTS)
      for (const p of proctree(r).processes) {
        try {
          process.kill(p.pid, "SIGKILL");
        } catch {}
      }
    for (const m of OWN_MARKERS)
      for (const p of pidsMentioning(m)) {
        try {
          process.kill(p, "SIGKILL");
        } catch {}
      }
  };
  process.on("exit", killAll);
  for (const sig of ["SIGINT", "SIGTERM", "SIGHUP"] as const)
    process.on(sig, () => {
      killAll();
      process.exit(130);
    });
}
export function killOwn(): void {
  for (const r of OWN_ROOTS)
    for (const p of proctree(r).processes) {
      try {
        process.kill(p.pid, "SIGKILL");
      } catch {}
    }
  for (const m of OWN_MARKERS)
    for (const p of pidsMentioning(m)) {
      try {
        process.kill(p, "SIGKILL");
      } catch {}
    }
}

/** SIGTERM root, wait for the tree, SIGKILL leftovers + anything naming the run dir; wait for ports. */
export async function teardown(
  rootPid: number,
  marker: string,
  ports: number[],
  graceMs = 20_000,
): Promise<{ stopMs: number; killed: number[] }> {
  const pids = new Set<number>([
    rootPid,
    ...proctree(rootPid).processes.map((p) => p.pid),
    ...pidsMentioning(marker),
  ]);
  const t0 = hr();
  if (alive(rootPid)) {
    try {
      process.kill(rootPid, "SIGTERM");
    } catch {}
  }
  while (hr() - t0 < graceMs && [...pids].some(alive)) await sleep(100);
  const stopMs = hr() - t0;
  const killed: number[] = [];
  for (const p of pids)
    if (alive(p)) {
      try {
        process.kill(p, "SIGKILL");
        killed.push(p);
      } catch {}
    }
  const t1 = hr();
  while (hr() - t1 < 10_000) {
    const rest = pidsMentioning(marker);
    if (!rest.length) break;
    for (const p of rest) {
      try {
        process.kill(p, hr() - t1 > 4000 ? "SIGKILL" : "SIGTERM");
        if (!killed.includes(p)) killed.push(p);
      } catch {}
    }
    await sleep(200);
  }
  for (const port of ports) {
    const t2 = hr();
    while (!(await portFree(port)) && hr() - t2 < 15_000) await sleep(100);
  }
  OWN_ROOTS.delete(rootPid);
  return { stopMs, killed };
}

// ------------------------------------------------------------------ CDP client (Node's global WebSocket)

export class Cdp {
  private id = 0;
  private pending = new Map<
    number,
    { resolve: (v: any) => void; reject: (e: Error) => void }
  >();
  private handlers: ((m: any) => void)[] = [];
  private ws: WebSocket;
  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.onmessage = (ev) => {
      let m: any;
      try {
        m = JSON.parse(String(ev.data));
      } catch {
        return;
      }
      if (m.id !== undefined && this.pending.has(m.id)) {
        const p = this.pending.get(m.id)!;
        this.pending.delete(m.id);
        if (m.error)
          p.reject(new Error(`${m.error.message} ${m.error.data ?? ""}`));
        else p.resolve(m.result);
      } else for (const h of this.handlers) h(m);
    };
    ws.onclose = () => {
      for (const p of this.pending.values()) p.reject(new Error("cdp closed"));
      this.pending.clear();
    };
  }
  static async connect(url: string): Promise<Cdp> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.onopen = () => res();
      ws.onerror = () => rej(new Error("cdp ws error"));
    });
    return new Cdp(ws);
  }
  on(h: (m: any) => void) {
    this.handlers.push(h);
  }
  send(
    method: string,
    params: object = {},
    sessionId?: string,
    timeoutMs = 120_000,
  ): Promise<any> {
    const id = ++this.id;
    const msg: any = { id, method, params };
    if (sessionId) msg.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      const t = setTimeout(() => {
        if (this.pending.delete(id)) reject(new Error(`cdp timeout ${method}`));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (v) => {
          clearTimeout(t);
          resolve(v);
        },
        reject: (e) => {
          clearTimeout(t);
          reject(e);
        },
      });
      this.ws.send(JSON.stringify(msg));
    });
  }
  close() {
    try {
      this.ws.close();
    } catch {}
  }
}

// ------------------------------------------------------------------ UI instance

export interface MemSample {
  label: string;
  totalBytes: number;
  exclAgentsBytes: number;
  agentBytes: number;
  count: number;
  parts: Record<string, number>;
  top: { pid: number; name: string; mb: number; via?: string }[];
}

export interface UiInstance {
  id: WId;
  /** epoch ms just before exec (the TTI origin) */
  t0: number;
  rootPid: number;
  dataDir: string;
  runDir: string;
  /** body of an async function (`return await window.__mxW...`) evaluated in the app page */
  evalBody(body: string, timeoutMs?: number): Promise<any>;
  insertText(text: string): Promise<void>;
  memory(label: string): Promise<MemSample>;
  info(): Promise<any>;
  stop(): Promise<{ stopMs: number; killed: number[] }>;
  notes: Record<string, unknown>;
}

function classify(p: any, rootPid: number): string {
  const n: string = p.name ?? "";
  if (AGENT_CLI.test(n)) return "agent";
  if (/Helper \(Renderer\)/.test(n)) return "renderer";
  if (/Helper \(GPU\)/.test(n)) return "gpu";
  if (/Helper/.test(n)) return "helper";
  if (p.pid === rootPid) return "main";
  if (/\/Contents\/MacOS\//.test(n) || /node$/.test(n)) return "runtime";
  return "other";
}

export function memoryOf(rootPid: number, label: string): MemSample {
  const j = proctree(rootPid);
  const parts: Record<string, number> = {};
  let agents = 0;
  for (const p of j.processes) {
    const k = classify(p, rootPid);
    parts[k] = (parts[k] ?? 0) + p.physFootprint;
    if (k === "agent") agents += p.physFootprint;
  }
  const top = [...j.processes]
    .sort((a, b) => b.physFootprint - a.physFootprint)
    .slice(0, 14)
    .map((p) => ({
      pid: p.pid,
      name: String(p.name).split("/").slice(-3).join("/"),
      mb: Math.round(p.physFootprint / 1048576),
      via: p.via,
    }));
  return {
    label,
    totalBytes: j.physFootprint,
    exclAgentsBytes: j.physFootprint - agents,
    agentBytes: agents,
    count: j.count,
    parts,
    top,
  };
}

export interface LaunchOpts {
  runDir: string;
  dataDir: string;
  benchCfg?: Record<string, unknown>;
  env?: Record<string, string>;
}

export async function launchElectron(
  c: WId,
  o: LaunchOpts,
): Promise<UiInstance> {
  const a = wApp(c);
  if (!a.available) throw new Error(`${c}: ${a.why}`);
  hookExit();
  for (const p of Object.values(PORTS))
    if (!(await portFree(p)))
      throw new Error(`port ${p} busy (BENCH_W_PORT_BASE)`);
  OWN_MARKERS.add(o.runDir);
  const userData = join(o.runDir, "electron-user-data");
  mkdirSync(userData, { recursive: true });
  const log = join(o.runDir, `${c}.log`);
  const fd = openSync(log, "a");
  const env: NodeJS.ProcessEnv = {
    HOME: ensureFakeHome(),
    USER: process.env.USER,
    LOGNAME: process.env.USER,
    TMPDIR: process.env.TMPDIR,
    SHELL: "/bin/zsh",
    LANG: "en_US.UTF-8",
    PATH: BASE_PATH,
    BB_TELEMETRY: "false",
    TURBO_TELEMETRY_DISABLED: "1",
    BB_DATA_DIR: o.dataDir,
    BB_SERVER_PORT: String(PORTS.server),
    BB_HOST_DAEMON_PORT: String(PORTS.hostDaemon),
    BB_DESKTOP_VERSION_FEED_URL: "http://127.0.0.1:9/",
    MXW_WINDOW: `${WINDOW.x},${WINDOW.y},${WINDOW.w},${WINDOW.h}`,
    ...(o.env ?? {}),
  };
  // --inspect: main-process Node inspector, used once right after launch to apply the preload
  // (packaged Electron ignores NODE_OPTIONS=--require). The app creates its window only after
  // its runtime is ready (seconds later), so the patch lands first (checked: notes.patch).
  const args = [
    `--inspect=127.0.0.1:${PORTS.inspect}`,
    `--user-data-dir=${userData}`,
    `--remote-debugging-port=${PORTS.cdp}`,
    "--use-mock-keychain",
    "--proxy-server=127.0.0.1:9",
    "--no-first-run",
  ];
  const benchSrc =
    `window.__MXW_CFG = ${JSON.stringify(o.benchCfg ?? {})};\ntry {\n` +
    readFileSync(BENCH_W_JS, "utf8") +
    `\n} catch (e) { window.__MXW_ERR = String((e && e.stack) || e); }`;
  const t0 = Date.now();
  const child = spawn(tool("disclaim"), [a.exe!, ...args], {
    cwd: o.runDir,
    env,
    stdio: ["ignore", fd, fd],
  });
  closeSync(fd);
  const rootPid = child.pid!;
  OWN_ROOTS.add(rootPid);
  let exited = false;
  child.once("exit", () => {
    exited = true;
  });
  const notes: Record<string, unknown> = {
    log,
    userData,
    injectLate: false,
    app: a.app,
    version: a.version,
  };
  const patchP = (async () => {
    const tI = hr();
    let url = "";
    while (!url && hr() - tI < 30_000 && !exited) {
      try {
        const r = await fetch(`http://127.0.0.1:${PORTS.inspect}/json/list`, {
          signal: AbortSignal.timeout(500),
        });
        url = (await r.json())[0]?.webSocketDebuggerUrl ?? "";
      } catch {
        await sleep(5);
      }
    }
    if (!url)
      return {
        ok: false,
        why: "no inspector (fuse EnableNodeCliInspectArguments off?)",
      };
    const ins = await Cdp.connect(url);
    const src = readFileSync(PRELOAD, "utf8");
    // the inspector console's require cannot resolve "electron"; the main module's cache has it
    const r = await ins.send("Runtime.evaluate", {
      expression: `(function(__req){ const require = (m) => m === "electron" ? __req("module")._cache["electron"].exports : __req(m); const module = { exports: {} }; ${src}; return { windows: require("electron").BrowserWindow.getAllWindows().length, at: Date.now() }; })(require)`,
      includeCommandLineAPI: true,
      returnByValue: true,
    });
    ins.close();
    return r.exceptionDetails
      ? {
          ok: false,
          why:
            r.exceptionDetails.exception?.description ??
            r.exceptionDetails.text,
        }
      : {
          ok: true,
          msAfterExec: r.result?.value?.at - t0,
          windowsAtPatch: r.result?.value?.windows,
        };
  })().catch((e) => ({ ok: false, why: String(e) }));

  let wsUrl = "";
  const tC = hr();
  while (!wsUrl) {
    if (exited) throw new Error(`${c} exited early (log ${log})`);
    if (hr() - tC > 60_000)
      throw new Error(
        `${c}: no CDP endpoint (is --remote-debugging-port honoured?)`,
      );
    try {
      const r = await fetch(`http://127.0.0.1:${PORTS.cdp}/json/version`, {
        signal: AbortSignal.timeout(500),
      });
      wsUrl = (await r.json()).webSocketDebuggerUrl;
    } catch {
      await sleep(10);
    }
  }
  notes.cdpUpMs = Date.now() - t0;
  patchP.then((p) => {
    notes.patch = p;
  });
  const cdp = await Cdp.connect(wsUrl);
  const sessions = new Map<
    string,
    { targetId: string; url: string; type: string }
  >();
  const pageTargets: string[] = [];
  cdp.on(async (m) => {
    if (m.method === "Target.attachedToTarget") {
      const { sessionId, targetInfo, waitingForDebugger } = m.params;
      sessions.set(sessionId, {
        targetId: targetInfo.targetId,
        url: targetInfo.url,
        type: targetInfo.type,
      });
      if (targetInfo.type === "tab") {
        try {
          await cdp.send(
            "Target.setAutoAttach",
            { autoAttach: true, waitForDebuggerOnStart: true, flatten: true },
            sessionId,
          );
        } catch {}
      }
      // a target paused at start answers only after it is resumed: queue the script, then resume
      const pending: Promise<any>[] = [];
      if (targetInfo.type === "page") {
        pageTargets.push(sessionId);
        // Page.enable carries the registration into the new renderer when the app navigates cross-site
        pending.push(cdp.send("Page.enable", {}, sessionId).catch(() => null));
        pending.push(
          cdp
            .send(
              "Page.addScriptToEvaluateOnNewDocument",
              { source: benchSrc },
              sessionId,
            )
            .catch(() => null),
        );
        if (!waitingForDebugger) {
          notes.injectLate = true;
          pending.push(
            cdp
              .send("Runtime.evaluate", { expression: benchSrc }, sessionId)
              .catch(() => null),
          );
        }
      }
      if (waitingForDebugger) {
        try {
          await cdp.send("Runtime.runIfWaitingForDebugger", {}, sessionId);
        } catch {}
      }
      await Promise.all(pending);
      // a script queued while paused may not take: register again (bench-w.js is idempotent)
      if (targetInfo.type === "page")
        await cdp
          .send(
            "Page.addScriptToEvaluateOnNewDocument",
            { source: benchSrc },
            sessionId,
          )
          .catch(() => null);
    } else if (m.method === "Target.targetInfoChanged") {
      for (const s of sessions.values())
        if (s.targetId === m.params.targetInfo.targetId)
          s.url = m.params.targetInfo.url;
    } else if (m.method === "Target.detachedFromTarget") {
      sessions.delete(m.params.sessionId);
    }
  });
  await cdp.send("Target.setDiscoverTargets", { discover: true });
  await cdp.send("Target.setAutoAttach", {
    autoAttach: true,
    waitForDebuggerOnStart: true,
    flatten: true,
  });

  const appSession = async (timeoutMs = 45_000): Promise<string> => {
    const t = hr();
    for (;;) {
      for (const sid of pageTargets) {
        const s = sessions.get(sid);
        if (s && s.url.startsWith(SERVER_URL)) return sid;
      }
      if (exited) throw new Error(`${c} exited (log ${log})`);
      if (hr() - t > timeoutMs)
        throw new Error(
          `${c}: no app page at ${SERVER_URL} (pages: ${pageTargets.map((s) => sessions.get(s)?.url).join(", ")})`,
        );
      await sleep(10);
    }
  };
  let probeChecked = false;
  const evalBody = async (body: string, timeoutMs = 180_000): Promise<any> => {
    const sid = await appSession();
    if (!probeChecked) {
      const tP = hr();
      for (;;) {
        const r = await cdp
          .send(
            "Runtime.evaluate",
            { expression: "typeof window.__mxW", returnByValue: true },
            sid,
          )
          .catch(() => null);
        if (r?.result?.value === "object") break;
        if (hr() - tP > 3000) {
          notes.injectLate = true;
          await cdp.send("Runtime.evaluate", { expression: benchSrc }, sid);
          break;
        }
        await sleep(20);
      }
      probeChecked = true;
    }
    for (let attempt = 0; ; attempt++) {
      const r = await cdp.send(
        "Runtime.evaluate",
        {
          expression: `(async () => { ${body} })()`,
          awaitPromise: true,
          returnByValue: true,
        },
        sid,
        timeoutMs,
      );
      if (r.exceptionDetails) {
        const msg =
          r.exceptionDetails.exception?.description ?? r.exceptionDetails.text;
        if (/__mxW/.test(String(msg)) && attempt < 600) {
          await sleep(20);
          continue;
        }
        throw new Error(`${c} eval: ${msg} [${body.slice(0, 80)}]`);
      }
      return r.result?.value;
    }
  };
  return {
    id: c,
    t0,
    rootPid,
    dataDir: o.dataDir,
    runDir: o.runDir,
    notes,
    evalBody,
    insertText: async (text) => {
      const sid = await appSession();
      await cdp.send("Input.insertText", { text }, sid);
    },
    memory: async (label) => memoryOf(rootPid, label),
    info: async () => ({
      pages: pageTargets.map((s) => sessions.get(s)?.url),
      rootPid,
      alive: alive(rootPid),
    }),
    stop: async () => {
      cdp.close();
      // SIGTERM: the desktop app's shutdown handler stops its owned runtime, then quits
      return teardown(rootPid, o.runDir, Object.values(PORTS), 8000);
    },
  };
}

// ------------------------------------------------------------------ data dirs

/** windowed template of a contestant: <data>/datasets/<c>/<name>-wui (windowed/prepare-data.ts) */
export const wuiDir = (dataRoot: string, c: WId, name: string) =>
  join(dataRoot, "datasets", c, `${name}-wui`);

/** clone a -wui template to dest and relocate its stored paths */
export function cloneTemplate(template: string, dest: string): string {
  if (!existsSync(template))
    throw new Error(
      `missing template ${template} (run: node windowed/prepare-data.ts)`,
    );
  rmSync(dest, { recursive: true, force: true });
  mkdirSync(join(dest, ".."), { recursive: true });
  if (
    sh("/bin/sh", [
      "-c",
      `cp -c -R "$0" "$1" 2>/dev/null && echo ok || true`,
      template,
      dest,
    ]).trim() !== "ok"
  )
    sh("cp", ["-R", template, dest]);
  for (const junk of [".bench", "logs"])
    rmSync(join(dest, junk), { recursive: true, force: true });
  if (existsSync(join(dest, "bb.db"))) relocateDb(dest, template, dest);
  return dest;
}
