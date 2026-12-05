/**
 * Sign in with GitHub for the desktop app (protocols.md §4 "Auth"):
 * desktop/start → GitHub → github/callback → multiplex://auth/callback → POST token → refresh → signout.
 */
import { z } from "zod";
import type { Env } from "../env";
import { json, type AppContext } from "../app";
import { ApiError, badRequest, unauthenticated } from "../lib/errors";
import { pkceChallenge, randomToken, sha256Hex, timingSafeEqual } from "../lib/crypto";
import { uuidv7 } from "../lib/ids";
import { ACCESS_TOKEN_TTL_SECONDS, signAccessToken } from "../lib/jwt";
import { SOCKET_EXPIRY_GRACE_MS } from "../lib/socket-auth";
import { readJson, readQuery } from "../lib/validate";
import { GITHUB_AUTHORIZE_URL, GITHUB_SCOPES, exchangeGitHubCode, fetchGitHubPrimaryEmail, fetchGitHubUser, type GitHubUser } from "./github";

export const AUTH_STATE_TTL_MS = 10 * 60 * 1000;
export const REFRESH_TOKEN_TTL_MS = 60 * 24 * 60 * 60 * 1000;
const REFRESH_PREFIX = "mxr_";

export interface ApiUser {
  id: string;
  login: string;
  name: string | null;
  avatarUrl: string | null;
}

export interface TokenResponse {
  accessToken: string;
  refreshToken: string;
  expiresIn: number;
  tokenType: "Bearer";
  user: ApiUser;
  deviceId: string;
}

const base64url43 = z.string().regex(/^[A-Za-z0-9_-]{43}$/, "must be a base64url S256 challenge (43 chars)");

const StartQuery = z.object({
  challenge: base64url43,
  state: z.string().regex(/^[A-Za-z0-9_-]{16,128}$/, "must be 16-128 URL-safe characters"),
  device: z
    .string()
    .trim()
    .min(1)
    .max(100)
    .refine((s) => !/[\u0000-\u001f\u007f]/.test(s), "must not contain control characters"),
  challenge_method: z.literal("S256").optional(),
});

const CallbackQuery = z.object({
  state: z.string().min(1).max(128),
  code: z.string().min(1).max(512).optional(),
  error: z.string().max(200).optional(),
  error_description: z.string().max(1000).optional(),
});

const TokenBody = z.strictObject({
  code: z.string().min(16).max(256),
  // RFC 7636 §4.1: 43-128 unreserved characters.
  verifier: z.string().regex(/^[A-Za-z0-9._~-]{43,128}$/, "must be a 43-128 character PKCE verifier"),
});

const RefreshBody = z.strictObject({
  refreshToken: z.string().min(16).max(256),
});

const noStoreRedirect = (location: string) =>
  new Response(null, {
    status: 302,
    headers: { Location: location, "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" },
  });

export const githubRedirectUri = (env: Env) => `${env.PUBLIC_ORIGIN}/v1/auth/github/callback`;

/** GET /v1/auth/desktop/start?challenge=<S256>&state=<nonce>&device=<name> */
export async function desktopStart(c: AppContext): Promise<Response> {
  const q = readQuery(c, StartQuery);
  if (!c.env.GITHUB_CLIENT_ID) throw new ApiError(503, "NOT_CONFIGURED", "GitHub sign-in is not configured.");
  const now = Date.now();
  const r = await c.env.DB.prepare(
    "INSERT INTO auth_states (state, challenge, device_name, expires_at) VALUES (?, ?, ?, ?) ON CONFLICT(state) DO NOTHING",
  )
    .bind(q.state, q.challenge, q.device, now + AUTH_STATE_TTL_MS)
    .run();
  if (r.meta.changes !== 1) throw badRequest("This sign-in state was already used; start again.", "STATE_REUSED");

  const url = new URL(GITHUB_AUTHORIZE_URL);
  url.searchParams.set("client_id", c.env.GITHUB_CLIENT_ID);
  url.searchParams.set("redirect_uri", githubRedirectUri(c.env));
  url.searchParams.set("scope", GITHUB_SCOPES);
  url.searchParams.set("state", q.state);
  url.searchParams.set("allow_signup", "true");
  return noStoreRedirect(url.toString());
}

