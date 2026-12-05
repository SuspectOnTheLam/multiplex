// Headless (H) contestants: how each runtime (server + host daemon, no window)
// is located, started, probed for readiness and stopped.
//
//   bb      stock bb as shipped: the Electron binary run as Node (ELECTRON_RUN_AS_NODE=1)
//           on the app's bundled bb-app.js, the same way the desktop app spawns its runtime.
//           BENCH_BB_APP (default /Applications/bb.app).
//   bb-src  optional: stock bb built from an upstream checkout (BENCH_BB_SRC, built with
//           `pnpm build`), run with BENCH_NODE. Separates "Electron packaging" from "bb code".
//   mx      this fork built from the repository: <repo>/packages/bb-app/dist/bb-app.js on
//           BENCH_NODE (pnpm build). BENCH_MX_HEADLESS=app uses the packaged desktop app's
//           runtime instead (like `bb`), BENCH_MX_APP or apps/desktop/release/**.app.
//
// Every runtime is started as `<bb-app.js> start --data-dir D --server-port P --host-daemon-port H
// --no-in-app-updates` with HOME = a fake home (no user profile, no agent-CLI credentials, no
// ~/.bb or ~/.multiplex), a minimal env (env -i style), telemetry off and non-default ports
// (BENCH_PORT_SERVER / BENCH_PORT_HOST, default 48886 / 48887), so neither a user's bb
// (38886/38887) nor a user's Multiplex (38986/38987) is touched. Only pids we spawned (and
// their descendants, or processes naming the run's unique data dir) are ever signalled.
import { spawn, type ChildProcess } from "node:child_process";
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  statSync,
} from "node:fs";
import { createHash } from "node:crypto";
import { createConnection } from "node:net";
import { dirname, join, resolve } from "node:path";
import { NODE, REPO, ensureFakeHome, gitRev, hr, sh, sleep } from "./common.ts";
import { tool } from "./tools.ts";

export type ContestantId = "bb" | "bb-src" | "mx";
export const ALL_CONTESTANTS: ContestantId[] = ["bb", "bb-src", "mx"];
export const DEFAULT_CONTESTANTS: ContestantId[] = ["bb", "mx"];

export const PORT_SERVER = Number(process.env.BENCH_PORT_SERVER ?? 48886);
export const PORT_HOST = Number(process.env.BENCH_PORT_HOST ?? 48887);
export const SERVER_URL = `http://127.0.0.1:${PORT_SERVER}`;
const BASE_PATH = "/usr/bin:/bin:/usr/sbin:/sbin";

export interface Runtime {
  id: ContestantId;
  available: boolean;
  why?: string;
  /** executable + leading args (`… bb-app.js`); append `start …` */
  cmd: string;
  prefix: string[];
  /** the bb CLI (bb.js) of this runtime, for M14 */
  cli: { cmd: string; args: string[] };
  env: Record<string, string>;
  /** extra PATH entries (node for node-based runtimes) */
  path: string[];
  /** paths whose size is the installed footprint (M13) */
  sizePaths: string[];
  version: Record<string, string>;
}

function plistValue(app: string, key: string): string | null {
  try {
    return sh("plutil", [
      "-extract",
      key,
      "raw",
      "-o",
      "-",
      join(app, "Contents/Info.plist"),
    ]).trim();
  } catch {
    return null;
  }
}
let nodeV: string | null = null;
function nodeVersion(): string {
  if (nodeV) return nodeV;
  try {
    nodeV =
      NODE === process.execPath ? process.version : sh(NODE, ["-v"]).trim();
  } catch {
    nodeV = "?";
  }
  return nodeV;
}
function pkgVersion(p: string): string {
  try {
    return JSON.parse(readFileSync(p, "utf8")).version ?? "?";
  } catch {
    return "?";
  }
}

