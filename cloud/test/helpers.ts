import { exports } from "cloudflare:workers";
import { vi } from "vitest";
import { pkceChallenge, randomToken } from "../src/lib/crypto";
import { GITHUB_EMAILS_URL, GITHUB_TOKEN_URL, GITHUB_USER_URL } from "../src/routes/github";
import type { TokenResponse } from "../src/routes/auth";

export const ORIGIN = "https://api.multiplex.build";

export function api(path: string, init: RequestInit = {}): Promise<Response> {
  return exports.default.fetch(new Request(ORIGIN + path, { redirect: "manual", ...init }));
}

export function authed(token: string, init: RequestInit = {}): RequestInit {
  const headers = new Headers(init.headers);
  headers.set("Authorization", `Bearer ${token}`);
  return { ...init, headers };
}

export function postJson(path: string, body: unknown, token?: string): Promise<Response> {
  const init: RequestInit = { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) };
  return api(path, token ? authed(token, init) : init);
}

// ---- GitHub mock (intercepts the Worker's global fetch; tests share the isolate) ----

export interface FakeGitHubUser {
  id: number;
  login: string;
  name?: string | null;
  /** Emails GitHub lists for the user (default: one primary verified `<login>@example.com`). */
  emails?: { email: string; primary: boolean; verified: boolean }[];
}

export interface GitHubMock {
  /** Registers an OAuth code GitHub would send back for `user`. */
  issueCode(user: FakeGitHubUser): string;
  calls: { url: string; method: string; body?: string }[];
  /** Makes the next token exchange fail with this GitHub error. */
  failNextExchange(error: string): void;
}

export function mockGitHub(): GitHubMock {
  const codes = new Map<string, FakeGitHubUser>();
  const tokens = new Map<string, FakeGitHubUser>();
  const calls: GitHubMock["calls"] = [];
  let nextError: string | null = null;
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
    const req = new Request(input as RequestInfo, init);
    const body = req.method === "POST" ? new TextDecoder().decode(await req.arrayBuffer()) : undefined;
    calls.push({ url: req.url, method: req.method, body });
    if (req.url === GITHUB_TOKEN_URL && req.method === "POST") {
      const form = new URLSearchParams(body);
      if (form.get("client_id") !== "test-client-id" || form.get("client_secret") !== "test-client-secret") {
        return Response.json({ error: "incorrect_client_credentials" });
      }
      if (form.get("redirect_uri") !== `${ORIGIN}/v1/auth/github/callback`) return Response.json({ error: "redirect_uri_mismatch" });
      if (nextError) {
        const e = nextError;
        nextError = null;
        return Response.json({ error: e });
      }
      const user = codes.get(form.get("code") ?? "");
      if (!user) return Response.json({ error: "bad_verification_code" });
      codes.delete(form.get("code")!);
      const token = `gho_${randomToken(12)}`;
      tokens.set(token, user);
      return Response.json({ access_token: token, token_type: "bearer", scope: "read:user,user:email" });
    }
    if (req.url === GITHUB_USER_URL) {
      const token = (req.headers.get("authorization") ?? "").replace(/^Bearer /, "");
      const user = tokens.get(token);
      if (!user) return Response.json({ message: "Bad credentials" }, { status: 401 });
      return Response.json({
        id: user.id,
        login: user.login,
        name: user.name ?? null,
        avatar_url: `https://avatars.githubusercontent.com/u/${user.id}`,
      });
    }
    if (req.url === GITHUB_EMAILS_URL) {
      const token = (req.headers.get("authorization") ?? "").replace(/^Bearer /, "");
      const user = tokens.get(token);
      if (!user) return Response.json({ message: "Bad credentials" }, { status: 401 });
      return Response.json(user.emails ?? [{ email: `${user.login}@example.com`, primary: true, verified: true }]);
    }
    return new Response("unexpected outbound fetch in test", { status: 599 });
  });
  return {
    issueCode(user) {
      const code = randomToken(10);
      codes.set(code, user);
      return code;
    },
    calls,
    failNextExchange(error) {
      nextError = error;
    },
  };
}

// ---- Sign-in flow ----

export interface PkceStart {
  verifier: string;
  challenge: string;
  state: string;
}

export async function newPkce(): Promise<PkceStart> {
  const verifier = randomToken(32);
  return { verifier, challenge: await pkceChallenge(verifier), state: randomToken(16) };
}

export async function startSignIn(p: PkceStart, device = "Test Mac"): Promise<Response> {
  const q = new URLSearchParams({ challenge: p.challenge, state: p.state, device });
  return api(`/v1/auth/desktop/start?${q}`);
}

/** Runs desktop/start → github callback and returns the app callback URL. */
export async function browserLeg(gh: GitHubMock, user: FakeGitHubUser, p: PkceStart, device?: string): Promise<URL> {
  const start = await startSignIn(p, device);
  if (start.status !== 302) throw new Error(`start: ${start.status} ${await start.text()}`);
  const ghCode = gh.issueCode(user);
  const cb = await api(`/v1/auth/github/callback?${new URLSearchParams({ code: ghCode, state: p.state })}`);
  if (cb.status !== 302) throw new Error(`callback: ${cb.status} ${await cb.text()}`);
  return new URL(cb.headers.get("location")!);
}