function appRedirect(env: Env, params: Record<string, string>): Response {
  const url = new URL(env.APP_CALLBACK_URL);
  for (const [k, v] of Object.entries(params)) url.searchParams.set(k, v);
  return noStoreRedirect(url.toString());
}

/** GET /v1/auth/github/callback?code&state — upserts the user, mints a one-time code, bounces to the app. */
export async function githubCallback(c: AppContext): Promise<Response> {
  const q = readQuery(c, CallbackQuery);
  const now = Date.now();
  const st = await c.env.DB.prepare(
    "SELECT state, expires_at, consumed_at, code FROM auth_states WHERE state = ?",
  )
    .bind(q.state)
    .first<{ state: string; expires_at: number; consumed_at: number | null; code: string | null }>();
  if (!st || st.expires_at <= now || st.consumed_at !== null || st.code !== null) {
    throw badRequest("This sign-in link has expired or was already used. Start again from the app.", "INVALID_STATE");
  }

  const fail = async (error: string) => {
    await c.env.DB.prepare("UPDATE auth_states SET consumed_at = ? WHERE state = ? AND consumed_at IS NULL")
      .bind(now, q.state)
      .run();
    return appRedirect(c.env, { error, state: q.state });
  };

  if (q.error || !q.code) return fail(q.error === "access_denied" ? "access_denied" : "github_error");

  let gh: GitHubUser;
  try {
    const ghToken = await exchangeGitHubCode(c.env, q.code, githubRedirectUri(c.env));
    gh = await fetchGitHubUser(ghToken);
    gh.email = await fetchGitHubPrimaryEmail(ghToken);
  } catch (e) {
    console.warn("github sign-in failed", e instanceof Error ? e.message : e);
    return fail("github_error");
  }

  const user = await upsertUser(c.env, gh, now);
  const code = randomToken(32);
  const r = await c.env.DB.prepare(
    "UPDATE auth_states SET code = ?, user_id = ? WHERE state = ? AND code IS NULL AND consumed_at IS NULL AND expires_at > ?",
  )
    .bind(await sha256Hex(code), user.id, q.state, now)
    .run();
  if (r.meta.changes !== 1) throw badRequest("This sign-in link was already used.", "INVALID_STATE");
  return appRedirect(c.env, { code, state: q.state });
}

/** Creates or refreshes the user row; first sign-in also creates the personal org (id = user id). */
export async function upsertUser(env: Env, gh: GitHubUser, now: number): Promise<ApiUser> {
  const row = await env.DB.prepare(
    `INSERT INTO users (id, github_id, login, name, avatar_url, email, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT(github_id) DO UPDATE SET login = excluded.login, name = excluded.name, avatar_url = excluded.avatar_url,
       email = COALESCE(excluded.email, users.email)
     RETURNING id, login, name, avatar_url`,
  )
    .bind(uuidv7(now), gh.id, gh.login, gh.name, gh.avatarUrl, gh.email ?? null, now)
    .first<{ id: string; login: string; name: string | null; avatar_url: string | null }>();
  if (!row) throw new ApiError(500, "INTERNAL", "Could not store the user.");
  await env.DB.batch([
    env.DB.prepare("INSERT INTO orgs (id, name, kind, created_at) VALUES (?, ?, 'personal', ?) ON CONFLICT(id) DO NOTHING").bind(
      row.id,
      row.login,
      now,
    ),
    env.DB.prepare("INSERT INTO memberships (org_id, user_id, role, joined_at) VALUES (?, ?, 'owner', ?) ON CONFLICT DO NOTHING").bind(
      row.id,
      row.id,
      now,
    ),
    env.DB.prepare("INSERT INTO user_revisions (user_id, revision) VALUES (?, 0) ON CONFLICT(user_id) DO NOTHING").bind(row.id),
  ]);
  return { id: row.id, login: row.login, name: row.name, avatarUrl: row.avatar_url };
}

