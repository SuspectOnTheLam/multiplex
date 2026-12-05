#!/usr/bin/env bun
/**
 * Scenario: the real multiplexd against the real cloud Worker (cloud/),
 * run locally by `wrangler dev --local` (workerd + local D1/DOs; nothing
 * remote is created or touched). No model calls.
 *
 * GitHub itself is the only piece emulated: after `account.signInStart`, the
 * script does what `/v1/auth/github/callback` does after GitHub answers
 * (upsert the user, store the one-time code's hash on the auth state) with
 * `wrangler d1 execute --local`, then hands the app callback URL to
 * `account.signInComplete`.
 *
 * Covers: PKCE sign-in and token exchange, Keychain stand-in (secrets file),
 * sync push of repo/workspace metadata, a second device (the "phone") that
 * pulls them and receives live uplink events, remote control end to end
 * through the relay: pairing and calls with the Noise reference client
 * (`multiplexd cli remote pair/call`), a plaintext frame is refused, a
 * revoked device and remote control off are refused, sign-out revokes the
 * device session.
 *
 *   bun crates/mxd/tests/e2e/live_cloud.ts
 * Env: MX_DAEMON_BIN, MX_AGENT_PATH (as for the Python scenarios).
 */
import { killProcessGroup } from "../../../../../packages/process-utils/src/process-group.ts";
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, randomBytes, webcrypto } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, writeFileSync, readFileSync } from "node:fs";
import { createConnection, type Socket } from "node:net";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "../../../..");
const CLOUD = join(ROOT, "cloud");
const TARGET = process.env.CARGO_TARGET_DIR ?? join(process.env.HOME!, ".cache/multiplex/cargo-target");
const BIN = process.env.MX_DAEMON_BIN ?? join(TARGET, process.env.MXD_PROFILE ?? "debug", "multiplexd");
const AGENT = process.env.MX_AGENT_PATH ?? join(ROOT, "sidecar/dist/mx-agent");
const T = mkdtempSync("/tmp/mx-e2e-cloud.");
const DATA = join(T, "data"), REPO = join(T, "repo"), WSROOT = join(T, "ws"), CAP = join(T, "capture");
for (const d of [DATA, REPO, WSROOT, CAP]) mkdirSync(d, { recursive: true });
const PORT = 18_000 + Math.floor(Math.random() * 2000);
const API = `http://127.0.0.1:${PORT}`;

const FAILS: string[] = [];
const log = (...a: unknown[]) => console.log(new Date().toTimeString().slice(0, 8), ...a);
function check(cond: unknown, what: string): boolean {
  log(cond ? "  PASS" : "  FAIL", what);
  if (!cond) FAILS.push(what);
  return !!cond;
}
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function until<T>(what: string, fn: () => Promise<T> | T, timeoutMs = 30_000, every = 250): Promise<T> {
  const end = Date.now() + timeoutMs;
  let last: T | undefined;
  while (Date.now() < end) {
    last = await fn();
    if (last) return last;
    await sleep(every);
  }
  throw new Error(`timed out: ${what} (last=${JSON.stringify(last)})`);
}

const children: ChildProcess[] = [];
function cleanup() {
  for (const c of children) if (c.exitCode === null) c.kill("SIGKILL");
}
process.on("exit", cleanup);