/** the first *.app under the desktop package's electron-builder output */
export function findMxApp(): string | null {
  if (process.env.BENCH_MX_APP) return resolve(process.env.BENCH_MX_APP);
  const rel = join(REPO, "apps/desktop/release");
  if (!existsSync(rel)) return null;
  for (const d of readdirSync(rel)) {
    const dir = join(rel, d);
    if (d.endsWith(".app")) return dir;
    try {
      for (const e of readdirSync(dir))
        if (e.endsWith(".app")) return join(dir, e);
    } catch {}
  }
  return null;
}
export function bbApp(): string {
  return resolve(process.env.BENCH_BB_APP ?? "/Applications/bb.app");
}

/** sha256 (12 hex chars) of the first mx-bb-native addon under dir, or "none" */
function addonHash(dir: string): string {
  try {
    const node = readdirSync(dir).find((f) => f.endsWith(".node"));
    if (!node) return "none";
    return createHash("sha256")
      .update(readFileSync(join(dir, node)))
      .digest("hex")
      .slice(0, 12);
  } catch {
    return "none";
  }
}

/** HEAD of the fork plus "-dirty" when tracked files differ from it */
function repoBuildRev(root: string): string {
  const rev = gitRev(root);
  try {
    const dirty = sh("git", [
      "-C",
      root,
      "status",
      "--porcelain",
      "--untracked-files=no",
    ]).trim();
    return dirty ? `${rev}-dirty` : rev;
  } catch {
    return rev;
  }
}

const provenanceCache = new Map<string, Record<string, string>>();
function mxProvenance(
  root: string,
  addonDir: string,
  builtFrom: string,
): Record<string, string> {
  const key = `${root}\0${addonDir}\0${builtFrom}`;
  const hit = provenanceCache.get(key);
  if (hit) return hit;
  let builtAt = "?";
  try {
    builtAt = statSync(builtFrom).mtime.toISOString();
  } catch {}
  const value = {
    mxCommit: repoBuildRev(root),
    addon: addonHash(addonDir),
    builtAt,
  };
  provenanceCache.set(key, value);
  return value;
}

/** provenance of a packaged Multiplex app: fork commit, addon hash, package time.
 * The commit comes from `multiplex-build-info.json`, written into Contents/Resources at
 * package time (desktop afterPack), so it names the code that was packaged even when the
 * checkout has moved on since. Older packages without the file fall back to the checkout's
 * HEAD, marked `mxCommitSource: "checkout"`. */
export function mxAppProvenance(app: string): Record<string, string> {
  const base = mxProvenance(
    REPO,
    join(
      app,
      "Contents/Resources/app.asar.unpacked/node_modules/@multiplex/native/prebuilds",
    ),
    join(app, "Contents/Resources/app.asar"),
  );
  try {
    const info = JSON.parse(
      readFileSync(
        join(app, "Contents/Resources/multiplex-build-info.json"),
        "utf8",
      ),
    ) as { commit?: string; dirty?: boolean | null; builtAt?: string };
    if (info.commit) {
      return {
        ...base,
        mxCommit: `${info.commit.slice(0, 9)}${info.dirty ? "-dirty" : ""}`,
        mxCommitSource: "package",
        ...(info.builtAt ? { builtAt: info.builtAt } : {}),
      };
    }
  } catch {}
  return { ...base, mxCommitSource: "checkout" };
}

/** runtime of a packaged Electron app (bb.app or the fork's desktop app) */
function appRuntime(id: ContestantId, app: string): Runtime {
  const exe = join(
    app,
    "Contents/MacOS",
    plistValue(app, "CFBundleExecutable") ?? "bb",
  );
  const pkg = join(
    app,
    "Contents/Resources/app.asar.unpacked/node_modules/bb-app",
  );
  const ok = existsSync(exe) && existsSync(join(pkg, "dist/bb-app.js"));
  return {
    id,
    available: ok,
    why: ok
      ? undefined
      : `no packaged runtime at ${pkg}/dist/bb-app.js (app ${app})`,
    cmd: exe,
    prefix: [join(pkg, "dist/bb-app.js")],
    cli: { cmd: exe, args: [join(pkg, "dist/bb.js")] },
    env: { ELECTRON_RUN_AS_NODE: "1" },
    path: [],
    sizePaths: [app],
    version: {
      app: plistValue(app, "CFBundleShortVersionString") ?? "?",
      bbApp: pkgVersion(join(pkg, "package.json")),
      from: "packaged app",
      ...(id === "mx" ? mxAppProvenance(app) : {}),
    },
  };
}

