#!/usr/bin/env node
/**
 * End to end, locally: the real multiplexd and its CLI against this Worker run by
 * `wrangler dev --local` (workerd with local D1 and Durable Objects; nothing remote is created or
 * touched; no model calls). GitHub is the only piece emulated: the script does what
 * /v1/auth/github/callback does after GitHub answers, with `wrangler d1 execute --local`.
 *
 * Covers (protocols §5.4.7, §5.9):
 * - sign-in, /v1/me with email/plan/role through account.me;
 * - org.create / org.members / org.invite / org.rename / org.delete, account.export, share.create /
 *   share.get through the real routes;
 * - remote control: the Mac's relay host, remote.pairingStart, the CLI reference client pairing
 *   (`multiplex remote pair`) and calling state.get through the relay (`multiplex remote call`),
 *   a second call as a returning device, then refused after remote.revoke.
 *
 *   node scripts/e2e-remote.ts
 * Env: MX_DAEMON_BIN (default <cargo target>/debug/multiplexd), CARGO_TARGET_DIR.
 */
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, randomBytes, randomUUID, webcrypto } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createConnection, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const CLOUD = join(dirname(fileURLToPath(import.meta.url)), "..");
const TARGET = process.env.CARGO_TARGET_DIR ?? join(process.env.HOME ?? "", ".cache/multiplex/cargo-target");
const BIN = process.env.MX_DAEMON_BIN ?? join(TARGET, "debug", "multiplexd");
const T = mkdtempSync(join(tmpdir(), "mx-e2e-remote."));
const DATA = join(T, "data");
const PHONE_DATA = join(T, "phone");
const REPO = join(T, "repo");
for (const d of [DATA, PHONE_DATA, REPO]) mkdirSync(d, { recursive: true });
const PORT = 19_000 + Math.floor(Math.random() * 2000);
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
  for (const c of children) {
    if (c.exitCode !== null) continue;
    try {
      if (c.pid) process.kill(-c.pid, "SIGKILL");
    } catch {
      c.kill("SIGKILL");
    }
  }
  if (!FAILS.length && !process.env.KEEP) rmSync(T, { recursive: true, force: true });
}
process.on("exit", cleanup);
process.on("SIGINT", () => process.exit(130));

const wranglerEnv = { ...process.env, CI: "1", WRANGLER_SEND_METRICS: "false" };

