// REST helpers against a running runtime. bb and the fork share the public API
// (/api/v1, server-contract), so every helper works for every contestant.
import { hr, sleep } from "./common.ts";
import { echoPluginDir } from "./echo.ts";

export interface Api {
  url: string;
  hostId?: string;
  id?: string;
}

export async function bbJson(
  inst: Api,
  method: string,
  path: string,
  body?: unknown,
): Promise<any> {
  const r = await fetch(`${inst.url}/api/v1${path}`, {
    method,
    headers: body === undefined ? {} : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await r.text();
  let j: any = null;
  try {
    j = JSON.parse(text);
  } catch {
    j = text;
  }
  if (!r.ok)
    throw new Error(`${method} ${path} -> ${r.status}: ${text.slice(0, 300)}`);
  return j;
}

export async function plugins(inst: Api): Promise<any[]> {
  const j = await bbJson(inst, "GET", "/plugins");
  return Array.isArray(j) ? j : (j.plugins ?? []);
}

/** no network catalog outside catalog metrics */
export async function disableCommunityCatalog(inst: Api): Promise<number> {
  const r = await fetch(`${inst.url}/api/v1/marketplaces/bb-community`, {
    method: "PATCH",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ enabled: false }),
  });
  await r.text();
  return r.status;
}

export async function waitEnv(
  inst: Api,
  id: string,
  pred: (e: any) => boolean,
  timeoutMs = 600_000,
  failOnError = true,
): Promise<any> {
  const t0 = hr();
  for (;;) {
    let e: any = null;
    try {
      e = await bbJson(inst, "GET", `/environments/${id}`);
    } catch (err: any) {
      if (!String(err).includes("404")) throw err;
    }
    if (pred(e)) return e;
    if (failOnError && e && (e.status === "failed" || e.status === "error"))
      throw new Error(`environment failed: ${JSON.stringify(e).slice(0, 400)}`);
    if (hr() - t0 > timeoutMs)
      throw new Error("timeout waiting for environment");
    await sleep(20);
  }
}

/** Register a local repo as a project and open its checkout as an environment
 * (provider "project-checkout": the folder itself, no worktree; a new project has
 * no environment until one is created). */
export async function addRepo(
  inst: Api,
  path: string,
  name: string,
): Promise<{ projectId: string; envId: string; hostId: string }> {
  const hostId = inst.hostId!;
  const p = await bbJson(inst, "POST", "/projects", {
    name,
    source: { type: "local_path", hostId, path },
  });
  const env = await bbJson(inst, "POST", "/environments", {
    projectId: p.id,
    hostId,
    heldBy: "user",
    provider: { id: "project-checkout" },
  });
  await waitEnv(inst, env.id, (e) => e?.status === "ready", 120_000);
  return { projectId: p.id, envId: env.id, hostId };
}

/** Path-install the scripted echo provider (fake agent) and wait until it runs.
 * Note: the runtime installs its plugin build toolchain into the data dir on the
 * first path install (npm registry, cached in the fake HOME); setup only, never timed. */
export async function installEcho(
  inst: Api & { id: string },
): Promise<{ ms: number; stamp: boolean }> {
  const { dir, stamp } = echoPluginDir(inst.id);
  const tI = hr();
  await bbJson(inst, "POST", "/plugins/install", { source: "path:" + dir });
  for (;;) {
    const p = (await plugins(inst)).find(
      (x: any) => x.id === "scripted-echo-provider",
    );
    if (p?.status === "running") break;
    if (p?.status === "error" || hr() - tI > 600_000)
      throw new Error(`echo plugin: ${p?.status} ${p?.statusDetail ?? ""}`);
    await sleep(250);
  }
  return { ms: hr() - tI, stamp };
}

/** a thread on the echo provider, reusing an environment; waits for the first turn to settle */
export async function echoThread(
  inst: Api,
  projectId: string,
  envId: string,
  title: string,
  waitIdle = true,
): Promise<string> {
  const th = await bbJson(inst, "POST", "/threads", {
    projectId,
    providerId: "scripted-echo",
    origin: "sdk",
    title,
    input: [{ type: "text", text: "hello", mentions: [] }],
    model: "fake-model",
    environment: { type: "reuse", environmentId: envId },
  });
  if (!waitIdle) return th.id;
  const t = hr();
  for (;;) {
    const s = (await bbJson(inst, "GET", `/threads/${th.id}`)).status;
    if (s === "idle" && hr() - t > 500) break;
    if (hr() - t > 120_000) throw new Error(`thread ${title} not idle: ${s}`);
    await sleep(250);
  }
  return th.id;
}
