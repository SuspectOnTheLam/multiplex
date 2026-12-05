/**
 * Metadata sync (protocols.md §4 REST):
 *   POST /v1/sync/push {deviceId, changes} → {accepted, revision, conflicts}
 *   GET  /v1/sync/pull?after=N[&limit=L]   → {changes, revision, hasMore}
 *
 * Per (user, entity, id) the highest client `revision` wins. Each push that changes anything is
 * committed atomically in one D1 batch and gets exactly one new server revision (the user's sync
 * cursor), so a pull page never splits a push and `after` cursors never skip rows.
 */
import { z } from "zod";
import type { Env } from "../env";
import { json, type AppContext } from "../app";
import { utf8Length } from "../lib/crypto";
import { clientId, queryInt, readJson, readQuery } from "../lib/validate";

export const ENTITIES = ["repo", "workspace", "session", "section"] as const;
export type EntityKind = (typeof ENTITIES)[number];
export const MAX_CHANGES_PER_PUSH = 200;
export const MAX_DATA_BYTES = 16 * 1024;
export const MAX_PUSH_BYTES = 1024 * 1024;
export const DEFAULT_PULL_LIMIT = 500;
export const MAX_PULL_LIMIT = 1000;
/** Fan-out events carry entity data only while the whole event stays under this size. */
const MAX_EVENT_DATA_BYTES = 256 * 1024;

const Change = z
  .strictObject({
    entity: z.enum(ENTITIES),
    id: clientId,
    revision: z.number().int().min(0).max(Number.MAX_SAFE_INTEGER),
    deleted: z.boolean().optional(),
    data: z.record(z.string(), z.unknown()).optional(),
  })
  .superRefine((c, ctx) => {
    if (c.deleted && c.data !== undefined) ctx.addIssue({ code: "custom", message: "a deleted change must not carry data" });
    if (!c.deleted && c.data === undefined) ctx.addIssue({ code: "custom", message: "data is required unless deleted" });
    if (c.data !== undefined && utf8Length(JSON.stringify(c.data)) > MAX_DATA_BYTES) {
      ctx.addIssue({ code: "custom", message: `data exceeds ${MAX_DATA_BYTES} bytes` });
    }
  });
export type Change = z.infer<typeof Change>;

const PushBody = z.strictObject({
  deviceId: clientId,
  changes: z.array(Change).max(MAX_CHANGES_PER_PUSH),
});

const PullQuery = z.object({
  after: queryInt(0, Number.MAX_SAFE_INTEGER).optional(),
  limit: queryInt(1, MAX_PULL_LIMIT).optional(),
});

export interface WireChange {
  entity: EntityKind;
  id: string;
  revision: number;
  deleted?: true;
  data?: Record<string, unknown>;
  serverRevision: number;
  /** The device session that pushed this revision (stamped by the server from the token's sid). */
  deviceId?: string;
}

interface Row {
  entity: EntityKind;
  id: string;
  revision: number;
  deleted: number;
  data: string | null;
  server_revision: number;
  device_id: string | null;
}

const toWire = (r: Row): WireChange => ({
  entity: r.entity,
  id: r.id,
  revision: r.revision,
  ...(r.deleted ? { deleted: true as const } : { data: r.data ? (JSON.parse(r.data) as Record<string, unknown>) : {} }),
  serverRevision: r.server_revision,
  ...(r.device_id ? { deviceId: r.device_id } : {}),
});

const keyOf = (entity: string, id: string) => `${entity}\u0000${id}`;

