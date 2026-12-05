/**
 * Team routes (protocols.md §6.9; owner: team): presence, pokes, shared workspaces with
 * snapshots, activity, watchers and comments, and team notifications.
 *
 * Access rules (on top of the device-token policy in src/routes.ts):
 * - Org routes: the caller must be a member (else 404 ORG_NOT_FOUND) of a team org (a personal
 *   org answers 409 PERSONAL_ORG).
 * - A share is visible to its owner, and to org members when `access` is `org`, or to the users
 *   it was granted to when `access` is `users`. Anyone else, and everyone once it is revoked,
 *   gets 404 SHARE_NOT_FOUND. Only the owner writes (403 NOT_OWNER for other viewers).
 * - A share lives only while its owner belongs to the org: leaving or being removed revokes the
 *   person's shares there (`revokeSharesOf`, from orgs.ts), and a share whose owner is not a
 *   member is treated as revoked everywhere. The departed person's grants and watches go too.
 *   Deleting the org revokes all of its shares first (`revokeSharesOfOrg`, from orgs.ts), so
 *   their snapshots leave R2 and viewers hear about it.
 * - Snapshots are gzip ≤ 5 MiB that inflate to ≤ 16 MiB (else 413), so no viewer's daemon is
 *   asked to inflate more than that.
 * - Notifications never go to their author.
 *
 * Realtime: changes are published on UserHub `team` topics: `{type: "shared", orgId, shareId}`
 * (metadata, access, snapshot, revoke) to the people who may view the share before or after the
 * change (the whole org for `org` access, else the owner and the grantees), `{type: "comments",
 * shareId}` to its viewers, `{type: "notification", notification}` (to its recipient only) and
 * `{type: "presence", …}` (OrgHub, every member).
 */
import { z } from "zod";
import type { Env } from "../env";
import { json, type AppContext } from "../app";
import { ApiError, badRequest, conflict, forbidden, notFound } from "../lib/errors";
import { uuidv7 } from "../lib/ids";
import { clientId, queryInt, readJson, readQuery } from "../lib/validate";
import { visibleRosters } from "../do/org-hub";

/** Snapshots are stored gzipped; larger uploads answer 413. */
export const MAX_SNAPSHOT_BYTES = 5 * 1024 * 1024;
/** A snapshot may inflate to at most this many bytes (413 beyond); viewers' daemons use the same cap. */
export const MAX_SNAPSHOT_INFLATED_BYTES = 16 * 1024 * 1024;
/** One poke per (from, to, org) per this long. */
export const POKE_INTERVAL_MS = 60_000;
export const MAX_COMMENT_CHARS = 4_000;
const MAX_BODY = 64 * 1024;

type Kind = "poke" | "mention" | "comment" | "activity" | "share";

export interface TeamNotification {
  id: string;
  orgId: string;
  kind: Kind;
  actorId: string;
  actorLogin: string;
  shareId?: string;
  title: string;
  body?: string;
  createdAt: number;
  readAt?: number;
}

