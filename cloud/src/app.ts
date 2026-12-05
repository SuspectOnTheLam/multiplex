/**
 * Route table plumbing. Every route declares its access policy in one table (src/routes.ts);
 * buildApp() registers them and assertAccessTable() refuses to start if any registered route
 * lacks a valid policy (design.md B3 "Route contract").
 */
import { Hono, type Context, type MiddlewareHandler } from "hono";
import type { Env } from "./env";
import { ApiError, errorResponse, notFound, unauthenticated, forbidden } from "./lib/errors";
import { DEVICE_SCOPES, JwtError, hasScope, verifyAccessToken, type AccessClaims, type Scope } from "./lib/jwt";

export type Access =
  /** Anyone. */
  | { kind: "public" }
  /** A device access token (EdDSA JWT, kind "device") carrying `scope`, for a live device session. */
  | { kind: "device"; scope: Scope }
  /** A cloud container presenting its per-workspace secret; verified by the target Durable Object. */
  | { kind: "workspace-secret" }
  /**
   * M4 foundation: anyone, but a bearer token, when sent, must be a valid device token carrying
   * `scope` (then `c.get("auth")` is set; read it with `optionalAuth(c)`). For public routes that
   * also serve signed-in users (`POST /v1/feedback`, public artifact content and comments).
   */
  | { kind: "optionalDevice"; scope: Scope };

export type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

export interface AppVariables {
  auth: AccessClaims;
}
export type AppEnv = { Bindings: Env; Variables: AppVariables };
export type AppContext = Context<AppEnv>;
export type Handler = (c: AppContext) => Response | Promise<Response>;

export interface RouteDef {
  method: Method;
  path: string;
  access: Access;
  handler: Handler;
  /** One line for humans; also documents the route in the table. */
  summary: string;
}

const ACCESS_KINDS = new Set(["public", "device", "workspace-secret", "optionalDevice"]);

export function validateAccess(access: unknown): access is Access {
  if (!access || typeof access !== "object") return false;
  const a = access as Record<string, unknown>;
  if (typeof a.kind !== "string" || !ACCESS_KINDS.has(a.kind)) return false;
  if (a.kind === "device" || a.kind === "optionalDevice") {
    return typeof a.scope === "string" && (DEVICE_SCOPES as readonly string[]).includes(a.scope);
  }
  return true;
}

/**
 * Throws unless every route registered on `app` has exactly one table entry with a valid policy,
 * and every table entry is registered. Middleware (`app.use`) registrations are method "ALL".
 */
export function assertAccessTable(app: Hono<any>, table: readonly RouteDef[]): void {
  const problems: string[] = [];
  const key = (m: string, p: string) => `${m} ${p}`;
  const declared = new Map<string, RouteDef>();
  for (const r of table) {
    const k = key(r.method, r.path);
    if (declared.has(k)) problems.push(`duplicate route ${k}`);
    declared.set(k, r);
    if (!validateAccess(r.access)) problems.push(`route ${k} has no valid access policy`);
    if (typeof r.handler !== "function") problems.push(`route ${k} has no handler`);
  }
  const registered = new Set<string>();
  for (const r of app.routes) {
    if (r.method === "ALL") continue;
    const k = key(r.method, r.path);
    registered.add(k);
    if (!declared.has(k)) problems.push(`route ${k} is registered without an access policy`);
  }
  for (const k of declared.keys()) if (!registered.has(k)) problems.push(`route ${k} is declared but not registered`);
  if (problems.length) throw new Error(`Access table assertion failed:\n- ${problems.join("\n- ")}`);
}

function bearer(c: AppContext): string | undefined {
  const h = c.req.header("authorization");
  if (!h) return undefined;
  const m = /^Bearer\s+([A-Za-z0-9._~+/=-]+)$/i.exec(h.trim());
  return m?.[1];
}

/** Verifies a device access token and that its device session is still live. */
export async function authenticateDevice(env: Env, token: string | undefined): Promise<AccessClaims> {
  if (!token) throw unauthenticated();
  let claims: AccessClaims;
  try {
    claims = await verifyAccessToken(env, token);
  } catch (e) {
    if (e instanceof JwtError) {
      if (e.reason === "config") throw e;
      throw unauthenticated(e.message, e.reason === "expired" ? "TOKEN_EXPIRED" : "INVALID_TOKEN");
    }
    throw e;
  }
  const row = await env.DB.prepare("SELECT user_id, revoked_at FROM device_sessions WHERE id = ?")
    .bind(claims.sid)
    .first<{ user_id: string; revoked_at: number | null }>();
  if (!row || row.revoked_at !== null || row.user_id !== claims.sub) {
    throw unauthenticated("This device session has been signed out.", "SESSION_REVOKED");
  }
  return claims;
}

function accessMiddleware(access: Access): MiddlewareHandler<AppEnv> {
  switch (access.kind) {
    case "public":
      return async (_c, next) => next();
    case "workspace-secret":
      return async (c, next) => {
        if (!bearer(c)) throw unauthenticated("Workspace secret required.");
        await next();
      };
    case "device":
      return async (c, next) => {
        const claims = await authenticateDevice(c.env, bearer(c));
        if (!hasScope(claims, access.scope)) throw forbidden(`Token lacks scope "${access.scope}".`, "INSUFFICIENT_SCOPE");
        c.set("auth", claims);
        await next();
      };
    case "optionalDevice":
      return async (c, next) => {
        const token = bearer(c);
        if (token !== undefined || c.req.header("authorization")) {
          const claims = await authenticateDevice(c.env, token);
          if (!hasScope(claims, access.scope)) throw forbidden(`Token lacks scope "${access.scope}".`, "INSUFFICIENT_SCOPE");
          c.set("auth", claims);
        }
        await next();
      };
  }
}

/** M4 foundation: the caller's claims on an `optionalDevice` route (undefined when anonymous). */
export function optionalAuth(c: AppContext): AccessClaims | undefined {
  return c.get("auth") as AccessClaims | undefined;
}

export function buildApp(table: readonly RouteDef[]): Hono<AppEnv> {
  const app = new Hono<AppEnv>();

  app.use("*", async (c, next) => {
    await next();
    if (c.res.status === 101) return; // WebSocket upgrades pass through untouched.
    // Responses relayed from Durable Objects have immutable headers; copy before adjusting.
    const res = new Response(c.res.body, c.res);
    res.headers.set("X-Content-Type-Options", "nosniff");
    if (!res.headers.has("Cache-Control")) res.headers.set("Cache-Control", "no-store");
    c.res = res;
  });

  for (const r of table) {
    if (!validateAccess(r.access)) throw new Error(`Access table assertion failed: ${r.method} ${r.path} has no valid access policy`);
    app.on(r.method, r.path, accessMiddleware(r.access), r.handler);
  }

  app.notFound(() => errorResponse(notFound("No such route.")));
  app.onError((err) => {
    if (err instanceof ApiError) return errorResponse(err);
    console.error("unhandled error", err instanceof Error ? (err.stack ?? err.message) : err);
    return errorResponse(new ApiError(500, "INTERNAL", "Internal error."));
  });

  assertAccessTable(app, table);
  return app;
}

/** JSON response helper with explicit cache policy. */
export function json(data: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(data), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store", ...headers },
  });
}

export function requireWebSocket(c: AppContext): void {
  if (c.req.header("upgrade")?.toLowerCase() !== "websocket") {
    throw new ApiError(426, "UPGRADE_REQUIRED", "This endpoint requires a WebSocket upgrade.", { Upgrade: "websocket" });
  }
}