async function loadUser(env: Env, userId: string): Promise<ApiUser> {
  const u = await env.DB.prepare("SELECT id, login, name, avatar_url FROM users WHERE id = ?")
    .bind(userId)
    .first<{ id: string; login: string; name: string | null; avatar_url: string | null }>();
  if (!u) throw unauthenticated("The account no longer exists.", "SESSION_REVOKED");
  return { id: u.id, login: u.login, name: u.name, avatarUrl: u.avatar_url };
}

async function issueTokens(env: Env, user: ApiUser, sessionId: string, now: number, extra: D1PreparedStatement[] = []) {
  const refreshToken = randomToken(32, REFRESH_PREFIX);
  await env.DB.batch([
    ...extra,
    env.DB.prepare("INSERT INTO refresh_tokens (hash, device_session_id, expires_at) VALUES (?, ?, ?)").bind(
      await sha256Hex(refreshToken),
      sessionId,
      now + REFRESH_TOKEN_TTL_MS,
    ),
  ]);
  const { token } = await signAccessToken(env, { sub: user.id, sid: sessionId, now });
  const body: TokenResponse = {
    accessToken: token,
    refreshToken,
    expiresIn: ACCESS_TOKEN_TTL_SECONDS,
    tokenType: "Bearer",
    user,
    deviceId: sessionId,
  };
  return body;
}

/** POST /v1/auth/token {code, verifier} → token pair. The one-time code is burned on any attempt. */
export async function exchangeToken(c: AppContext): Promise<Response> {
  const body = await readJson(c, TokenBody, 4096);
  const now = Date.now();
  const codeHash = await sha256Hex(body.code);
  const st = await c.env.DB.prepare(
    "SELECT state, challenge, device_name, user_id, expires_at, consumed_at FROM auth_states WHERE code = ?",
  )
    .bind(codeHash)
    .first<{ state: string; challenge: string; device_name: string; user_id: string | null; expires_at: number; consumed_at: number | null }>();
  const invalid = () => badRequest("The sign-in code is invalid, expired or already used.", "INVALID_GRANT");
  if (!st || st.consumed_at !== null || st.expires_at <= now || !st.user_id) throw invalid();

  const consumed = await c.env.DB.prepare("UPDATE auth_states SET consumed_at = ? WHERE state = ? AND consumed_at IS NULL")
    .bind(now, st.state)
    .run();
  if (consumed.meta.changes !== 1) throw invalid();
  if (!(await timingSafeEqual(await pkceChallenge(body.verifier), st.challenge))) throw invalid();

  const user = await loadUser(c.env, st.user_id);
  const sessionId = uuidv7(now);
  const tokens = await issueTokens(c.env, user, sessionId, now, [
    c.env.DB.prepare(
      "INSERT INTO device_sessions (id, user_id, device_name, created_at, last_seen_at) VALUES (?, ?, ?, ?, ?)",
    ).bind(sessionId, user.id, st.device_name, now, now),
  ]);
  return json(tokens);
}

/** POST /v1/auth/refresh {refreshToken} → new pair. Reusing a rotated token revokes the device session. */
export async function refreshToken(c: AppContext): Promise<Response> {
  const body = await readJson(c, RefreshBody, 4096);
  const now = Date.now();
  const hash = await sha256Hex(body.refreshToken);
  const row = await c.env.DB.prepare(
    `SELECT t.device_session_id AS sid, t.expires_at, t.rotated_at, s.user_id, s.revoked_at
       FROM refresh_tokens t JOIN device_sessions s ON s.id = t.device_session_id
      WHERE t.hash = ?`,
  )
    .bind(hash)
    .first<{ sid: string; expires_at: number; rotated_at: number | null; user_id: string; revoked_at: number | null }>();
  if (!row) throw unauthenticated("The refresh token is not valid.", "INVALID_REFRESH_TOKEN");
  if (row.revoked_at !== null) throw unauthenticated("This device session has been signed out.", "SESSION_REVOKED");
  if (row.rotated_at !== null) {
    await revokeDeviceSession(c.env, row.sid, row.user_id, now, "refresh token reuse");
    throw unauthenticated("The refresh token was already used; this device has been signed out.", "REFRESH_TOKEN_REUSED");
  }
  if (row.expires_at <= now) throw unauthenticated("The refresh token has expired.", "INVALID_REFRESH_TOKEN");

  // Rotate atomically: only one caller can flip rotated_at; a concurrent loser is treated as reuse.
  const rotated = await c.env.DB.prepare("UPDATE refresh_tokens SET rotated_at = ? WHERE hash = ? AND rotated_at IS NULL")
    .bind(now, hash)
    .run();
  if (rotated.meta.changes !== 1) {
    await revokeDeviceSession(c.env, row.sid, row.user_id, now, "concurrent refresh token reuse");
    throw unauthenticated("The refresh token was already used; this device has been signed out.", "REFRESH_TOKEN_REUSED");
  }
  const user = await loadUser(c.env, row.user_id);
  const tokens = await issueTokens(c.env, user, row.sid, now, [
    c.env.DB.prepare("UPDATE device_sessions SET last_seen_at = ? WHERE id = ?").bind(now, row.sid),
  ]);
  return json(tokens);
}

