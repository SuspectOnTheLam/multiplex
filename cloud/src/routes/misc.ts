/** Small read-only routes: health, JWKS, model catalog, /v1/me. */
import { z } from "zod";
import catalogJson from "../../catalog/models.json";
import { json, type AppContext } from "../app";
import { publicJwks } from "../lib/jwt";
import { sha256Hex } from "../lib/crypto";

export const SERVICE_VERSION = "0.1.0";

export const ModelCatalog = z.object({
  schemaVersion: z.literal(1),
  defaultModel: z.string().min(1).optional(),
  models: z
    .array(
      z.strictObject({
        id: z.string().regex(/^[a-z0-9][a-z0-9.-]*$/),
        label: z.string().min(1),
        contextWindow: z.number().int().positive(),
        efforts: z.array(z.enum(["low", "medium", "high", "xhigh", "max"])).optional(),
        status: z.enum(["current", "legacy", "deprecated", "preview"]),
      }),
    )
    .min(1),
});
export type ModelCatalog = z.infer<typeof ModelCatalog>;

/** Validated once at startup; a bad catalog fails the deploy's first request loudly. */
export const MODEL_CATALOG: ModelCatalog = (() => {
  const c = ModelCatalog.parse(catalogJson);
  const ids = new Set(c.models.map((m) => m.id));
  if (ids.size !== c.models.length) throw new Error("model catalog has duplicate ids");
  if (c.defaultModel && !ids.has(c.defaultModel)) throw new Error("model catalog defaultModel is not listed");
  return c;
})();
const CATALOG_BODY = JSON.stringify(MODEL_CATALOG);
let catalogEtag: Promise<string> | undefined;

const PUBLIC_CORS = { "Access-Control-Allow-Origin": "*" };

export function health(_c: AppContext): Response {
  return json({ ok: true, service: "multiplex-api", version: SERVICE_VERSION, time: Date.now() });
}

export async function jwks(c: AppContext): Promise<Response> {
  return json(await publicJwks(c.env), 200, { "Cache-Control": "public, max-age=300", ...PUBLIC_CORS });
}

export async function models(c: AppContext): Promise<Response> {
  catalogEtag ??= sha256Hex(CATALOG_BODY).then((h) => `"${h.slice(0, 32)}"`);
  const etag = await catalogEtag;
  const headers = {
    "Content-Type": "application/json; charset=utf-8",
    "Cache-Control": "public, max-age=3600, stale-while-revalidate=86400",
    ETag: etag,
    ...PUBLIC_CORS,
  };
  const inm = c.req.header("if-none-match");
  if (inm && inm.split(",").some((t) => t.trim() === etag || t.trim() === `W/${etag}`)) {
    return new Response(null, { status: 304, headers });
  }
  return new Response(CATALOG_BODY, { status: 200, headers });
}

/** GET /v1/me → {user, orgs, devices} */
export async function me(c: AppContext): Promise<Response> {
  const { sub, sid } = c.get("auth");
  const [user, orgs, devices] = await c.env.DB.batch<Record<string, unknown>>([
    c.env.DB.prepare("SELECT id, login, name, avatar_url, email FROM users WHERE id = ?").bind(sub),
    c.env.DB.prepare(
      `SELECT o.id, o.name, o.kind, o.plan, m.role FROM memberships m JOIN orgs o ON o.id = m.org_id
        WHERE m.user_id = ? ORDER BY o.kind = 'personal' DESC, o.created_at`,
    ).bind(sub),
    c.env.DB.prepare(
      `SELECT id, device_name, created_at, last_seen_at FROM device_sessions
        WHERE user_id = ? AND revoked_at IS NULL ORDER BY last_seen_at DESC`,
    ).bind(sub),
  ]);
  const u = user!.results[0] as
    | { id: string; login: string; name: string | null; avatar_url: string | null; email: string | null }
    | undefined;
  if (!u) return json({ error: { code: "NOT_FOUND", message: "User not found." } }, 404);
  return json({
    user: { id: u.id, login: u.login, name: u.name, avatarUrl: u.avatar_url, email: u.email },
    orgs: (orgs!.results as { id: string; name: string; kind: string; plan: string; role: string }[]).map((o) => ({
      id: o.id,
      name: o.name,
      kind: o.kind,
      plan: o.plan,
      role: o.role,
    })),
    devices: (devices!.results as { id: string; device_name: string; created_at: number; last_seen_at: number }[]).map((d) => ({
      id: d.id,
      name: d.device_name,
      createdAt: d.created_at,
      lastSeenAt: d.last_seen_at,
      current: d.id === sid,
    })),
  });
}