export interface SharedWorkspace {
  id: string;
  orgId: string;
  ownerId: string;
  ownerLogin: string;
  workspaceId: string;
  deviceId: string;
  title: string;
  branch?: string;
  pr?: unknown;
  status?: string;
  access: "org" | "users";
  userIds?: string[];
  watching: boolean;
  watchers: number;
  snapshotAt?: number;
  mine: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface ShareComment {
  id: string;
  shareId: string;
  userId: string;
  login: string;
  body: string;
  mentions: string[];
  createdAt: number;
}

// ---- validation ----

const idParam = z.string().min(1).max(128).regex(/^[A-Za-z0-9._:-]+$/);

function param(c: AppContext, name: string): string {
  const r = idParam.safeParse(c.req.param(name));
  if (!r.success) throw notFound();
  return r.data;
}

const title = z
  .string()
  .trim()
  .min(1)
  .max(200)
  .refine((s) => !/[\u0000-\u001f\u007f]/.test(s), "must not contain control characters");

/** Metadata the owner's daemon keeps current: branch, PR summary, status label. */
const ShareData = z.strictObject({
  branch: z.string().max(255).optional(),
  pr: z.record(z.string(), z.unknown()).optional(),
  status: z.string().max(40).optional(),
});

const userIds = z.array(clientId).max(200);

const CreateShare = z.strictObject({
  workspaceId: clientId,
  title,
  data: ShareData.optional(),
  access: z.enum(["org", "users"]),
  userIds: userIds.optional(),
});

const PatchShare = z.strictObject({
  title: title.optional(),
  data: ShareData.optional(),
  access: z.enum(["org", "users"]).optional(),
  userIds: userIds.optional(),
});

const PresenceBody = z.strictObject({
  state: z.enum(["active", "idle", "offline"]),
  deviceName: z.string().trim().max(100).optional(),
  shareId: clientId.optional(),
});

const PokeBody = z.strictObject({
  toUserId: clientId,
  message: z.string().trim().max(280).optional(),
  shareId: clientId.optional(),
});

const ActivityBody = z.strictObject({
  kind: z.string().regex(/^[A-Za-z][A-Za-z0-9]{0,39}$/),
  text: z.string().trim().min(1).max(500),
});

const CommentBody = z.strictObject({ body: z.string().trim().min(1).max(MAX_COMMENT_CHARS) });

const ReadBody = z.strictObject({ ids: z.array(clientId).max(500).optional(), all: z.boolean().optional() });

const ListQuery = z.object({ after: clientId.optional(), limit: queryInt(1, 100).optional() });

// ---- org access ----

interface OrgRow {
  id: string;
  name: string;
  kind: "personal" | "team";
  role: string;
}

/** The caller's membership of a team org: 404 ORG_NOT_FOUND for non-members, 409 PERSONAL_ORG. */
async function teamMember(env: Env, orgId: string, userId: string): Promise<OrgRow> {
  const row = await env.DB.prepare(
    `SELECT o.id, o.name, o.kind, m.role FROM orgs o JOIN memberships m ON m.org_id = o.id WHERE o.id = ? AND m.user_id = ?`,
  )
    .bind(orgId, userId)
    .first<OrgRow>();
  if (!row) throw notFound("No such organization.", "ORG_NOT_FOUND");
  if (row.kind === "personal") throw conflict("A personal organization has no team.", "PERSONAL_ORG");
  return row;
}

async function isMember(env: Env, orgId: string, userId: string): Promise<boolean> {
  return !!(await env.DB.prepare("SELECT 1 AS x FROM memberships WHERE org_id = ? AND user_id = ?").bind(orgId, userId).first());
}

async function members(env: Env, orgId: string): Promise<{ id: string; login: string }[]> {
  const { results } = await env.DB.prepare(
    "SELECT u.id, u.login FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.org_id = ?",
  )
    .bind(orgId)
    .all<{ id: string; login: string }>();
  return results;
}

async function login(env: Env, userId: string): Promise<string> {
  const r = await env.DB.prepare("SELECT login FROM users WHERE id = ?").bind(userId).first<{ login: string }>();
  return r?.login ?? "someone";
}

const hub = (env: Env, orgId: string) => env.ORG_HUB.get(env.ORG_HUB.idFromName(orgId));

/** Publishes on the org's members' `team` topic without failing the request. */
async function publishOrg(env: Env, orgId: string, data: unknown): Promise<void> {
  try {
    await hub(env, orgId).publish(orgId, data);
  } catch (e) {
    console.warn("team: org publish failed", e);
  }
}

/** Who may view a share at some point: its access and, for `users` access, the grantees. */
interface Audience {
  access: "org" | "users";
  userIds: readonly string[];
}

/**
 * Publishes on the `team` topic of everyone in any of `audiences` (a share's viewers before and
 * after a change): the whole org when one of them has `org` access, else the owner and the
 * grantees (watchers are always among them). Never fails the request.
 */
async function publishToAudiences(env: Env, orgId: string, ownerId: string, audiences: readonly Audience[], data: unknown): Promise<void> {
  if (audiences.some((a) => a.access === "org")) return publishOrg(env, orgId, data);
  const ids = new Set([ownerId, ...audiences.flatMap((a) => a.userIds)]);
  const results = await Promise.allSettled([...ids].map((id) => env.USER_HUB.get(env.USER_HUB.idFromName(id)).publish("team", data)));
  for (const r of results) if (r.status === "rejected") console.warn("team: viewer publish failed", r.reason);
}

/** Publishes on the `team` topic of the members who may view `s` now. Never fails the request. */
async function publishToViewers(env: Env, s: ShareRow, data: unknown): Promise<void> {
  const userIds = s.access === "users" ? await grantedUsers(env, s.id) : [];
  return publishToAudiences(env, s.org_id, s.owner_id, [{ access: s.access, userIds }], data);
}

// ---- shares ----

interface ShareRow {
  id: string;
  org_id: string;
  owner_id: string;
  owner_login: string;
  device_id: string;
  workspace_id: string;
  title: string;
  data: string;
  access: "org" | "users";
  snapshot_key: string | null;
  snapshot_at: number | null;
  created_at: number;
  updated_at: number;
  revoked_at: number | null;
}

const SHARE_SELECT = `SELECT s.*, u.login AS owner_login FROM shared_workspaces s JOIN users u ON u.id = s.owner_id`;

const shareNotFound = () => notFound("No such shared workspace.", "SHARE_NOT_FOUND");

/**
 * Whether `userId` may view `s`. Both the viewer and the owner must belong to the org: a share
 * whose owner left or was removed is revoked (normally by `revokeSharesOf`; this also covers a
 * removal that happened before that cleanup existed).
 */
async function canView(env: Env, s: ShareRow, userId: string): Promise<boolean> {
  if (s.revoked_at !== null) return false;
  if (!(await isMember(env, s.org_id, s.owner_id))) return false;
  if (s.owner_id === userId) return true;
  if (!(await isMember(env, s.org_id, userId))) return false;
  if (s.access === "org") return true;
  return !!(await env.DB.prepare("SELECT 1 AS x FROM shared_workspace_users WHERE share_id = ? AND user_id = ?")
    .bind(s.id, userId)
    .first());
}

/** A share the caller may view (404 otherwise, including revoked shares). */
async function viewable(env: Env, id: string, userId: string): Promise<ShareRow> {
  const s = await env.DB.prepare(`${SHARE_SELECT} WHERE s.id = ?`).bind(id).first<ShareRow>();
  if (!s || !(await canView(env, s, userId))) throw shareNotFound();
  return s;
}

/** A share the caller owns (403 NOT_OWNER for other viewers, 404 for everyone else). */
async function owned(env: Env, id: string, userId: string): Promise<ShareRow> {
  const s = await viewable(env, id, userId);
  // viewable() already checked that the owner still belongs to the org.
  if (s.owner_id !== userId) throw forbidden("Only the owner can change this shared workspace.", "NOT_OWNER");
  return s;
}

/**
 * Revokes the shares `userId` owns in org `orgId` (with their snapshots) and drops their grants
 * and watches on the org's other shares. Called after someone leaves or is removed from an org,
 * once the membership is gone. Returns how many shares were revoked.
 */
export async function revokeSharesOf(env: Env, orgId: string, userId: string): Promise<number> {
  const { results } = await env.DB.prepare(`${SHARE_SELECT} WHERE s.org_id = ? AND s.owner_id = ? AND s.revoked_at IS NULL`)
    .bind(orgId, userId)
    .all<ShareRow>();
  // Who could see each share, captured before its grants change.
  const audiences = await Promise.all(results.map(async (s) => (s.access === "users" ? grantedUsers(env, s.id) : [])));
  const now = Date.now();
  const inOrg = "share_id IN (SELECT id FROM shared_workspaces WHERE org_id = ?)";
  await env.DB.batch([
    ...results.flatMap((s) => [
      env.DB.prepare("UPDATE shared_workspaces SET revoked_at = ?, updated_at = ?, snapshot_key = NULL, snapshot_at = NULL WHERE id = ?").bind(now, now, s.id),
      env.DB.prepare("DELETE FROM share_watchers WHERE share_id = ?").bind(s.id),
    ]),
    env.DB.prepare(`DELETE FROM share_watchers WHERE user_id = ? AND ${inOrg}`).bind(userId, orgId),
    env.DB.prepare(`DELETE FROM shared_workspace_users WHERE user_id = ? AND ${inOrg}`).bind(userId, orgId),
  ]);
  const keys = results.map((s) => s.snapshot_key).filter((k): k is string => !!k);
  if (keys.length) {
    try {
      await env.BLOBS.delete(keys);
    } catch (e) {
      console.warn("team: snapshot cleanup failed", e);
    }
  }
  await Promise.all(
    results.map((s, i) => publishToAudiences(env, orgId, userId, [{ access: s.access, userIds: audiences[i]! }], { type: "shared", orgId, shareId: s.id })),
  );
  return results.length;
}

/**
 * Revokes every live share of org `orgId` before the org is deleted: deletes their snapshots from
 * R2 (the org row's cascade would otherwise drop the keys and strand the blobs), drops the org's
 * notifications and poke limits (they have no foreign key to the org), and tells each share's
 * viewers with a `shared` event. Must run while the memberships still exist, since the org-wide
 * fan-out reads them. Returns how many shares were revoked.
 */
export async function revokeSharesOfOrg(env: Env, orgId: string): Promise<number> {
  const { results } = await env.DB.prepare(`${SHARE_SELECT} WHERE s.org_id = ? AND s.revoked_at IS NULL`).bind(orgId).all<ShareRow>();
  const audiences = await Promise.all(results.map(async (s) => (s.access === "users" ? grantedUsers(env, s.id) : [])));
  // Every share of the org, revoked ones included: the recorded key, plus the share's usual key
  // in case an upload raced an earlier revoke.
  const { results: all } = await env.DB.prepare("SELECT id, snapshot_key FROM shared_workspaces WHERE org_id = ?")
    .bind(orgId)
    .all<{ id: string; snapshot_key: string | null }>();
  const now = Date.now();
  await env.DB.batch([
    env.DB.prepare(
      "UPDATE shared_workspaces SET revoked_at = COALESCE(revoked_at, ?), updated_at = ?, snapshot_key = NULL, snapshot_at = NULL WHERE org_id = ?",
    ).bind(now, now, orgId),
    env.DB.prepare("DELETE FROM notifications WHERE org_id = ?").bind(orgId),
    env.DB.prepare("DELETE FROM pokes WHERE org_id = ?").bind(orgId),
  ]);
  const keys = [...new Set(all.flatMap((r) => (r.snapshot_key ? [r.snapshot_key, snapshotKey(r.id)] : [snapshotKey(r.id)])))];
  // R2 deletes at most 1000 keys per call.
  for (let i = 0; i < keys.length; i += 1000) {
    try {
      await env.BLOBS.delete(keys.slice(i, i + 1000));
    } catch (e) {
      console.warn("team: snapshot cleanup failed", e);
    }
  }
  await Promise.all(
    results.map((s, i) => publishToAudiences(env, orgId, s.owner_id, [{ access: s.access, userIds: audiences[i]! }], { type: "shared", orgId, shareId: s.id })),
  );
  return results.length;
}

async function grantedUsers(env: Env, shareId: string): Promise<string[]> {
  const { results } = await env.DB.prepare("SELECT user_id FROM shared_workspace_users WHERE share_id = ? ORDER BY user_id")
    .bind(shareId)
    .all<{ user_id: string }>();
  return results.map((r) => r.user_id);
}

async function watcherIds(env: Env, shareId: string): Promise<string[]> {
  const { results } = await env.DB.prepare("SELECT user_id FROM share_watchers WHERE share_id = ?").bind(shareId).all<{ user_id: string }>();
  return results.map((r) => r.user_id);
}

async function toShared(env: Env, s: ShareRow, me: string): Promise<SharedWorkspace> {
  const watchers = await watcherIds(env, s.id);
  let data: z.output<typeof ShareData> = {};
  try {
    data = ShareData.parse(JSON.parse(s.data));
  } catch {
    data = {};
  }
  const mine = s.owner_id === me;
  return {
    id: s.id,
    orgId: s.org_id,
    ownerId: s.owner_id,
    ownerLogin: s.owner_login,
    workspaceId: s.workspace_id,
    deviceId: s.device_id,
    title: s.title,
    ...(data.branch ? { branch: data.branch } : {}),
    ...(data.pr ? { pr: data.pr } : {}),
    ...(data.status ? { status: data.status } : {}),
    access: s.access,
    ...(mine && s.access === "users" ? { userIds: await grantedUsers(env, s.id) } : {}),
    watching: watchers.includes(me),
    watchers: watchers.length,
    ...(s.snapshot_at !== null ? { snapshotAt: s.snapshot_at } : {}),
    mine,
    createdAt: s.created_at,
    updatedAt: s.updated_at,
  };
}

/** Validates granted users: each must be a member of the org (404 MEMBER_NOT_FOUND). */
async function checkGrants(env: Env, orgId: string, owner: string, ids: readonly string[]): Promise<string[]> {
  const set = new Set(ids.filter((id) => id !== owner));
  const memberSet = new Set((await members(env, orgId)).map((m) => m.id));
  for (const id of set) if (!memberSet.has(id)) throw notFound("That user is not a member of this organization.", "MEMBER_NOT_FOUND");
  return [...set];
}

// ---- notifications ----

interface NotificationRow {
  id: string;
  org_id: string;
  kind: Kind;
  actor_id: string;
  actor_login: string | null;
  share_id: string | null;
  title: string;
  body: string | null;
  created_at: number;
  read_at: number | null;
}

const toNotification = (r: NotificationRow): TeamNotification => ({
  id: r.id,
  orgId: r.org_id,
  kind: r.kind,
  actorId: r.actor_id,
  actorLogin: r.actor_login ?? "someone",
  ...(r.share_id ? { shareId: r.share_id } : {}),
  title: r.title,
  ...(r.body ? { body: r.body } : {}),
  createdAt: r.created_at,
  ...(r.read_at !== null ? { readAt: r.read_at } : {}),
});

interface Outgoing {
  userId: string;
  kind: Kind;
  title: string;
  body?: string;
  shareId?: string;
}

/**
 * Stores one notification per recipient (never the actor; one per user) and publishes each on
 * its recipient's `team` topic. Returns how many were created.
 */
export async function notify(env: Env, orgId: string, actor: { id: string; login: string }, out: readonly Outgoing[]): Promise<number> {
  const seen = new Set<string>();
  const list = out.filter((o) => o.userId !== actor.id && !seen.has(o.userId) && (seen.add(o.userId), true));
  if (list.length === 0) return 0;
  const now = Date.now();
  const made = list.map((o) => {
    const n: TeamNotification = {
      id: uuidv7(now),
      orgId,
      kind: o.kind,
      actorId: actor.id,
      actorLogin: actor.login,
      ...(o.shareId ? { shareId: o.shareId } : {}),
      title: o.title,
      ...(o.body ? { body: o.body } : {}),
      createdAt: now,
    };
    return { userId: o.userId, n };
  });
  await env.DB.batch(
    made.map(({ userId, n }) =>
      env.DB.prepare(
        "INSERT INTO notifications (id, user_id, org_id, kind, actor_id, share_id, title, body, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
      ).bind(n.id, userId, orgId, n.kind, n.actorId, n.shareId ?? null, n.title, n.body ?? null, n.createdAt),
    ),
  );
  await Promise.allSettled(
    made.map(({ userId, n }) => env.USER_HUB.get(env.USER_HUB.idFromName(userId)).publish("team", { type: "notification", notification: n })),
  );
  return made.length;
}

// ---- mentions ----

/** `@login` tokens in a comment (GitHub logins: letters, digits, single hyphens; ≤ 39 chars). */
export function mentionTokens(body: string): string[] {
  const out: string[] = [];
  const re = /(^|[^A-Za-z0-9_@-])@([A-Za-z0-9](?:[A-Za-z0-9-]{0,38}))/g;
  for (const m of body.matchAll(re)) {
    const t = m[2]!.replace(/-+$/, "");
    if (t && !out.some((o) => o.toLowerCase() === t.toLowerCase())) out.push(t);
  }
  return out;
}

// ---- presence ----

/** POST /v1/orgs/:id/presence {state, deviceName, shareId?} → {members} */
export async function postPresence(c: AppContext): Promise<Response> {
  const { sub, sid } = c.get("auth");
  const orgId = param(c, "id");
  await teamMember(c.env, orgId, sub);
  const body = await readJson(c, PresenceBody, 4096);
  // Only a share of this org the sender may view says where they are.
  let shareId: string | undefined;
  if (body.shareId) {
    const s = await c.env.DB.prepare(`${SHARE_SELECT} WHERE s.id = ?`).bind(body.shareId).first<ShareRow>();
    if (s && s.org_id === orgId && (await canView(c.env, s, sub))) shareId = s.id;
  }
  const members = await hub(c.env, orgId).heartbeat(orgId, {
    userId: sub,
    deviceId: sid,
    state: body.state,
    ...(body.deviceName ? { deviceName: body.deviceName } : {}),
    ...(shareId ? { shareId } : {}),
  });
  return json({ members: (await visibleRosters(c.env, members))(sub) });
}

/** GET /v1/orgs/:id/presence → {members} */
export async function getPresence(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const orgId = param(c, "id");
  await teamMember(c.env, orgId, sub);
  const members = await hub(c.env, orgId).roster(orgId);
  return json({ members: (await visibleRosters(c.env, members))(sub) });
}

// ---- pokes ----

/** POST /v1/orgs/:id/pokes {toUserId, message?, shareId?} (429 RATE_LIMITED within 60 s per pair) */
export async function createPoke(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const orgId = param(c, "id");
  await teamMember(c.env, orgId, sub);
  const body = await readJson(c, PokeBody, 4096);
  if (body.toUserId === sub) throw badRequest("You can't poke yourself.", "CANNOT_POKE_SELF");
  if (!(await isMember(c.env, orgId, body.toUserId))) throw notFound("That user is not a member of this organization.", "MEMBER_NOT_FOUND");
  let shareId: string | undefined;
  if (body.shareId) {
    const s = await viewable(c.env, body.shareId, sub);
    if (s.org_id !== orgId) throw shareNotFound();
    shareId = s.id;
  }
  const now = Date.now();
  // Claim the (from, to, org) slot atomically: only a poke older than the interval is replaced.
  const claimed = await c.env.DB.prepare(
    `INSERT INTO pokes (from_id, to_id, org_id, at) VALUES (?, ?, ?, ?)
       ON CONFLICT (from_id, to_id, org_id) DO UPDATE SET at = excluded.at WHERE pokes.at <= ?`,
  )
    .bind(sub, body.toUserId, orgId, now, now - POKE_INTERVAL_MS)
    .run();
  if (claimed.meta.changes !== 1) {
    const last = await c.env.DB.prepare("SELECT at FROM pokes WHERE from_id = ? AND to_id = ? AND org_id = ?")
      .bind(sub, body.toUserId, orgId)
      .first<{ at: number }>();
    const wait = Math.max(1, Math.ceil(((last?.at ?? now) + POKE_INTERVAL_MS - now) / 1000));
    throw new ApiError(429, "RATE_LIMITED", "You poked them less than a minute ago.", { "Retry-After": String(wait) });
  }
  const me = await login(c.env, sub);
  await notify(c.env, orgId, { id: sub, login: me }, [
    { userId: body.toUserId, kind: "poke", title: `${me} poked you`, ...(body.message ? { body: body.message } : {}), ...(shareId ? { shareId } : {}) },
  ]);
  return json({});
}

// ---- shared workspaces ----

/** POST /v1/orgs/:id/shared-workspaces {workspaceId, title, data, access, userIds?} → SharedWorkspace */
export async function createSharedWorkspace(c: AppContext): Promise<Response> {
  const { sub, sid } = c.get("auth");
  const orgId = param(c, "id");
  await teamMember(c.env, orgId, sub);
  const body = await readJson(c, CreateShare, MAX_BODY);
  if (body.access === "users" && !(body.userIds?.length)) throw badRequest("Choose at least one person to share with.");
  const grants = body.access === "users" ? await checkGrants(c.env, orgId, sub, body.userIds ?? []) : [];
  const now = Date.now();
  const existing = await c.env.DB.prepare(
    "SELECT id, access, revoked_at FROM shared_workspaces WHERE org_id = ? AND owner_id = ? AND workspace_id = ?",
  )
    .bind(orgId, sub, body.workspaceId)
    .first<{ id: string; access: "org" | "users"; revoked_at: number | null }>();
  const id = existing?.id ?? uuidv7(now);
  const data = JSON.stringify(body.data ?? {});
  const live = !!existing && existing.revoked_at === null;
  const before = live ? new Set(await grantedUsers(c.env, id)) : new Set<string>();
  const stmts = [
    existing
      ? c.env.DB.prepare(
          `UPDATE shared_workspaces SET device_id = ?, title = ?, data = ?, access = ?, updated_at = ?, revoked_at = NULL,
             created_at = CASE WHEN revoked_at IS NULL THEN created_at ELSE ? END WHERE id = ?`,
        ).bind(sid, body.title, data, body.access, now, now, id)
      : c.env.DB.prepare(
          `INSERT INTO shared_workspaces (id, org_id, owner_id, device_id, workspace_id, title, data, access, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        ).bind(id, orgId, sub, sid, body.workspaceId, body.title, data, body.access, now, now),
    c.env.DB.prepare("DELETE FROM shared_workspace_users WHERE share_id = ?").bind(id),
    ...grants.map((u) => c.env.DB.prepare("INSERT INTO shared_workspace_users (share_id, user_id) VALUES (?, ?)").bind(id, u)),
  ];
  if (existing && existing.revoked_at !== null) {
    // A revived share starts clean: no old watchers or comments.
    stmts.push(c.env.DB.prepare("DELETE FROM share_watchers WHERE share_id = ?").bind(id));
    stmts.push(c.env.DB.prepare("DELETE FROM share_comments WHERE share_id = ?").bind(id));
    stmts.push(c.env.DB.prepare("UPDATE shared_workspaces SET snapshot_key = NULL, snapshot_at = NULL WHERE id = ?").bind(id));
  }
  await c.env.DB.batch(stmts);
  const me = await login(c.env, sub);
  const fresh = grants.filter((u) => !before.has(u));
  await notify(
    c.env,
    orgId,
    { id: sub, login: me },
    fresh.map((u) => ({ userId: u, kind: "share" as const, title: `${me} shared “${body.title}” with you`, shareId: id })),
  );
  const audiences: Audience[] = [{ access: body.access, userIds: grants }];
  if (existing && live) audiences.push({ access: existing.access, userIds: [...before] });
  await publishToAudiences(c.env, orgId, sub, audiences, { type: "shared", orgId, shareId: id });
  const row = await viewable(c.env, id, sub);
  return json(await toShared(c.env, row, sub), existing && existing.revoked_at === null ? 200 : 201);
}

/** GET /v1/orgs/:id/shared-workspaces → {workspaces} (mine, org-wide, and granted to me) */
export async function listSharedWorkspaces(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const orgId = param(c, "id");
  await teamMember(c.env, orgId, sub);
  const { results } = await c.env.DB.prepare(
    `${SHARE_SELECT} WHERE s.org_id = ? AND s.revoked_at IS NULL
       AND EXISTS (SELECT 1 FROM memberships mo WHERE mo.org_id = s.org_id AND mo.user_id = s.owner_id)
       AND (s.owner_id = ? OR s.access = 'org'
         OR EXISTS (SELECT 1 FROM shared_workspace_users g WHERE g.share_id = s.id AND g.user_id = ?))
     ORDER BY s.updated_at DESC`,
  )
    .bind(orgId, sub, sub)
    .all<ShareRow>();
  const workspaces = await Promise.all(results.map((r) => toShared(c.env, r, sub)));
  return json({ workspaces });
}

/** GET /v1/shared-workspaces/:id (viewer) */
export async function getSharedWorkspace(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await viewable(c.env, param(c, "id"), sub);
  return json(await toShared(c.env, s, sub));
}

/** PATCH /v1/shared-workspaces/:id (owner) */
export async function updateSharedWorkspace(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await owned(c.env, param(c, "id"), sub);
  const body = await readJson(c, PatchShare, MAX_BODY);
  const access = body.access ?? s.access;
  const stmts: D1PreparedStatement[] = [];
  const beforeGrants = await grantedUsers(c.env, s.id);
  let afterGrants = access === "users" ? beforeGrants : [];
  let fresh: string[] = [];
  if (access === "users" && (body.userIds !== undefined || body.access === "users")) {
    const grants = await checkGrants(c.env, s.org_id, sub, body.userIds ?? beforeGrants);
    if (grants.length === 0) throw badRequest("Choose at least one person to share with.");
    const before = new Set(beforeGrants);
    fresh = grants.filter((u) => !before.has(u));
    afterGrants = grants;
    stmts.push(c.env.DB.prepare("DELETE FROM shared_workspace_users WHERE share_id = ?").bind(s.id));
    for (const u of grants) stmts.push(c.env.DB.prepare("INSERT INTO shared_workspace_users (share_id, user_id) VALUES (?, ?)").bind(s.id, u));
  } else if (access === "org") {
    stmts.push(c.env.DB.prepare("DELETE FROM shared_workspace_users WHERE share_id = ?").bind(s.id));
  }
  let data = s.data;
  if (body.data) {
    let old: Record<string, unknown> = {};
    try {
      old = JSON.parse(s.data);
    } catch {
      old = {};
    }
    data = JSON.stringify({ ...old, ...body.data });
  }
  stmts.unshift(
    c.env.DB.prepare("UPDATE shared_workspaces SET title = ?, data = ?, access = ?, updated_at = ? WHERE id = ?").bind(
      body.title ?? s.title,
      data,
      access,
      Date.now(),
      s.id,
    ),
  );
  await c.env.DB.batch(stmts);
  if (fresh.length) {
    const me = s.owner_login;
    const t = body.title ?? s.title;
    await notify(
      c.env,
      s.org_id,
      { id: sub, login: me },
      fresh.map((u) => ({ userId: u, kind: "share" as const, title: `${me} shared “${t}” with you`, shareId: s.id })),
    );
  }
  // Former grantees hear about it too, so their lists drop a share they may no longer view.
  await publishToAudiences(
    c.env,
    s.org_id,
    s.owner_id,
    [
      { access: s.access, userIds: s.access === "users" ? beforeGrants : [] },
      { access, userIds: afterGrants },
    ],
    { type: "shared", orgId: s.org_id, shareId: s.id },
  );
  return json(await toShared(c.env, await viewable(c.env, s.id, sub), sub));
}

/** DELETE /v1/shared-workspaces/:id (owner): revokes the share and drops its snapshot. */
export async function deleteSharedWorkspace(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await owned(c.env, param(c, "id"), sub);
  const now = Date.now();
  await c.env.DB.batch([
    c.env.DB.prepare("UPDATE shared_workspaces SET revoked_at = ?, updated_at = ?, snapshot_key = NULL, snapshot_at = NULL WHERE id = ?").bind(now, now, s.id),
    c.env.DB.prepare("DELETE FROM share_watchers WHERE share_id = ?").bind(s.id),
  ]);
  if (s.snapshot_key) await c.env.BLOBS.delete(s.snapshot_key);
  // The grants are kept on revoke, so this still reaches everyone who could view it.
  await publishToViewers(c.env, s, { type: "shared", orgId: s.org_id, shareId: s.id });
  return json({});
}

// ---- snapshots ----

const snapshotKey = (id: string) => `shares/${id}/items.json.gz`;

function isGzip(b: Uint8Array): boolean {
  return b.length >= 2 && b[0] === 0x1f && b[1] === 0x8b;
}

async function gzip(bytes: Uint8Array): Promise<Uint8Array> {
  const stream = new Blob([bytes]).stream().pipeThrough(new CompressionStream("gzip"));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

/**
 * How many bytes `gz` inflates to, counting as it streams and stopping once past `cap` (then
 * `cap + 1`), so a small upload that expands enormously is never held in memory. Throws 400 for
 * data that is not valid gzip.
 */
export async function inflatedSize(gz: Uint8Array, cap: number): Promise<number> {
  const reader = new Blob([gz]).stream().pipeThrough(new DecompressionStream("gzip")).getReader();
  let total = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return total;
      total += value.byteLength;
      if (total > cap) {
        await reader.cancel().catch(() => {});
        return cap + 1;
      }
    }
  } catch {
    throw badRequest("Body is not valid gzip.");
  }
}

/**
 * PUT /v1/shared-workspaces/:id/snapshot (owner): the transcript snapshot as gzip (`Content-Type:
 * application/gzip` or `Content-Encoding: gzip`), or plain JSON (`application/json`, stored
 * gzipped). The stored gzip must be ≤ 5 MiB and inflate to ≤ 16 MiB (413 PAYLOAD_TOO_LARGE).
 * → {snapshotAt}
 */
export async function putSnapshot(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await owned(c.env, param(c, "id"), sub);
  const declared = Number(c.req.header("content-length") ?? "NaN");
  const ct = (c.req.header("content-type") ?? "").toLowerCase();
  const plainJson = /^application\/json\b/.test(ct) && !/gzip/i.test(c.req.header("content-encoding") ?? "");
  const tooLarge = () =>
    new ApiError(
      413,
      "PAYLOAD_TOO_LARGE",
      `Snapshots are limited to ${MAX_SNAPSHOT_BYTES} bytes gzipped and ${MAX_SNAPSHOT_INFLATED_BYTES} bytes uncompressed.`,
    );
  // Plain JSON is the uncompressed form, so the inflated cap applies to it directly.
  const rawCap = plainJson ? MAX_SNAPSHOT_INFLATED_BYTES : MAX_SNAPSHOT_BYTES;
  if (Number.isFinite(declared) && declared > rawCap) throw tooLarge();
  const raw = new Uint8Array(await c.req.arrayBuffer());
  if (raw.byteLength > rawCap) throw tooLarge();
  let stored: Uint8Array;
  if (plainJson) {
    try {
      JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(raw));
    } catch {
      throw badRequest("Body is not valid JSON.");
    }
    stored = await gzip(raw);
  } else if (isGzip(raw)) {
    // A gzip bomb would make every viewer's daemon inflate it: refuse it here.
    if (raw.byteLength > MAX_SNAPSHOT_BYTES) throw tooLarge();
    if ((await inflatedSize(raw, MAX_SNAPSHOT_INFLATED_BYTES)) > MAX_SNAPSHOT_INFLATED_BYTES) throw tooLarge();
    stored = raw;
  } else {
    throw new ApiError(415, "UNSUPPORTED_MEDIA_TYPE", "Send the snapshot as gzip or JSON.");
  }
  if (stored.byteLength > MAX_SNAPSHOT_BYTES) throw tooLarge();
  const key = snapshotKey(s.id);
  await c.env.BLOBS.put(key, stored, { httpMetadata: { contentType: "application/gzip" } });
  const now = Date.now();
  await c.env.DB.prepare("UPDATE shared_workspaces SET snapshot_key = ?, snapshot_at = ?, updated_at = ? WHERE id = ?")
    .bind(key, now, now, s.id)
    .run();
  await publishToViewers(c.env, s, { type: "shared", orgId: s.org_id, shareId: s.id });
  return json({ snapshotAt: now });
}

/** GET /v1/shared-workspaces/:id/snapshot (viewer): the gzip bytes; 404 SNAPSHOT_NOT_FOUND before the first upload. */
export async function getSnapshot(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await viewable(c.env, param(c, "id"), sub);
  const obj = s.snapshot_key ? await c.env.BLOBS.get(s.snapshot_key) : null;
  if (!obj || s.snapshot_at === null) throw notFound("No snapshot has been uploaded yet.", "SNAPSHOT_NOT_FOUND");
  return new Response(obj.body, {
    headers: {
      "Content-Type": "application/gzip",
      "Cache-Control": "no-store",
      "X-Snapshot-At": String(s.snapshot_at),
    },
  });
}

// ---- activity ----

/** POST /v1/shared-workspaces/:id/activity {kind, text} (owner): notifies the watchers. → {notified} */
export async function postActivity(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await owned(c.env, param(c, "id"), sub);
  const body = await readJson(c, ActivityBody, 4096);
  const watchers = await watcherIds(c.env, s.id);
  const viewers: string[] = [];
  for (const w of watchers) if (await canView(c.env, s, w)) viewers.push(w);
  const notified = await notify(
    c.env,
    s.org_id,
    { id: sub, login: s.owner_login },
    viewers.map((u) => ({ userId: u, kind: "activity" as const, title: s.title, body: body.text, shareId: s.id })),
  );
  await c.env.DB.prepare("UPDATE shared_workspaces SET updated_at = ? WHERE id = ?").bind(Date.now(), s.id).run();
  return json({ notified });
}

// ---- watching ----

/** PUT /v1/shared-workspaces/:id/watch (viewer) → SharedWorkspace */
export async function watchSharedWorkspace(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await viewable(c.env, param(c, "id"), sub);
  await c.env.DB.prepare("INSERT INTO share_watchers (share_id, user_id, created_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING")
    .bind(s.id, sub, Date.now())
    .run();
  return json(await toShared(c.env, s, sub));
}

/** DELETE /v1/shared-workspaces/:id/watch (viewer) → SharedWorkspace */
export async function unwatchSharedWorkspace(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await viewable(c.env, param(c, "id"), sub);
  await c.env.DB.prepare("DELETE FROM share_watchers WHERE share_id = ? AND user_id = ?").bind(s.id, sub).run();
  return json(await toShared(c.env, s, sub));
}

// ---- comments ----

interface CommentRow {
  id: string;
  share_id: string;
  user_id: string;
  login: string | null;
  body: string;
  mentions: string;
  created_at: number;
}

const toComment = (r: CommentRow): ShareComment => {
  let mentions: string[] = [];
  try {
    const v = JSON.parse(r.mentions);
    if (Array.isArray(v)) mentions = v.filter((x): x is string => typeof x === "string");
  } catch {
    mentions = [];
  }
  return { id: r.id, shareId: r.share_id, userId: r.user_id, login: r.login ?? "someone", body: r.body, mentions, createdAt: r.created_at };
};

/** GET /v1/shared-workspaces/:id/comments (viewer) → {comments} (oldest first) */
export async function listShareComments(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await viewable(c.env, param(c, "id"), sub);
  const { results } = await c.env.DB.prepare(
    `SELECT c.*, u.login FROM share_comments c LEFT JOIN users u ON u.id = c.user_id
      WHERE c.share_id = ? AND c.deleted_at IS NULL ORDER BY c.created_at, c.id`,
  )
    .bind(s.id)
    .all<CommentRow>();
  return json({ comments: results.map(toComment) });
}

/**
 * POST /v1/shared-workspaces/:id/comments {body} (viewer) → ShareComment. `@login` mentions are
 * resolved against the org's members; mentioned viewers get `mention`, the watchers and the owner
 * get `comment` (the author never gets one).
 */
export async function createShareComment(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const s = await viewable(c.env, param(c, "id"), sub);
  const body = await readJson(c, CommentBody, 32 * 1024);
  const roster = await members(c.env, s.org_id);
  const byLogin = new Map(roster.map((m) => [m.login.toLowerCase(), m]));
  const mentioned = mentionTokens(body.body)
    .map((t) => byLogin.get(t.toLowerCase()))
    .filter((m): m is { id: string; login: string } => !!m);
  const now = Date.now();
  const comment: ShareComment = {
    id: uuidv7(now),
    shareId: s.id,
    userId: sub,
    login: roster.find((m) => m.id === sub)?.login ?? (await login(c.env, sub)),
    body: body.body,
    mentions: mentioned.map((m) => m.login),
    createdAt: now,
  };
  await c.env.DB.prepare("INSERT INTO share_comments (id, share_id, user_id, body, mentions, created_at) VALUES (?, ?, ?, ?, ?, ?)")
    .bind(comment.id, s.id, sub, comment.body, JSON.stringify(comment.mentions), now)
    .run();
  const excerpt = comment.body.length > 200 ? `${comment.body.slice(0, 199)}…` : comment.body;
  const out: Outgoing[] = [];
  const mentionedIds = new Set<string>();
  for (const m of mentioned) {
    if (m.id === sub || !(await canView(c.env, s, m.id))) continue;
    mentionedIds.add(m.id);
    out.push({ userId: m.id, kind: "mention", title: `${comment.login} mentioned you in “${s.title}”`, body: excerpt, shareId: s.id });
  }
  const others = new Set([...(await watcherIds(c.env, s.id)), s.owner_id]);
  for (const u of others) {
    if (u === sub || mentionedIds.has(u) || !(await canView(c.env, s, u))) continue;
    out.push({ userId: u, kind: "comment", title: `${comment.login} commented on “${s.title}”`, body: excerpt, shareId: s.id });
  }
  await notify(c.env, s.org_id, { id: sub, login: comment.login }, out);
  await publishToViewers(c.env, s, { type: "comments", shareId: s.id });
  return json(comment, 201);
}

// ---- notifications ----

/** GET /v1/notifications?after=&limit= (user) → {notifications, unread}; newest first, `after` = the last id of the previous page. */
export async function listNotifications(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const q = readQuery(c, ListQuery);
  const limit = q.limit ?? 50;
  const { results } = await c.env.DB.prepare(
    `SELECT n.*, u.login AS actor_login FROM notifications n LEFT JOIN users u ON u.id = n.actor_id
      WHERE n.user_id = ? ${q.after ? "AND n.id < ?" : ""} ORDER BY n.id DESC LIMIT ?`,
  )
    .bind(...(q.after ? [sub, q.after, limit] : [sub, limit]))
    .all<NotificationRow>();
  return json({ notifications: results.map(toNotification), unread: await unread(c.env, sub) });
}

async function unread(env: Env, userId: string): Promise<number> {
  const r = await env.DB.prepare("SELECT COUNT(*) AS n FROM notifications WHERE user_id = ? AND read_at IS NULL")
    .bind(userId)
    .first<{ n: number }>();
  return r?.n ?? 0;
}

/** POST /v1/notifications/read {ids?, all?} (user) → {unread} */
export async function markNotificationsRead(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const body = await readJson(c, ReadBody, 64 * 1024);
  const now = Date.now();
  if (body.all) {
    await c.env.DB.prepare("UPDATE notifications SET read_at = ? WHERE user_id = ? AND read_at IS NULL").bind(now, sub).run();
  } else if (body.ids?.length) {
    await c.env.DB.batch(
      body.ids.map((id) =>
        c.env.DB.prepare("UPDATE notifications SET read_at = ? WHERE id = ? AND user_id = ? AND read_at IS NULL").bind(now, id, sub),
      ),
    );
  } else {
    throw badRequest("Give ids or all.");
  }
  return json({ unread: await unread(c.env, sub) });
}