/** POST /v1/auth/signout — revokes the calling device session. */
export async function signOut(c: AppContext): Promise<Response> {
  const auth = c.get("auth");
  await revokeDeviceSession(c.env, auth.sid, auth.sub, Date.now(), "signed out");
  return json({});
}

/**
 * Revokes a device session: marks it revoked, deletes its refresh tokens and disconnects every live
 * socket opened with it: its uplink sockets (UserHub), its own relay host socket, and the relay
 * client connections it holds to any of the user's other hosts. Relay hosts are keyed by device
 * session id, so the candidates are the user's live sessions plus the revoked one. Access tokens
 * stop working immediately because device-token routes check the session on every request.
 */
/**
 * A relay host socket stays open only while its device keeps presenting access tokens (re-auth), and
 * every token issuance (sign-in or refresh) stamps device_sessions.last_seen_at. So a session not
 * seen for longer than one token lifetime plus the socket grace cannot be hosting; the margin absorbs
 * clock differences between the Worker and Durable Objects.
 */
const RELAY_HOST_RECENCY_MS = ACCESS_TOKEN_TTL_SECONDS * 1000 + SOCKET_EXPIRY_GRACE_MS + 5 * 60 * 1000;

export async function revokeDeviceSession(env: Env, sid: string, userId: string, now: number, reason: string): Promise<void> {
  const [, , hosts] = await env.DB.batch<{ id: string }>([
    env.DB.prepare("UPDATE device_sessions SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL").bind(now, sid),
    env.DB.prepare("DELETE FROM refresh_tokens WHERE device_session_id = ?").bind(sid),
    env.DB.prepare(
      "SELECT id FROM device_sessions WHERE user_id = ? AND ((revoked_at IS NULL AND last_seen_at >= ?) OR id = ?)",
    ).bind(userId, now - RELAY_HOST_RECENCY_MS, sid),
  ]);
  const hostIds = new Set((hosts?.results ?? []).map((r) => r.id));
  hostIds.add(sid);
  const kicks: Promise<unknown>[] = [env.USER_HUB.get(env.USER_HUB.idFromName(userId)).closeDeviceSession(sid, reason)];
  for (const id of hostIds) kicks.push(env.RELAY_HOST.get(env.RELAY_HOST.idFromName(id)).closeSession(sid, reason));
  for (const r of await Promise.allSettled(kicks)) {
    if (r.status === "rejected") console.warn("could not disconnect revoked session", r.reason);
  }
}

/** Deletes expired auth states and refresh tokens (cron). */
export async function sweepExpired(env: Env, now = Date.now()): Promise<void> {
  await env.DB.batch([
    env.DB.prepare("DELETE FROM auth_states WHERE expires_at <= ?").bind(now),
    env.DB.prepare("DELETE FROM refresh_tokens WHERE expires_at <= ? OR (rotated_at IS NOT NULL AND rotated_at <= ?)").bind(
      now,
      now - REFRESH_TOKEN_TTL_MS,
    ),
  ]);
}