/** Current stored revisions for the given changes, keyed by entity+id. One indexed query per entity kind. */
async function storedRevisions(db: D1Database, userId: string, changes: readonly Change[]): Promise<Map<string, number>> {
  const byEntity = new Map<EntityKind, string[]>();
  for (const c of changes) {
    const list = byEntity.get(c.entity) ?? [];
    list.push(c.id);
    byEntity.set(c.entity, list);
  }
  const stmts = [...byEntity].map(([entity, ids]) =>
    db
      .prepare("SELECT entity, id, revision FROM sync_entities WHERE user_id = ? AND entity = ? AND id IN (SELECT value FROM json_each(?))")
      .bind(userId, entity, JSON.stringify(ids)),
  );
  const out = new Map<string, number>();
  if (!stmts.length) return out;
  for (const res of await db.batch<{ entity: string; id: string; revision: number }>(stmts)) {
    for (const r of res.results) out.set(keyOf(r.entity, r.id), r.revision);
  }
  return out;
}

async function currentRevision(db: D1Database, userId: string): Promise<number> {
  const r = await db.prepare("SELECT revision FROM user_revisions WHERE user_id = ?").bind(userId).first<{ revision: number }>();
  return r?.revision ?? 0;
}

export interface PushResult {
  accepted: number;
  revision: number;
  conflicts: { entity: EntityKind; id: string; revision: number }[];
  applied: WireChange[];
}

export async function applyPush(
  env: Env,
  userId: string,
  changes: readonly Change[],
  now = Date.now(),
  deviceId: string | null = null,
): Promise<PushResult> {
  // Collapse duplicates within one push: the highest revision wins (last one on ties).
  const latest = new Map<string, Change>();
  for (const c of changes) {
    const k = keyOf(c.entity, c.id);
    const prev = latest.get(k);
    if (!prev || c.revision >= prev.revision) latest.set(k, c);
  }
  const unique = [...latest.values()];
  const stored = await storedRevisions(env.DB, userId, unique);
  // Revisions only grow, so a change that is stale now stays stale: no need to write it.
  const candidates = unique.filter((c) => {
    const s = stored.get(keyOf(c.entity, c.id));
    return s === undefined || c.revision > s;
  });

  let revision: number;
  const applied: WireChange[] = [];
  if (candidates.length) {
    const db = env.DB;
    const stmts: D1PreparedStatement[] = [
      db
        .prepare(
          `INSERT INTO user_revisions (user_id, revision) VALUES (?, 1)
           ON CONFLICT(user_id) DO UPDATE SET revision = revision + 1 RETURNING revision`,
        )
        .bind(userId),
    ];
    for (const c of candidates) {
      stmts.push(
        db
          .prepare(
            `INSERT INTO sync_entities (user_id, entity, id, revision, deleted, data, server_revision, updated_at, device_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, (SELECT revision FROM user_revisions WHERE user_id = ?1), ?7, ?8)
             ON CONFLICT(user_id, entity, id) DO UPDATE SET
               revision = excluded.revision, deleted = excluded.deleted, data = excluded.data,
               server_revision = excluded.server_revision, updated_at = excluded.updated_at, device_id = excluded.device_id
             WHERE excluded.revision > sync_entities.revision
             RETURNING entity, id`,
          )
          .bind(userId, c.entity, c.id, c.revision, c.deleted ? 1 : 0, c.deleted ? null : JSON.stringify(c.data ?? {}), now, deviceId),
      );
    }
    const results = await db.batch<{ revision?: number; entity?: string; id?: string }>(stmts);
    revision = results[0]!.results[0]!.revision!;
    const won = new Set<string>();
    for (const r of results.slice(1)) for (const row of r.results) won.add(keyOf(row.entity!, row.id!));
    for (const c of candidates) {
      if (!won.has(keyOf(c.entity, c.id))) continue;
      applied.push({
        entity: c.entity,
        id: c.id,
        revision: c.revision,
        ...(c.deleted ? { deleted: true as const } : { data: c.data ?? {} }),
        serverRevision: revision,
        ...(deviceId ? { deviceId } : {}),
      });
    }
  } else {
    revision = await currentRevision(env.DB, userId);
  }

  const appliedKeys = new Set(applied.map((a) => keyOf(a.entity, a.id)));
  const rejected = unique.filter((c) => !appliedKeys.has(keyOf(c.entity, c.id)));
  const conflicts: PushResult["conflicts"] = [];
  if (rejected.length) {
    const now2 = await storedRevisions(env.DB, userId, rejected);
    for (const c of rejected) {
      conflicts.push({ entity: c.entity, id: c.id, revision: now2.get(keyOf(c.entity, c.id)) ?? c.revision });
    }
  }
  return { accepted: applied.length, revision, conflicts, applied };
}

