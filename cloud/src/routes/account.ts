/**
 * Account routes (protocols.md §5.9): revoke another device, export everything the cloud keeps
 * about the user, and share links for loadouts and themes.
 */
import { z } from "zod";
import { json, type AppContext } from "../app";
import { ApiError, conflict, notFound } from "../lib/errors";
import { randomToken, utf8Length } from "../lib/crypto";
import { readJson } from "../lib/validate";
import { revokeDeviceSession } from "./auth";
import { escapeHtml, htmlPage } from "./orgs";

export const MAX_SHARE_BYTES = 32 * 1024;
const shareId = z.string().regex(/^[A-Za-z0-9_-]{8,64}$/);
const deviceId = z.string().min(1).max(128).regex(/^[A-Za-z0-9._:-]+$/);

/** DELETE /v1/devices/:id → {}: revokes one of the caller's other device sessions. */
export async function revokeDevice(c: AppContext): Promise<Response> {
  const { sub, sid } = c.get("auth");
  const parsed = deviceId.safeParse(c.req.param("id"));
  if (!parsed.success) throw notFound("No such device.", "DEVICE_NOT_FOUND");
  const id = parsed.data;
  if (id === sid) throw conflict("This is the device making the request; sign out instead.", "CURRENT_DEVICE");
  const row = await c.env.DB.prepare("SELECT user_id, revoked_at FROM device_sessions WHERE id = ?")
    .bind(id)
    .first<{ user_id: string; revoked_at: number | null }>();
  // Someone else's device answers like a missing one.
  if (!row || row.user_id !== sub || row.revoked_at !== null) throw notFound("No such device.", "DEVICE_NOT_FOUND");
  await revokeDeviceSession(c.env, id, sub, Date.now(), "revoked from another device");
  return json({});
}

/** GET /v1/export → {user, orgs, devices, syncEntities, shares, exportedAt}. */
export async function exportData(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const db = c.env.DB;
  const [user, orgs, devices, entities, shares] = await db.batch<Record<string, unknown>>([
    db.prepare("SELECT id, github_id, login, name, avatar_url, email, created_at FROM users WHERE id = ?").bind(sub),
    db
      .prepare(
        `SELECT o.id, o.name, o.kind, o.plan, o.created_at, m.role, m.joined_at FROM memberships m
           JOIN orgs o ON o.id = m.org_id WHERE m.user_id = ? ORDER BY o.created_at`,
      )
      .bind(sub),
    db
      .prepare("SELECT id, device_name, created_at, last_seen_at, revoked_at FROM device_sessions WHERE user_id = ? ORDER BY created_at")
      .bind(sub),
    db
      .prepare(
        `SELECT entity, id, revision, deleted, data, server_revision, updated_at, device_id FROM sync_entities
          WHERE user_id = ? ORDER BY server_revision, entity, id`,
      )
      .bind(sub),
    db.prepare("SELECT id, kind, data, created_at FROM shares WHERE user_id = ? ORDER BY created_at").bind(sub),
  ]);
  const u = user!.results[0] as Record<string, unknown> | undefined;
  if (!u) throw notFound("User not found.");
  const parse = (s: unknown) => {
    if (typeof s !== "string") return null;
    try {
      return JSON.parse(s) as unknown;
    } catch {
      return null;
    }
  };
  const body = {
    exportedAt: Date.now(),
    user: {
      id: u.id,
      githubId: u.github_id,
      login: u.login,
      name: u.name,
      avatarUrl: u.avatar_url,
      email: u.email,
      createdAt: u.created_at,
    },
    orgs: orgs!.results.map((o) => ({
      id: o.id,
      name: o.name,
      kind: o.kind,
      plan: o.plan,
      role: o.role,
      createdAt: o.created_at,
      joinedAt: o.joined_at,
    })),
    devices: devices!.results.map((d) => ({
      id: d.id,
      name: d.device_name,
      createdAt: d.created_at,
      lastSeenAt: d.last_seen_at,
      revokedAt: d.revoked_at,
    })),
    syncEntities: entities!.results.map((e) => ({
      entity: e.entity,
      id: e.id,
      revision: e.revision,
      deleted: e.deleted === 1,
      data: parse(e.data),
      serverRevision: e.server_revision,
      updatedAt: e.updated_at,
      deviceId: e.device_id,
    })),
    shares: shares!.results.map((s) => ({ id: s.id, kind: s.kind, data: parse(s.data), createdAt: s.created_at })),
  };
  return json(body, 200, { "Content-Disposition": 'attachment; filename="multiplex-export.json"' });
}

const ShareBody = z.strictObject({
  kind: z.enum(["loadout", "theme"]),
  data: z.record(z.string(), z.unknown()),
});

/** POST /v1/shares {kind, data} → {id, url}. `data` (JSON) is at most 32 KiB. */
export async function createShare(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const body = await readJson(c, ShareBody, MAX_SHARE_BYTES + 1024);
  const data = JSON.stringify(body.data);
  if (utf8Length(data) > MAX_SHARE_BYTES) {
    throw new ApiError(413, "PAYLOAD_TOO_LARGE", `Shared data exceeds ${MAX_SHARE_BYTES} bytes.`);
  }
  const id = randomToken(12);
  await c.env.DB.prepare("INSERT INTO shares (id, user_id, kind, data, created_at) VALUES (?, ?, ?, ?, ?)")
    .bind(id, sub, body.kind, data, Date.now())
    .run();
  return json({ id, url: `${c.env.PUBLIC_ORIGIN}/s/${id}` }, 201);
}

async function loadShare(c: AppContext) {
  const parsed = shareId.safeParse(c.req.param("id"));
  if (!parsed.success) return null;
  return c.env.DB.prepare("SELECT id, kind, data, created_at FROM shares WHERE id = ?")
    .bind(parsed.data)
    .first<{ id: string; kind: "loadout" | "theme"; data: string; created_at: number }>();
}

/** GET /v1/shares/:id (public) → {kind, data, createdAt}. */
export async function getShare(c: AppContext): Promise<Response> {
  const row = await loadShare(c);
  if (!row) throw notFound("No such share link.", "SHARE_NOT_FOUND");
  return json({ kind: row.kind, data: JSON.parse(row.data) as unknown, createdAt: row.created_at }, 200, {
    "Access-Control-Allow-Origin": "*",
    "Cache-Control": "public, max-age=300",
  });
}

/** The app link that opens a share. */
export const shareDeepLink = (kind: "loadout" | "theme", id: string) =>
  kind === "loadout" ? `multiplex://equip-loadout?share=${id}` : `multiplex://use-theme?share=${id}`;

/** GET /s/:id (public): a small page with an "Open in Multiplex" link. */
export async function sharePage(c: AppContext): Promise<Response> {
  const row = await loadShare(c);
  if (!row) return htmlPage("Link not found", "<p>This Multiplex link doesn't exist or was removed.</p>", 404);
  let name = "";
  try {
    const data = JSON.parse(row.data) as Record<string, unknown>;
    if (typeof data.name === "string") name = data.name.slice(0, 80);
  } catch {
    // Unnamed.
  }
  const what = row.kind === "loadout" ? "model loadout" : "theme";
  const title = name ? `${name} · Multiplex ${what}` : `A Multiplex ${what}`;
  const body = `<p>Someone shared a ${what}${name ? ` named <strong>${escapeHtml(name)}</strong>` : ""} with you.</p>
<p>Open it in Multiplex to preview and add it.</p>
<a class="button" href="${escapeHtml(shareDeepLink(row.kind, row.id))}">Open in Multiplex</a>`;
  return htmlPage(title, body);
}