/** runtime of a source checkout built with `pnpm build` (bb-app source-checkout mode:
 * apps/server/dist, apps/host-daemon/dist and apps/app/dist are used in place) */
function sourceRuntime(id: ContestantId, root: string): Runtime {
  const entry = join(root, "packages/bb-app/dist/bb-app.js");
  const need = [
    entry,
    join(root, "apps/server/dist/index.js"),
    join(root, "apps/host-daemon/dist/daemon-bundle.mjs"),
    join(root, "apps/app/dist"),
  ];
  const missing = need.filter((p) => !existsSync(p));
  return {
    id,
    available: missing.length === 0,
    why: missing.length
      ? `not built: missing ${missing.map((p) => p.replace(root + "/", "")).join(", ")} (run \`pnpm build\` in ${root})`
      : undefined,
    cmd: NODE,
    prefix: [entry],
    cli: { cmd: NODE, args: [join(root, "packages/bb-app/dist/bb.js")] },
    env: {},
    path: [dirname(NODE)],
    sizePaths: [
      "packages/bb-app/dist",
      "apps/server/dist",
      "apps/host-daemon/dist",
      "apps/app/dist",
    ].map((p) => join(root, p)),
    version: {
      commit: gitRev(root),
      bbApp: pkgVersion(join(root, "packages/bb-app/package.json")),
      node: nodeVersion(),
      from: "source checkout",
      ...(id === "mx"
        ? mxProvenance(
            root,
            join(root, "packages/native/prebuilds"),
            join(root, "apps/host-daemon/dist/daemon-bundle.mjs"),
          )
        : {}),
    },
  };
}

const rtCache = new Map<ContestantId, Runtime>();
export function runtime(id: ContestantId): Runtime {
  const hit = rtCache.get(id);
  if (hit) return hit;
  let rt: Runtime;
  if (id === "bb") rt = appRuntime("bb", bbApp());
  else if (id === "bb-src") {
    const src = process.env.BENCH_BB_SRC;
    rt = src
      ? sourceRuntime("bb-src", resolve(src))
      : {
          ...sourceRuntime("bb-src", "/nonexistent"),
          available: false,
          why: "set BENCH_BB_SRC to a built upstream bb checkout",
        };
  } else if (id === "mx") {
    if (process.env.BENCH_MX_HEADLESS === "app") {
      const app = findMxApp();
      rt = app
        ? appRuntime("mx", app)
        : {
            ...sourceRuntime("mx", REPO),
            available: false,
            why: "BENCH_MX_HEADLESS=app but no packaged app (BENCH_MX_APP / apps/desktop/release)",
          };
    } else rt = sourceRuntime("mx", REPO);
  } else throw new Error(`unknown contestant ${id}`);
  rtCache.set(id, rt);
  return rt;
}

// ------------------------------------------------------------------ processes

export interface StartOpts {
  env?: Record<string, string>;
  /** wait for the host daemon to be connected (needed for terminals, environments, paths) */
  waitHost?: boolean;
  readyTimeoutMs?: number;
}
export interface Timing {
  exec: number; // monotonic ms when spawn() returned
  health: number; // GET /health 200
  ready: number; // GET /api/v1/sidebar-bootstrap 200
  host?: number; // host daemon connected (when waitHost)
}
export interface Instance {
  id: ContestantId;
  dataDir: string;
  child: ChildProcess;
  rootPid: number;
  t: Timing;
  logFile: string;
  url: string;
  hostId?: string;
  stop(): Promise<{ stopMs: number; killed: number[] }>;
}

export async function portFree(port: number): Promise<boolean> {
  return new Promise((res) => {
    const s = createConnection({ host: "127.0.0.1", port });
    s.once("connect", () => {
      s.destroy();
      res(false);
    });
    s.once("error", () => res(true));
  });
}
async function httpStatus(url: string, timeoutMs = 2000): Promise<number> {
  try {
    const r = await fetch(url, { signal: AbortSignal.timeout(timeoutMs) });
    await r.arrayBuffer();
    return r.status;
  } catch {
    return 0;
  }
}