let nextGithubId = 1000;
export function newGitHubUser(login?: string): FakeGitHubUser {
  const id = nextGithubId++;
  return { id, login: login ?? `user${id}`, name: `User ${id}` };
}

/** Full sign-in; returns the token response. */
export async function signIn(gh: GitHubMock, user: FakeGitHubUser = newGitHubUser(), device = "Test Mac"): Promise<TokenResponse> {
  const p = await newPkce();
  const appUrl = await browserLeg(gh, user, p, device);
  const res = await postJson("/v1/auth/token", { code: appUrl.searchParams.get("code"), verifier: p.verifier });
  if (res.status !== 200) throw new Error(`token: ${res.status} ${await res.text()}`);
  return res.json<TokenResponse>();
}

// ---- WebSocket client helper ----

export interface TestSocket {
  ws: WebSocket;
  /** Resolves with the next JSON message matching `pred` (messages are consumed in order). */
  next<T = any>(pred?: (m: any) => boolean, timeoutMs?: number): Promise<T>;
  /** Messages received but not yet consumed. */
  pending(): any[];
  closed: Promise<{ code: number; reason: string }>;
  send(v: unknown): void;
}

export async function openSocket(path: string, token?: string): Promise<{ res: Response; socket?: TestSocket }> {
  const headers: Record<string, string> = { Upgrade: "websocket" };
  if (token) headers.Authorization = `Bearer ${token}`;
  const res = await api(path, { headers });
  if (res.status !== 101 || !res.webSocket) return { res };
  const ws = res.webSocket;
  ws.accept();
  const queue: any[] = [];
  const waiters: { pred: (m: any) => boolean; resolve: (m: any) => void }[] = [];
  let closeResolve!: (v: { code: number; reason: string }) => void;
  const closed = new Promise<{ code: number; reason: string }>((r) => (closeResolve = r));
  ws.addEventListener("message", (ev) => {
    const data = typeof ev.data === "string" ? JSON.parse(ev.data) : ev.data;
    const i = waiters.findIndex((w) => w.pred(data));
    if (i >= 0) waiters.splice(i, 1)[0]!.resolve(data);
    else queue.push(data);
  });
  ws.addEventListener("close", (ev) => closeResolve({ code: ev.code, reason: ev.reason }));
  const socket: TestSocket = {
    ws,
    next(pred = () => true, timeoutMs = 2000) {
      const i = queue.findIndex(pred);
      if (i >= 0) return Promise.resolve(queue.splice(i, 1)[0]);
      return new Promise((resolve, reject) => {
        const w = { pred, resolve: (m: any) => (clearTimeout(t), resolve(m)) };
        const t = setTimeout(() => {
          waiters.splice(waiters.indexOf(w), 1);
          reject(new Error(`timed out waiting for message; pending: ${JSON.stringify(queue)}`));
        }, timeoutMs);
        waiters.push(w);
      });
    },
    pending: () => queue,
    closed,
    send: (v) => ws.send(typeof v === "string" ? v : JSON.stringify(v)),
  };
  return { res, socket };
}

export const ofType = (type: string) => (m: any) => m?.type === type;

/** Decodes a JWT payload without verifying (tests only). */
export function jwtPayload(token: string): any {
  const p = token.split(".")[1]!;
  return JSON.parse(atob(p.replace(/-/g, "+").replace(/_/g, "/")));
}

// ---- M4 foundation: two accounts and a team org (m4-plan §2 "Cloud") ----

/** The org fields `POST /v1/orgs` answers with. */
export interface TestOrg {
  id: string;
  name: string;
  kind: "personal" | "team";
  plan: string;
  role: string;
}

/**
 * Two signed-in users with device tokens (all scopes), each from a fresh fake GitHub account.
 * Uses `gh` when given; otherwise installs the GitHub mock (restore it with
 * `vi.restoreAllMocks()` in `afterEach`, as every test file does).
 */
export async function twoUsers(gh: GitHubMock = mockGitHub()): Promise<{ a: TokenResponse; b: TokenResponse; gh: GitHubMock }> {
  const a = await signIn(gh, newGitHubUser(), "Mac A");
  const b = await signIn(gh, newGitHubUser(), "Mac B");
  return { a, b, gh };
}

/**
 * A team org owned by `owner` with `members` joined through invites. `roles[i]` is the role of
 * `members[i]` (default `member`).
 */
export async function teamOrg(
  owner: TokenResponse,
  members: TokenResponse[] = [],
  opts: { name?: string; roles?: ("admin" | "member")[] } = {},
): Promise<TestOrg> {
  const created = await postJson("/v1/orgs", { name: opts.name ?? "Acme" }, owner.accessToken);
  if (created.status !== 201) throw new Error(`create org: ${created.status} ${await created.text()}`);
  const org = await created.json<TestOrg>();
  for (const [i, m] of members.entries()) {
    const role = opts.roles?.[i] ?? "member";
    const inv = await postJson(`/v1/orgs/${org.id}/invites`, { role }, owner.accessToken);
    if (inv.status !== 201) throw new Error(`invite: ${inv.status} ${await inv.text()}`);
    const { token } = await inv.json<{ token: string }>();
    const joined = await postJson(`/v1/invites/${token}/accept`, {}, m.accessToken);
    if (joined.status !== 200) throw new Error(`accept: ${joined.status} ${await joined.text()}`);
  }
  return org;
}