export async function syncPush(c: AppContext): Promise<Response> {
  const { sub, sid } = c.get("auth");
  const body = await readJson(c, PushBody, MAX_PUSH_BYTES);
  // The pushing device is the token's device session, whatever the body claims.
  const result = await applyPush(c.env, sub, body.changes, Date.now(), sid);
  if (result.applied.length) {
    // Fan out to the user's other devices. The push is already committed; a fan-out failure only
    // means devices repair the gap with /v1/sync/pull, so it must not fail the request.
    let changes: WireChange[] = result.applied;
    let partial = false;
    if (utf8Length(JSON.stringify(changes)) > MAX_EVENT_DATA_BYTES) {
      changes = changes.map(({ data: _d, ...rest }) => rest);
      partial = true;
    }
    const event = { revision: result.revision, deviceId: sid, sessionId: sid, changes, ...(partial ? { partial: true } : {}) };
    // One retry for transient Durable Object errors. A duplicate (first attempt landed, reply lost)
    // is harmless: clients ignore revisions they already have. If both fail, the UserHub sees the
    // revision skip on the next push and signals a sync gap then; reconnecting devices compare
    // welcome.revision with their own.
    for (let attempt = 0; attempt < 2; attempt++) {
      try {
        await c.env.USER_HUB.get(c.env.USER_HUB.idFromName(sub)).publish("sync", event);
        break;
      } catch (e) {
        console.warn(`sync fan-out failed (attempt ${attempt + 1})`, e);
      }
    }
  }
  return json({ accepted: result.accepted, revision: result.revision, conflicts: result.conflicts });
}

export interface PullResult {
  changes: WireChange[];
  revision: number;
  hasMore: boolean;
}

export async function pullChanges(env: Env, userId: string, after: number, limit: number): Promise<PullResult> {
  const db = env.DB;
  // One batch = one consistent snapshot of the head and the page.
  const [headRes, pageRes] = await db.batch<Record<string, unknown>>([
    db.prepare("SELECT revision FROM user_revisions WHERE user_id = ?").bind(userId),
    db
      .prepare(
        `SELECT entity, id, revision, deleted, data, server_revision, device_id FROM sync_entities
          WHERE user_id = ? AND server_revision > ? ORDER BY server_revision, entity, id LIMIT ?`,
      )
      .bind(userId, after, limit + 1),
  ]);
  const head = (headRes!.results[0] as { revision: number } | undefined)?.revision ?? 0;
  let rows = pageRes!.results as unknown as Row[];
  if (rows.length <= limit) {
    return { changes: rows.map(toWire), revision: head, hasMore: false };
  }
  // Never split one server revision across pages: finish the boundary revision's group.
  const boundary = rows[limit - 1]!.server_revision;
  rows = rows.slice(0, limit).filter((r) => r.server_revision < boundary);
  const group = await db
    .prepare(
      `SELECT entity, id, revision, deleted, data, server_revision, device_id FROM sync_entities
        WHERE user_id = ? AND server_revision = ? ORDER BY entity, id`,
    )
    .bind(userId, boundary)
    .all<Row>();
  rows = rows.concat(group.results);
  return { changes: rows.map(toWire), revision: boundary, hasMore: boundary < head };
}

export async function syncPull(c: AppContext): Promise<Response> {
  const q = readQuery(c, PullQuery);
  return json(await pullChanges(c.env, c.get("auth").sub, q.after ?? 0, q.limit ?? DEFAULT_PULL_LIMIT));
}