export interface ProcInfo {
  pid: number;
  ppid: number;
  name: string;
  physFootprint: number;
  resident: number;
  cpuNs: number;
  via?: string;
}
export interface Tree {
  processes: ProcInfo[];
  physFootprint: number;
  resident: number;
  cpuNs: number;
  count: number;
}
/** whole tree of a root pid (+ processes it is responsible for), via tools/proctree */
export function proctree(rootPid: number, responsible = true): Tree {
  try {
    return JSON.parse(
      sh(tool("proctree"), [
        "--json",
        ...(responsible ? ["--responsible"] : []),
        String(rootPid),
      ]),
    );
  } catch {
    return { processes: [], physFootprint: 0, resident: 0, cpuNs: 0, count: 0 };
  }
}

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}
/** pids whose command line mentions our unique per-run data dir (processes that left the tree) */
function pidsMentioning(marker: string): number[] {
  try {
    return sh("pgrep", ["-f", marker])
      .split("\n")
      .filter(Boolean)
      .map(Number)
      .filter((p) => p !== process.pid);
  } catch {
    return [];
  }
}

async function stopTree(
  rootPid: number,
  dataDir: string,
  ports: number[],
  timeoutMs = 30_000,
): Promise<{ stopMs: number; killed: number[] }> {
  const pids = [
    ...new Set([
      ...proctree(rootPid, false).processes.map((p) => p.pid),
      ...pidsMentioning(dataDir),
    ]),
  ];
  const t0 = hr();
  try {
    process.kill(rootPid, "SIGTERM");
  } catch {}
  while (hr() - t0 < timeoutMs && pids.some(alive)) await sleep(50);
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
    const rest = pidsMentioning(dataDir);
    if (!rest.length) break;
    for (const p of rest) {
      try {
        process.kill(p, hr() - t1 > 5000 ? "SIGKILL" : "SIGTERM");
        if (!killed.includes(p)) killed.push(p);
      } catch {}
    }
    await sleep(200);
  }
  for (const port of ports) {
    const t2 = hr();
    while (!(await portFree(port)) && hr() - t2 < 15_000) await sleep(100);
  }
  if (killed.length) await sleep(300);
  return { stopMs, killed };
}

const live = new Set<Instance>();
export async function stopAll(): Promise<number> {
  const xs = [...live];
  for (const i of xs) {
    try {
      await i.stop();
    } catch {}
  }
  return xs.length;
}
let hooked = false;
function hookExit() {
  if (hooked) return;
  hooked = true;
  const killAll = () => {
    for (const i of live) {
      for (const p of proctree(i.rootPid, false).processes) {
        try {
          process.kill(p.pid, "SIGKILL");
        } catch {}
      }
      for (const p of pidsMentioning(i.dataDir)) {
        try {
          process.kill(p, "SIGKILL");
        } catch {}
      }
    }
  };
  process.on("exit", killAll);
  for (const sig of ["SIGINT", "SIGTERM", "SIGHUP"] as const)
    process.on(sig, () => {
      killAll();
      process.exit(130);
    });
}

export function runtimeEnv(
  rt: Runtime,
  dataDir: string,
  extra: Record<string, string> = {},
): NodeJS.ProcessEnv {
  return {
    HOME: ensureFakeHome(),
    USER: process.env.USER,
    LOGNAME: process.env.USER,
    TMPDIR: process.env.TMPDIR,
    SHELL: "/bin/zsh",
    LANG: "en_US.UTF-8",
    PATH: [...rt.path, BASE_PATH].join(":"),
    BB_TELEMETRY: "false",
    TURBO_TELEMETRY_DISABLED: "1",
    BB_DATA_DIR: dataDir,
    BB_SERVER_PORT: String(PORT_SERVER),
    BB_HOST_DAEMON_PORT: String(PORT_HOST),
    ...rt.env,
    ...(rt.id === "mx" ? mxExtraEnv() : {}),
    ...extra,
  };
}