async function startWorker(): Promise<void> {
  const pair = (await webcrypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as unknown as webcrypto.CryptoKeyPair;
  const jwk = await webcrypto.subtle.exportKey("jwk", pair.privateKey);
  const priv = JSON.stringify({ kty: "OKP", crv: "Ed25519", x: jwk.x, d: jwk.d });
  writeFileSync(join(T, "dev.env"), `JWT_PRIVATE_JWK='${priv}'\nGITHUB_CLIENT_ID=dummy\nGITHUB_CLIENT_SECRET=dummy\n`, { mode: 0o600 });
  const state = join(T, "wstate");
  const mig = spawnSync("npx", ["wrangler", "d1", "migrations", "apply", "multiplex", "--local", "--persist-to", state], {
    cwd: CLOUD,
    env: wranglerEnv,
    encoding: "utf8",
  });
  if (mig.status !== 0) throw new Error(`migrations failed: ${mig.stderr}${mig.stdout}`);
  const w = spawn(
    "npx",
    ["wrangler", "dev", "--local", "--ip", "127.0.0.1", "--port", String(PORT), "--persist-to", state, "--env-file", join(T, "dev.env"),
      "--var", `PUBLIC_ORIGIN:${API}`, "--infer-origin-from-routes=false"],
    { cwd: CLOUD, env: wranglerEnv, detached: true, stdio: "ignore" },
  );
  children.push(w);
  await until("worker health", async () => {
    try {
      return (await fetch(`${API}/v1/health`)).ok;
    } catch {
      return false;
    }
  }, 90_000, 500);
}

function d1(sql: string): Record<string, unknown>[] {
  const r = spawnSync("npx", ["wrangler", "d1", "execute", "multiplex", "--local", "--persist-to", join(T, "wstate"), "--json", "--command", sql],
    { cwd: CLOUD, env: wranglerEnv, encoding: "utf8" });
  if (r.status !== 0) throw new Error(`d1 failed: ${r.stderr}${r.stdout}`);
  const j = JSON.parse(r.stdout.slice(r.stdout.indexOf("["))) as { results?: Record<string, unknown>[] }[];
  return j[0]?.results ?? [];
}

const q = (s: string) => `'${s.replaceAll("'", "''")}'`;
/** What /v1/auth/github/callback does once GitHub has answered: returns the app callback URL. */
function emulateGitHubCallback(state: string, githubId: number, login: string): string {
  const code = randomBytes(32).toString("base64url");
  const hash = createHash("sha256").update(code).digest("hex");
  const now = Date.now();
  const existing = d1(`SELECT id FROM users WHERE github_id = ${githubId}`);
  const uid = (existing[0]?.id as string | undefined) ?? randomUUID();
  if (!existing.length) {
    d1(`INSERT INTO users (id, github_id, login, name, avatar_url, email, created_at) VALUES (${q(uid)}, ${githubId}, ${q(login)}, 'Test User', NULL, ${q(`${login}@example.com`)}, ${now});
        INSERT INTO orgs (id, name, kind, created_at) VALUES (${q(uid)}, ${q(login)}, 'personal', ${now});
        INSERT INTO memberships (org_id, user_id, role, joined_at) VALUES (${q(uid)}, ${q(uid)}, 'owner', ${now});
        INSERT INTO user_revisions (user_id, revision) VALUES (${q(uid)}, 0);`);
  }
  d1(`UPDATE auth_states SET code = ${q(hash)}, user_id = ${q(uid)} WHERE state = ${q(state)} AND code IS NULL AND consumed_at IS NULL`);
  return `multiplex://auth/callback?code=${encodeURIComponent(code)}&state=${encodeURIComponent(state)}`;
}

/** A local-API connection over the Unix socket. */
class Conn {
  private buf = "";
  private nextId = 1;
  private waiting = new Map<number, (m: { result?: unknown; error?: { message: string; data?: { kind?: string } } }) => void>();
  private sock: Socket;
  constructor(sock: Socket) {
    this.sock = sock;
  }
  static open(path: string): Promise<Conn> {
    return new Promise((res, rej) => {
      const s = createConnection(path);
      const c = new Conn(s);
      s.setEncoding("utf8");
      s.on("data", (d: string) => c.feed(d));
      s.on("connect", () => res(c));
      s.on("error", rej);
    });
  }
  private feed(d: string) {
    this.buf += d;
    let i: number;
    while ((i = this.buf.indexOf("\n")) >= 0) {
      const line = this.buf.slice(0, i);
      this.buf = this.buf.slice(i + 1);
      if (!line.trim()) continue;
      const m = JSON.parse(line);
      if (m.id !== undefined) this.waiting.get(m.id)?.(m);
    }
  }
  async call(method: string, params?: unknown): Promise<any> {
    const id = this.nextId++;
    const p = new Promise<{ result?: unknown; error?: { message: string; data?: { kind?: string } } }>((res, rej) => {
      const t = setTimeout(() => rej(new Error(`${method} timed out`)), 60_000);
      this.waiting.set(id, (m) => {
        clearTimeout(t);
        res(m);
      });
    });
    this.sock.write(JSON.stringify({ jsonrpc: "2.0", id, method, ...(params === undefined ? {} : { params }) }) + "\n");
    const m = await p;
    if (m.error) throw Object.assign(new Error(m.error.message), { rpc: m.error });
    return m.result;
  }
  close() {
    this.sock.destroy();
  }
}

function cli(args: string[], env: Record<string, string> = {}): { code: number; out: string; err: string } {
  const r = spawnSync(BIN, ["cli", ...args], { env: { ...process.env, ...env }, encoding: "utf8", timeout: 60_000 });
  return { code: r.status ?? -1, out: r.stdout, err: r.stderr };
}

async function main() {
  log("tmp:", T, "worker:", API, "daemon:", BIN);
  if (!existsSync(BIN)) throw new Error(`no multiplexd at ${BIN}; build it with cargo build -p mxd`);
  await startWorker();
  check(true, "local Worker up (wrangler dev --local)");
  spawnSync("sh", ["-c", "git init -q -b main && echo demo > README.md && git add -A && git -c user.name=t -c user.email=t@t commit -q -m init"], { cwd: REPO });

  const daemon = spawn(BIN, ["serve", "--data-dir", DATA], {
    env: {
      ...process.env, MX_AGENT_PATH: "/nonexistent/mx-agent", MULTIPLEX_IDLE_EXIT_SECS: "3600", MULTIPLEX_API_URL: API,
      MULTIPLEX_INTERNAL_SECRETS_FILE: join(T, "secrets.json"), MULTIPLEX_INTERNAL_SKIP_SHELL_ENV: "1",
    },
    detached: true,
    stdio: "ignore",
  });
  children.push(daemon);
  await until("daemon socket", () => existsSync(join(DATA, "multiplexd.sock")), 15_000, 50);
  const c = await Conn.open(join(DATA, "multiplexd.sock"));
  const hello = await c.call("hello", { protocol: "mx-local-v1", client: { kind: "test", version: "0.1.0", name: "e2e-remote" } });
  check(["orgs", "pairing", "shares", "accountExport"].every((f) => hello.features.includes(f)), "cloud features listed");
  await c.call("repo.add", { path: REPO });

  // -- sign in the Mac, then a phone session of the same account --
  const { url } = await c.call("account.signInStart");
  const state = new URL(url).searchParams.get("state")!;
  await fetch(url, { redirect: "manual" });
  await c.call("account.signInComplete", { callbackUrl: emulateGitHubCallback(state, 7007, "remote-test") });
  const me = await c.call("account.me");
  check(me.user.email === "remote-test@example.com" && me.orgs[0]?.plan === "free" && me.orgs[0]?.role === "owner",
    `account.me has email, plan and role ${JSON.stringify(me.orgs)}`);
  const verifier = randomBytes(32).toString("base64url");
  const challenge = createHash("sha256").update(verifier).digest("base64url");
  const pstate = randomBytes(16).toString("base64url");
  await fetch(`${API}/v1/auth/desktop/start?challenge=${challenge}&state=${pstate}&device=phone`, { redirect: "manual" });
  const pcb = new URL(emulateGitHubCallback(pstate, 7007, "remote-test"));
  const tok = await fetch(`${API}/v1/auth/token`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ code: pcb.searchParams.get("code"), verifier }),
  }).then((r) => r.json() as Promise<{ accessToken: string }>);
  const phone = tok.accessToken;
  check(!!phone, "phone device signed in");

  // -- organizations, export and shares through the real routes --
  const org = await c.call("org.create", { name: "E2E Team" });
  check(org.kind === "team" && org.role === "owner", `org.create ${JSON.stringify(org)}`);
  const members = await c.call("org.members", { orgId: org.id });
  check(members.members.length === 1 && members.members[0].role === "owner", "org.members");
  const inv = await c.call("org.invite", { orgId: org.id, role: "member" });
  check(inv.url.startsWith(`${API}/i/mxi_`), `org.invite ${inv.url}`);
  const page = await fetch(inv.url);
  check(page.status === 200 && (await page.text()).includes("E2E Team"), "invite page names the org");
  const renamed = await c.call("org.rename", { orgId: org.id, name: "E2E Team 2" });
  check(renamed.name === "E2E Team 2", "org.rename");
  try {
    await c.call("org.leave", { orgId: org.id });
    check(false, "last owner can't leave");
  } catch (e) {
    check((e as { rpc?: { data?: { kind?: string } } }).rpc?.data?.kind === "lastOwner", "last owner can't leave (lastOwner)");
  }
  await c.call("org.delete", { orgId: org.id });
  check(true, "org.delete");
  const ex = await c.call("account.export");
  check(ex.json.user?.login === "remote-test" && Array.isArray(ex.json.syncEntities), "account.export");
  const share = await c.call("share.create", { kind: "theme", data: { name: "Dusk" } });
  const got = await c.call("share.get", { id: share.url });
  check(got.kind === "theme" && got.data.name === "Dusk", "share.create / share.get");

  // -- remote control through the relay --
  await c.call("settings.update", { remoteControlEnabled: true });
  const p = await c.call("remote.pairingStart");
  check(p.url.startsWith("multiplex://pair?host="), "remote.pairingStart");
  const identity = join(PHONE_DATA, "identity.json");
  const remoteArgs = ["--api-url", API, "--identity", identity, "--data-dir", PHONE_DATA];
  const env = { MULTIPLEX_REMOTE_TOKEN: phone };
  // The host connects shortly after remote control turns on.
  const paired: { code: number; out: string; err: string } = await until("pairing through the relay", () => {
    const r = cli(["--json", "remote", "pair", p.url, "--name", "E2E phone", ...remoteArgs], env);
    if (r.code !== 0) log("  pair attempt:", r.code, r.err.trim());
    return r.code === 0 || r.err.includes("not valid") ? r : null;
  }, 30_000, 1000).then((r) => r!);
  check(paired.code === 0, `remote pair (${paired.err.trim()})`);
  const dev = JSON.parse(paired.out).device;
  const call = cli(["remote", "call", "state.get", "{}", ...remoteArgs], env);
  check(call.code === 0 && Array.isArray(JSON.parse(call.out || "{}").repos), `remote call state.get (${call.err.trim()})`);
  const devices = await c.call("remote.devices");
  check(devices.devices.some((d: { id: string; name: string }) => d.id === dev.id && d.name === "E2E phone"), "remote.devices lists the phone");
  const reused = cli(["remote", "pair", p.url, ...remoteArgs], env);
  check(reused.code === 3, `a used pairing code is refused (${reused.err.trim()})`);
  await c.call("remote.revoke", { id: dev.id });
  const refused = cli(["remote", "call", "state.get", ...remoteArgs], env);
  check(refused.code === 3 && refused.err.includes("revoked"), `refused after revoke (${refused.err.trim()})`);

  await c.call("account.signOut");
  c.close();
}

main()
  .catch((e) => {
    FAILS.push(String(e?.stack ?? e));
    console.error(e);
  })
  .finally(() => {
    log(FAILS.length ? `FAILED (${FAILS.length}):\n- ${FAILS.join("\n- ")}` : "ALL PASSED");
    if (FAILS.length) log("kept", T);
    process.exit(FAILS.length ? 1 : 0);
  });
