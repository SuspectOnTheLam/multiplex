/**
 * Access-token lifetime for long-lived sockets (uplink and relay).
 *
 * A socket is authorized by the access token presented when it opened (and, for the uplink, the
 * hello token). That token lives 15 minutes, so a socket may only outlive it by re-proving itself:
 * the client sends {"type":"auth","token":"<fresh access JWT>"} for the same device session before
 * the current token expires, and the server answers {"type":"authed","exp":<unix seconds>}.
 * A socket whose token expired more than SOCKET_EXPIRY_GRACE_MS ago is closed with 4401.
 */
import type { Env } from "../env";
import { JwtError, hasScope, verifyAccessToken, type AccessClaims } from "./jwt";

/** Tolerance for clock skew and a refresh that is in flight when the token expires. */
export const SOCKET_EXPIRY_GRACE_MS = 30_000;

/** Close code for sockets whose access token expired without a re-auth (both uplink and relay). */
export const CLOSE_TOKEN_EXPIRED = 4401;

/** When a socket authorized by a token expiring at `exp` (unix seconds) must be closed. */
export function socketDeadline(exp: number): number {
  return exp * 1000 + SOCKET_EXPIRY_GRACE_MS;
}

/** Parses the x-mx-token-exp header the Worker adds to internal upgrade requests. */
export function parseTokenExp(header: string | null): number | null {
  if (!header || !/^\d{1,12}$/.test(header)) return null;
  return Number(header);
}

export class SocketAuthError extends Error {}

/**
 * Verifies a re-auth token for an open socket: valid signature and claims, same user, same device
 * session, the required scope, and a device session that is still live in D1.
 */
export async function reauthenticate(
  env: Env,
  token: unknown,
  expect: { userId: string; sid: string; scope: string },
): Promise<AccessClaims> {
  let claims: AccessClaims;
  try {
    claims = await verifyAccessToken(env, typeof token === "string" ? token : "");
  } catch (e) {
    throw new SocketAuthError(e instanceof JwtError ? e.message : "invalid token");
  }
  if (claims.sub !== expect.userId) throw new SocketAuthError("token belongs to another user");
  if (claims.sid !== expect.sid) throw new SocketAuthError("token belongs to another device session");
  if (!hasScope(claims, expect.scope)) throw new SocketAuthError(`token lacks scope "${expect.scope}"`);
  await assertSessionLive(env, claims.sid, expect.userId);
  return claims;
}

/** Throws SocketAuthError unless the device session exists, belongs to `userId` and is not revoked. */
export async function assertSessionLive(env: Env, sid: string, userId: string): Promise<void> {
  const s = await env.DB.prepare("SELECT revoked_at FROM device_sessions WHERE id = ? AND user_id = ?")
    .bind(sid, userId)
    .first<{ revoked_at: number | null }>();
  if (!s || s.revoked_at !== null) throw new SocketAuthError("device session signed out");
}