// ---- local Worker ----------------------------------------------------------
async function startWorker(): Promise<void> {
  const pair = (await webcrypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
  const jwk = (await webcrypto.subtle.exportKey("jwk", pair.privateKey)) as JsonWebKey;
  const priv = JSON.stringify({ kty: "OKP", crv: "Ed25519", x: jwk.x, d: jwk.d });
  writeFileSync(join(T, "dev.env"), `JWT_PRIVATE_JWK='${priv}'\nGITHUB_CLIENT_ID=dummy\nGITHUB_CLIENT_SECRET=dummy\n`, { mode: 0o600 });
  const env = { ...process.env, CI: "1", WRANGLER_SEND_METRICS: "false" };
  const mig = spawnSync("npx", ["wrangler", "d1", "migrations", "apply", "multiplex", "--local", "--persist-to", join(T, "wstate")], { cwd: CLOUD, env, encoding: "utf8" });
  if (mig.status !== 0) throw new Error(`migrations failed: ${mig.stderr}${mig.stdout}`);
  const out = Bun.file(join(T, "wrangler.log")).writer();
  const w = spawn("npx", ["wrangler", "dev", "--local", "--ip", "127.0.0.1", "--port", String(PORT), "--persist-to", join(T, "wstate"),
    "--env-file", join(T, "dev.env"), "--var", `PUBLIC_ORIGIN:${API}`, "--infer-origin-from-routes=false"], { cwd: CLOUD, env, detached: true });
  w.stdout!.on("data", (b) => out.write(b));
  w.stderr!.on("data", (b) => out.write(b));
  children.push(w);
  process.on("exit", () => killProcessGroup({ child: w, signal: "SIGKILL" }));
  await until("worker health", async () => {
    try { return (await fetch(`${API}/v1/health`)).ok; } catch { return false; }
  }, 90_000, 500);
}

function d1(sql: string): any[] {
  const r = spawnSync("npx", ["wrangler", "d1", "execute", "multiplex", "--local", "--persist-to", join(T, "wstate"), "--json", "--command", sql],
    { cwd: CLOUD, env: { ...process.env, CI: "1", WRANGLER_SEND_METRICS: "false" }, encoding: "utf8" });
  if (r.status !== 0) throw new Error(`d1 failed: ${r.stderr}${r.stdout}`);
  const j = JSON.parse(r.stdout.slice(r.stdout.indexOf("[")));
  return j[0]?.results ?? [];
}

const q = (s: string) => `'${s.replaceAll("'", "''")}'`;
/** What /v1/auth/github/callback does once GitHub has answered: returns the app callback URL. */
function emulateGitHubCallback(state: string, githubId: number, login: string): string {
  const code = randomBytes(32).toString("base64url");
  const hash = createHash("sha256").update(code).digest("hex");
  const now = Date.now();
  const existing = d1(`SELECT id FROM users WHERE github_id = ${githubId}`);
  const uid = existing[0]?.id ?? crypto.randomUUID();
  if (!existing.length) {
    d1(`INSERT INTO users (id, github_id, login, name, avatar_url, created_at) VALUES (${q(uid)}, ${githubId}, ${q(login)}, 'Test User', NULL, ${now});
        INSERT INTO orgs (id, name, kind, created_at) VALUES (${q(uid)}, ${q(login)}, 'personal', ${now});
        INSERT INTO memberships (org_id, user_id, role) VALUES (${q(uid)}, ${q(uid)}, 'owner');
        INSERT INTO user_revisions (user_id, revision) VALUES (${q(uid)}, 0);`);
  }
  d1(`UPDATE auth_states SET code = ${q(hash)}, user_id = ${q(uid)} WHERE state = ${q(state)} AND code IS NULL AND consumed_at IS NULL`);
  return `multiplex://auth/callback?code=${encodeURIComponent(code)}&state=${encodeURIComponent(state)}`;
}

// ---- local API client --------------------------------------------------------
class Conn {
  private buf = "";
  private nextId = 1;
  private waiting = new Map<number, (m: any) => void>();
  events: any[] = [];
  constructor(private sock: { write(s: string): void }, name: string) {
    void name;
  }
  static unix(path: string, name: string): Promise<Conn> {
    return new Promise((res, rej) => {
      const s: Socket = createConnection(path);
      const c = new Conn(s, name);
      s.setEncoding("utf8");
      s.on("data", (d: string) => c.feed(d));
      s.on("connect", () => res(c));
      s.on("error", rej);
    });
  }
  feed(d: string) {
    this.buf += d;
    let i: number;
    while ((i = this.buf.indexOf("\n")) >= 0) {
      const line = this.buf.slice(0, i);
      this.buf = this.buf.slice(i + 1);
      if (!line.trim()) continue;
      appendFileSync(join(CAP, "frames.jsonl"), line + "\n");
      const m = JSON.parse(line);
      if (m.id !== undefined && ("result" in m || "error" in m)) this.waiting.get(m.id)?.(m);
      else if (m.method === "event") this.events.push(m.params);
    }
  }
  async call(method: string, params?: unknown, timeoutMs = 60_000): Promise<any> {
    const id = this.nextId++;
    const req: any = { jsonrpc: "2.0", id, method };
    if (params !== undefined) req.params = params;
    const p = new Promise<any>((res, rej) => {
      const t = setTimeout(() => rej(new Error(`${method} timed out`)), timeoutMs);
      this.waiting.set(id, (m) => { clearTimeout(t); this.waiting.delete(id); res(m); });
    });
    appendFileSync(join(CAP, "frames.jsonl"), ">> " + JSON.stringify(req) + "\n");
    this.sock.write(JSON.stringify(req) + "\n");
    const m = await p;
    if (m.error) throw Object.assign(new Error(JSON.stringify(m.error)), { rpc: m.error });
    return m.result;
  }
}

async function http(method: string, path: string, token?: string, body?: unknown): Promise<{ status: number; json: any }> {
  const r = await fetch(API + path, {
    method,
    redirect: "manual",
    headers: { ...(token ? { authorization: `Bearer ${token}` } : {}), ...(body ? { "content-type": "application/json" } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await r.text();
  let json: any = null;
  try { json = JSON.parse(text); } catch {}
  return { status: r.status, json };
}

/** A WebSocket with a message queue. */
class WS {
  msgs: any[] = [];
  closed: { code: number; reason: string } | null = null;
  ws: WebSocket;
  opened: Promise<void>;
  constructor(url: string, token: string) {
    this.ws = new WebSocket(url, { headers: { authorization: `Bearer ${token}` } } as any);
    this.opened = new Promise((res, rej) => {
      this.ws.onopen = () => res();
      this.ws.onerror = (e) => rej(new Error(`ws error ${url}: ${(e as any).message ?? e}`));
    });
    this.ws.onmessage = (e) => this.msgs.push(JSON.parse(String(e.data)));
    this.ws.onclose = (e) => (this.closed = { code: e.code, reason: e.reason });
  }
  send(v: unknown) { this.ws.send(JSON.stringify(v)); }
  async next(pred: (m: any) => boolean, what: string, timeoutMs = 15_000): Promise<any> {
    return until(what, () => this.msgs.find(pred), timeoutMs, 50);
  }
}

// ---- scenario ------------------------------------------------------------------
async function main() {
  log("tmp:", T, "worker:", API);
  await startWorker();
  check(true, "local Worker up (wrangler dev --local)");

  spawnSync("sh", ["-c", "git init -q -b main && echo demo > README.md && git add -A && git -c user.name=t -c user.email=t@t commit -q -m init && git remote add origin https://github.com/acme/demo.git"], { cwd: REPO });

  const secrets = join(T, "secrets.json");
  const daemonOut = Bun.file(join(T, "daemon.out")).writer();
  let daemon!: ChildProcess;
  const startDaemon = async (): Promise<Conn> => {
    daemon = spawn(BIN, ["serve", "--data-dir", DATA], {
      env: {
        ...process.env, MULTIPLEX_DATA_DIR: DATA, MX_AGENT_PATH: AGENT, MULTIPLEX_IDLE_EXIT_SECS: "3600",
        MULTIPLEX_API_URL: API, MULTIPLEX_INTERNAL_SECRETS_FILE: secrets,
        MULTIPLEX_INTERNAL_SKIP_SHELL_ENV: "1", MULTIPLEX_LOG: "info,mxd=debug",
      },
    });
    daemon.stdout!.on("data", (b) => daemonOut.write(b));
    daemon.stderr!.on("data", (b) => daemonOut.write(b));
    children.push(daemon);
    await until("socket", () => existsSync(join(DATA, "multiplexd.sock")), 10_000, 50);
    const conn = await Conn.unix(join(DATA, "multiplexd.sock"), "cloud");
    await conn.call("hello", { protocol: "mx-local-v1", client: { kind: "test", version: "0.1.0", name: "e2e-cloud" } });
    await conn.call("subscribe", { topics: ["state", "notifications"] });
    return conn;
  };
  const stopDaemon = async () => {
    const exited = new Promise((r) => daemon.once("exit", r));
    daemon.kill("SIGTERM");
    await exited;
  };
  // The refresh token is the daemon's own (unprefixed) key; other services' keys (the relay's
  // Noise keypair) are prefixed "<service>/" in the test secrets file.
  const refreshOf = () =>
    existsSync(secrets)
      ? Object.entries(JSON.parse(readFileSync(secrets, "utf8")) as Record<string, string>).find(([k]) => !k.includes("/"))?.[1]
      : undefined;
  let c = await startDaemon();
  await c.call("settings.update", { workspacesRoot: WSROOT });
  const repo = await c.call("repo.add", { path: REPO });

  // -- sign in (desktop PKCE) --
  const { url } = await c.call("account.signInStart");
  const start = new URL(url);
  check(start.origin === API && start.pathname === "/v1/auth/desktop/start", `signInStart url ${url}`);
  check(start.searchParams.get("challenge")?.length === 43, "PKCE S256 challenge");
  const redirect = await fetch(url, { redirect: "manual" });
  const gh = redirect.headers.get("location") ?? "";
  check(redirect.status === 302 && gh.startsWith("https://github.com/login/oauth/authorize"), `Worker redirects to GitHub (${redirect.status})`);
  check(new URL(gh).searchParams.get("redirect_uri") === `${API}/v1/auth/github/callback`, "GitHub redirect_uri is the Worker callback");
  const state = start.searchParams.get("state")!;
  const callback = emulateGitHubCallback(state, 4242, "octo-test");
  // A wrong state is refused without consuming the code.
  try {
    await c.call("account.signInComplete", { callbackUrl: callback.replace(`state=${state}`, "state=nope") });
    check(false, "unknown state refused");
  } catch (e: any) {
    check(e.rpc?.data?.reason === "INVALID_STATE", `unknown state refused ${e.message}`);
  }
  const settings = await c.call("account.signInComplete", { callbackUrl: callback });
  check(settings.account?.login === "octo-test", `signed in as ${JSON.stringify(settings.account)}`);
  check(!!refreshOf() && !JSON.stringify(settings).includes(refreshOf()!), "refresh token kept in the secret store, not in settings");
  // The code is one-time.
  try {
    await c.call("account.signInComplete", { callbackUrl: callback });
    check(false, "callback replay refused");
  } catch (e: any) {
    check(["INVALID_STATE", "UNAUTHENTICATED"].includes(e.rpc?.data?.reason), `callback replay refused ${e.rpc?.data?.reason}`);
  }
  const devices = d1("SELECT id, device_name, revoked_at FROM device_sessions");
  check(devices.length === 1, `one device session ${JSON.stringify(devices)}`);
  const macId = devices[0].id as string;

  // -- a second device (the phone) signs in through the same flow, directly --
  const verifier = randomBytes(32).toString("base64url");
  const challenge = createHash("sha256").update(verifier).digest("base64url");
  const pstate = randomBytes(16).toString("base64url");
  await fetch(`${API}/v1/auth/desktop/start?challenge=${challenge}&state=${pstate}&device=phone`, { redirect: "manual" });
  const pcb = new URL(emulateGitHubCallback(pstate, 4242, "octo-test"));
  const tok = await http("POST", "/v1/auth/token", undefined, { code: pcb.searchParams.get("code"), verifier });
  check(tok.status === 200 && tok.json.accessToken, `phone token ${tok.status}`);
  const phone = tok.json.accessToken as string;
  const me = await http("GET", "/v1/me", phone);
  check(me.json?.devices?.length === 2, `/v1/me lists both devices ${JSON.stringify(me.json?.devices?.map((d: any) => d.name))}`);

  // -- sync: the daemon pushes repo/workspace metadata --
  const pulled = await until("repo synced", async () => {
    const r = await http("GET", "/v1/sync/pull?after=0", phone);
    return r.json?.changes?.some((ch: any) => ch.entity === "repo" && ch.id === repo.id) ? r.json : null;
  }, 30_000, 500);
  writeFileSync(join(CAP, "sync_pull.json"), JSON.stringify(pulled, null, 2));
  const rc = pulled.changes.find((ch: any) => ch.entity === "repo" && ch.id === repo.id);
  check(rc.data?.name === "repo" && rc.data?.remoteUrl === "https://github.com/acme/demo.git", `repo metadata synced ${JSON.stringify(rc.data)}`);

  // Live uplink on the phone: a new workspace arrives as a sync event.
  const up = new WS(`${API.replace("http", "ws")}/v1/uplink`, phone);
  await up.opened;
  up.send({ type: "hello", protocol: "mx-uplink-v1", token: phone, deviceId: tok.json.deviceId });
  const welcome = await up.next((m) => m.type === "welcome", "uplink welcome");
  up.send({ type: "subscribe", topics: ["sync", "relay"], after: 0 });
  check(typeof welcome.revision === "number", `uplink welcome ${JSON.stringify(welcome)}`);
  const ws = await c.call("workspace.create", { repoId: repo.id, title: "Sync me" });
  const ev = await up.next((m) => m.type === "event" && m.topic === "sync" && JSON.stringify(m.data ?? {}).includes(ws.id), "sync event for the workspace", 30_000)
    .catch(() => null);
  check(ev, "phone uplink receives the workspace sync event");
  const wsPull = await until("workspace pulled", async () => {
    const r = await http("GET", "/v1/sync/pull?after=0", phone);
    const ch = r.json?.changes?.find((x: any) => x.entity === "workspace" && x.id === ws.id);
    return ch?.data?.state === "ready" ? ch : null;
  }, 30_000, 500).catch(() => null);
  check(wsPull?.data?.title === "Sync me" && wsPull?.data?.branch, `workspace metadata synced ${JSON.stringify(wsPull?.data)}`);
  check(!JSON.stringify(wsPull ?? {}).includes(WSROOT), "no local paths in synced metadata");

  // -- remote control, end to end encrypted (Noise) through the relay --
  await c.call("settings.update", { remoteControlEnabled: true });
  const presence = await up.next((m) => m.type === "event" && m.topic === "relay", "relay presence on the uplink", 30_000).catch(() => null);
  check(presence && JSON.stringify(presence).includes(macId), `relay presence announced ${JSON.stringify(presence?.data)}`);
  // The reference client (the CLI) pairs with a one-time link and calls through the tunnel.
  const identity = join(T, "phone-identity.json");
  const remote = (args: string[], token = phone) =>
    spawnSync(BIN, ["cli", "--data-dir", join(T, "phone-data"), ...args, "--api-url", API, "--identity", identity], {
      env: { ...process.env, MULTIPLEX_REMOTE_TOKEN: token, MULTIPLEX_DATA_DIR: join(T, "phone-data") },
      encoding: "utf8",
      timeout: 30_000,
    });
  const pairing = await c.call("remote.pairingStart");
  check(String(pairing.url).startsWith("multiplex://pair?"), `pairing link ${pairing.url}`);
  const paired = remote(["--json", "remote", "pair", pairing.url, "--name", "phone"]);
  check(paired.status === 0, `remote pair (${paired.status}) ${paired.stderr}`);
  const device = paired.status === 0 ? JSON.parse(paired.stdout).device : null;
  check(device?.name === "phone", `paired device ${JSON.stringify(device)}`);
  const reused = remote(["remote", "pair", pairing.url, "--name", "again"]);
  check(reused.status !== 0, `a pairing link works once (${reused.status})`);
  const st = remote(["remote", "call", "state.get"]);
  const stJson = st.status === 0 ? JSON.parse(st.stdout) : null;
  check(stJson?.workspaces?.some((w: any) => w.id === ws.id), `state.get through the encrypted tunnel sees the workspace (${st.status}) ${st.stderr}`);
  await c.call("workspace.archive", { id: ws.id });
  const archived = await until("archive seen through the tunnel", () => {
    const r = remote(["remote", "call", "state.get"]);
    return r.status === 0 && JSON.parse(r.stdout).workspaces?.some((w: any) => w.id === ws.id && ["archiving", "archived"].includes(w.state));
  }, 20_000, 500).catch(() => false);
  check(archived, "changes are visible through the tunnel");
  const devs = await c.call("remote.devices");
  check(devs.devices?.some((d: any) => d.id === device?.id), `the Mac lists the paired device ${JSON.stringify(devs.devices?.map((d: any) => d.name))}`);

  // A plaintext JSON-RPC frame is only ever read as Noise handshake bytes: whatever comes back is
  // opaque handshake data, never a JSON-RPC answer (the host drops the connection once the
  // handshake times out).
  const raw = new WS(`${API.replace("http", "ws")}/v1/relay/connect?host=${macId}`, phone);
  await raw.opened.catch(() => null);
  const rawOpen = await raw.next((m) => m.type === "open", "raw relay open", 10_000).catch(() => null);
  raw.send({ dataB64: Buffer.from(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "state.get" }) + "\n").toString("base64") });
  await sleep(3000);
  const plain = raw.msgs
    .filter((m) => typeof m.dataB64 === "string")
    .map((m) => Buffer.from(m.dataB64, "base64").toString("utf8"))
    .filter((t) => t.includes("jsonrpc") || t.includes("\"result\""));
  check(rawOpen && plain.length === 0, `a plaintext frame gets no JSON-RPC answer (${raw.msgs.length} frames, ${plain.length} readable)`);
  raw.ws.close();

  // Revoked on the Mac: refused.
  await c.call("remote.revoke", { id: device?.id });
  const revokedCall = remote(["remote", "call", "state.get"]);
  check(revokedCall.status !== 0 && /revoked/i.test(revokedCall.stderr), `a revoked device is refused (${revokedCall.status}) ${revokedCall.stderr.trim()}`);

  // Remote control off: pair again first, then no tunnel opens.
  const pairing2 = await c.call("remote.pairingStart");
  const paired2 = remote(["remote", "pair", pairing2.url, "--name", "phone 2"]);
  check(paired2.status === 0, `paired again (${paired2.status}) ${paired2.stderr}`);
  await c.call("settings.update", { remoteControlEnabled: false });
  const off = await until("remote control off refuses", () => {
    const r = remote(["remote", "call", "state.get"]);
    return r.status !== 0 ? r : null;
  }, 15_000, 500).catch(() => null);
  check(off, `the relay refuses calls while remote control is off ${off?.stderr?.trim() ?? ""}`);

  // -- daemon restart: the stored refresh token is rotated, sync resumes --
  const before = refreshOf();
  await stopDaemon();
  c = await startDaemon();
  const st2 = await c.call("state.get");
  check(st2.settings.account?.login === "octo-test", "still signed in after a daemon restart");
  await until("refresh token rotated", () => refreshOf() && refreshOf() !== before, 30_000).catch(() => null);
  check(refreshOf() && refreshOf() !== before, "the restarted daemon refreshed (rotated) its token");
  const repo2Dir = join(T, "repo2");
  mkdirSync(repo2Dir);
  spawnSync("sh", ["-c", "git init -q -b main && echo two > R && git add -A && git -c user.name=t -c user.email=t@t commit -q -m init"], { cwd: repo2Dir });
  const repo2 = await c.call("repo.add", { path: repo2Dir });
  const synced2 = await until("repo2 synced", async () => {
    const r = await http("GET", "/v1/sync/pull?after=0", phone);
    return r.json?.changes?.some((ch: any) => ch.entity === "repo" && ch.id === repo2.id);
  }, 30_000, 500).catch(() => false);
  check(synced2, "sync resumes after the restart");

  // -- refresh-token reuse (a stolen, already-rotated token) revokes the
  // device; the daemon notices through the uplink (4403) and signs out --
  const reuse = await http("POST", "/v1/auth/refresh", undefined, { refreshToken: before });
  check(reuse.status === 401 && reuse.json?.error?.code === "REFRESH_TOKEN_REUSED", `rotated token reuse refused ${JSON.stringify(reuse.json)}`);
  const signedOut = await until("daemon signed out remotely", async () => !(await c.call("state.get")).settings.account, 30_000, 500).catch(() => false);
  check(signedOut, "daemon signs itself out after the server revoked its session");
  check(!refreshOf(), "secrets forgotten after the remote sign-out");

  // -- sign in again, then an explicit sign-out revokes the device session --
  const { url: url2 } = await c.call("account.signInStart");
  await fetch(url2, { redirect: "manual" });
  const cb2 = emulateGitHubCallback(new URL(url2).searchParams.get("state")!, 4242, "octo-test");
  const s3 = await c.call("account.signInComplete", { callbackUrl: cb2 });
  check(s3.account?.login === "octo-test", "signed in again");
  const mac2 = d1("SELECT id FROM device_sessions WHERE revoked_at IS NULL AND device_name != 'phone'")[0]?.id as string;
  check(mac2 && mac2 !== macId, "a new device session");
  await c.call("account.signOut");
  const after = await c.call("state.get");
  check(!after.settings.account, "account cleared after sign-out");
  const revoked = d1(`SELECT revoked_at FROM device_sessions WHERE id = ${q(mac2)}`);
  check(revoked[0]?.revoked_at, "device session revoked in D1");
  check(!refreshOf(), "secrets forgotten");
  const me2 = await http("GET", "/v1/me", phone);
  check(me2.status === 200 && me2.json.devices.length === 1, "the phone's session is unaffected");

  up.ws.close();
  await stopDaemon();
  const dlog = readFileSync(join(T, "daemon.out"), "utf8");
  // The expected warnings: the remote sign-out after the reuse revocation, and the pre-create fetch
  // of the demo repo, whose origin (github.com/acme/demo) only exists as sync metadata.
  const bad = dlog
    .split("\n")
    .filter((l) => /\b(ERROR|WARN)\b/.test(l) && !l.includes("the cloud session ended; signing out") && !l.includes("fetch before create failed"));
  writeFileSync(join(CAP, "daemon_warnings.txt"), bad.join("\n"));
  check(bad.length === 0, `no daemon warnings/errors (${bad.length}): ${bad.slice(0, 3).join(" | ")}`);
  log("data:", T);
  log("FAILS:", FAILS);
  process.exit(FAILS.length ? 1 : 0);
}

main().catch((e) => {
  console.error(e);
  log("data:", T);
  process.exit(2);
});