/** BENCH_MX_ENV="MX_NATIVE=0,MX_PARALLEL_BOOT=0": extra env for the mx runtime only (A/B runs) */
function mxExtraEnv(): Record<string, string> {
  const out: Record<string, string> = {};
  for (const pair of (process.env.BENCH_MX_ENV ?? "").split(",")) {
    const eq = pair.indexOf("=");
    if (eq > 0) out[pair.slice(0, eq).trim()] = pair.slice(eq + 1).trim();
  }
  return out;
}

export async function start(
  id: ContestantId,
  dataDir: string,
  o: StartOpts = {},
): Promise<Instance> {
  const rt = runtime(id);
  if (!rt.available) throw new Error(`${id} unavailable: ${rt.why}`);
  hookExit();
  // a previous runtime that was stopped mid-boot can hold a port for a while
  const tPort = hr();
  while (
    (!(await portFree(PORT_SERVER)) || !(await portFree(PORT_HOST))) &&
    hr() - tPort < 60_000
  )
    await sleep(250);
  if (!(await portFree(PORT_SERVER)) || !(await portFree(PORT_HOST)))
    throw new Error(
      `port ${PORT_SERVER}/${PORT_HOST} busy (set BENCH_PORT_SERVER / BENCH_PORT_HOST)`,
    );
  mkdirSync(join(dataDir, ".bench"), { recursive: true });
  const logFile = join(dataDir, ".bench", `stdout-${Date.now()}.log`);
  const fd = openSync(logFile, "a");
  const args = [
    ...rt.prefix,
    "start",
    "--data-dir",
    dataDir,
    "--server-port",
    String(PORT_SERVER),
    "--host-daemon-port",
    String(PORT_HOST),
    "--no-in-app-updates",
  ];
  const child = spawn(rt.cmd, args, {
    cwd: dataDir,
    env: runtimeEnv(rt, dataDir, o.env),
    stdio: ["ignore", fd, fd],
  });
  const exec = hr();
  closeSync(fd);
  const rootPid = child.pid!;
  let exited = false;
  child.once("exit", () => {
    exited = true;
  });
  const inst: Instance = {
    id,
    dataDir,
    child,
    rootPid,
    logFile,
    url: SERVER_URL,
    t: { exec, health: NaN, ready: NaN },
    stop: async () => {
      const r = await stopTree(rootPid, dataDir, [PORT_SERVER, PORT_HOST]);
      live.delete(inst);
      return r;
    },
  };
  live.add(inst);
  const deadline = exec + (o.readyTimeoutMs ?? 180_000);
  const fail = async (what: string): Promise<never> => {
    let tail = "";
    try {
      tail = readFileSync(logFile, "utf8").slice(-1200);
    } catch {}
    await inst.stop();
    throw new Error(`${id}: ${what} (log ${logFile})\n${tail}`);
  };
  while ((await httpStatus(`${SERVER_URL}/health`, 1000)) !== 200) {
    if (exited) return fail("exited before /health");
    if (hr() > deadline) return fail("timeout waiting for /health");
    await sleep(10);
  }
  inst.t.health = hr();
  while (
    (await httpStatus(`${SERVER_URL}/api/v1/sidebar-bootstrap`, 10_000)) !== 200
  ) {
    if (exited) return fail("exited before sidebar-bootstrap");
    if (hr() > deadline) return fail("timeout waiting for sidebar-bootstrap");
    await sleep(10);
  }
  inst.t.ready = hr();
  if (o.waitHost) {
    for (;;) {
      try {
        const hosts: any[] = await (
          await fetch(`${SERVER_URL}/api/v1/hosts`)
        ).json();
        const h = hosts.find(
          (x) =>
            x.connected === true ||
            x.status === "connected" ||
            x.status === "online" ||
            x.connectionStatus === "connected",
        );
        if (h) {
          inst.hostId = h.id;
          break;
        }
      } catch {}
      if (hr() > deadline) return fail("timeout waiting for host daemon");
      await sleep(25);
    }
    inst.t.host = hr();
  }
  return inst;
}
