/**
 * OrgHub: one Durable Object per team org (keyed by org id; protocols.md §6.9 "Realtime").
 * Owner: team.
 *
 * - `publish(orgId, data)` fans a `team` event out to every member's UserHub (`team` topic).
 *   Cloud uses it for `{kind: "org.settings" | "org.mcp" | "org.snippets" | "org.templates", orgId}`;
 *   team for `presence`, `notification`, `shared` and `comments` events.
 * - Presence: `heartbeat(orgId, beat)` records one device of one member; entries expire 150 s
 *   after their last heartbeat (an alarm sweeps them). Whenever a member's combined presence
 *   changes (state, device, shared workspace, online/offline) the hub publishes
 *   `{type: "presence", orgId, members}` to every member, where `members` is the whole roster
 *   (every member of the org from D1, offline ones included).
 * - `presence(orgId)` answers only the live entries (members with at least one live device);
 *   `roster(orgId)` answers every member. Whichever call notices that a device expired publishes
 *   that change (a heartbeat, a read or the alarm), so an expiry is never lost.
 * - A member's `shareId` (the shared workspace on their screen) only reaches members who may view
 *   that share (`visibleRosters`); the others see the member without it.
 */
import { DurableObject } from "cloudflare:workers";
import type { Env } from "../env";

/** Presence entries expire this long after their last heartbeat. */
export const PRESENCE_TTL_MS = 150_000;

/** One member's presence (protocols.md §6.4.6 `PresenceEntry`). */
export interface PresenceEntry {
  userId: string;
  login: string;
  name?: string;
  avatarUrl?: string;
  state: "active" | "idle" | "offline";
  deviceName?: string;
  shareId?: string;
  lastSeenAt: number;
}

/**
 * A heartbeat from one member's device (`POST /v1/orgs/:id/presence`). `offline` removes the
 * device at once (sign-out, quit, or presence sharing turned off).
 */
export interface Heartbeat {
  userId: string;
  deviceId: string;
  state: "active" | "idle" | "offline";
  deviceName?: string;
  shareId?: string;
}

type DeviceRow = {
  user_id: string;
  device_id: string;
  state: "active" | "idle";
  device_name: string | null;
  share_id: string | null;
  last_seen_at: number;
};

/** A member's presence combined over their live devices. */
interface Combined {
  state: "active" | "idle";
  deviceName?: string;
  shareId?: string;
  lastSeenAt: number;
}

/**
 * Combines the live devices of one member: active when any device is active; the device shown
 * is the most recently seen active one (else the most recently seen one).
 */
export function combine(rows: readonly DeviceRow[]): Combined | undefined {
  if (rows.length === 0) return undefined;
  const sorted = [...rows].sort((a, b) => b.last_seen_at - a.last_seen_at);
  const best = sorted.find((r) => r.state === "active") ?? sorted[0]!;
  return {
    state: best.state,
    ...(best.device_name ? { deviceName: best.device_name } : {}),
    ...(best.share_id ? { shareId: best.share_id } : {}),
    lastSeenAt: sorted[0]!.last_seen_at,
  };
}

/**
 * Per viewer, the roster without the `shareId`s they may not view: shares with `users` access
 * are visible to their owner and grantees only; unknown or revoked shares, and shares whose owner
 * has left the org, to nobody.
 */
export async function visibleRosters(env: Env, roster: readonly PresenceEntry[]): Promise<(viewerId: string) => PresenceEntry[]> {
  const ids = [...new Set(roster.map((e) => e.shareId).filter((x): x is string => !!x))];
  if (ids.length === 0) return () => [...roster];
  const marks = ids.map(() => "?").join(",");
  const { results: shares } = await env.DB.prepare(
    `SELECT s.id, s.owner_id, s.access FROM shared_workspaces s WHERE s.revoked_at IS NULL AND s.id IN (${marks})
       AND EXISTS (SELECT 1 FROM memberships m WHERE m.org_id = s.org_id AND m.user_id = s.owner_id)`,
  )
    .bind(...ids)
    .all<{ id: string; owner_id: string; access: "org" | "users" }>();
  const { results: grants } = await env.DB.prepare(`SELECT share_id, user_id FROM shared_workspace_users WHERE share_id IN (${marks})`)
    .bind(...ids)
    .all<{ share_id: string; user_id: string }>();
  const byId = new Map(shares.map((s) => [s.id, s]));
  const canSee = (shareId: string, viewer: string): boolean => {
    const s = byId.get(shareId);
    if (!s) return false;
    if (s.access === "org" || s.owner_id === viewer) return true;
    return grants.some((g) => g.share_id === shareId && g.user_id === viewer);
  };
  return (viewer) =>
    roster.map((e) => {
      if (!e.shareId || canSee(e.shareId, viewer)) return e;
      const { shareId: _hidden, ...rest } = e;
      return rest;
    });
}

/** What a presence change compares (last-seen times alone never publish). */
const signature = (m: Map<string, Combined>): string =>
  JSON.stringify(
    [...m.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([u, c]) => [u, c.state, c.deviceName ?? null, c.shareId ?? null]),
  );

export class OrgHub extends DurableObject<Env> {
  private sql: SqlStorage;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS devices (user_id TEXT NOT NULL, device_id TEXT NOT NULL, state TEXT NOT NULL,
        device_name TEXT, share_id TEXT, last_seen_at INTEGER NOT NULL, PRIMARY KEY (user_id, device_id));
      CREATE TABLE IF NOT EXISTS seen (user_id TEXT PRIMARY KEY, last_seen_at INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    `);
  }

  /** Every member's user id of `orgId` (from D1). */
  private async memberIds(orgId: string): Promise<string[]> {
    const rows = await this.env.DB.prepare("SELECT user_id FROM memberships WHERE org_id = ? ORDER BY user_id")
      .bind(orgId)
      .all<{ user_id: string }>();
    return rows.results.map((r) => r.user_id);
  }

  /**
   * Publishes `data` on the `team` uplink topic of every member of `orgId` (except `exceptUserId`).
   * Returns how many members it reached; a member whose hub fails is skipped (logged), so one bad
   * hub never blocks the others.
   */
  async publish(orgId: string, data: unknown, exceptUserId?: string): Promise<number> {
    const ids = (await this.memberIds(orgId)).filter((id) => id !== exceptUserId);
    const results = await Promise.allSettled(
      ids.map((id) => this.env.USER_HUB.get(this.env.USER_HUB.idFromName(id)).publish("team", data)),
    );
    let reached = 0;
    results.forEach((r, i) => {
      if (r.status === "fulfilled") reached++;
      else console.warn(`OrgHub.publish: user ${ids[i]} not reached`, r.reason);
    });
    return reached;
  }

  // ---- presence ----

  private setOrg(orgId: string): void {
    this.sql.exec("INSERT INTO meta (key, value) VALUES ('org', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value", orgId);
  }

  private orgId(): string | undefined {
    return this.sql.exec<{ value: string }>("SELECT value FROM meta WHERE key = 'org'").toArray()[0]?.value;
  }

  private combined(): Map<string, Combined> {
    const byUser = new Map<string, DeviceRow[]>();
    for (const r of this.sql.exec<DeviceRow>("SELECT * FROM devices").toArray()) {
      const list = byUser.get(r.user_id) ?? [];
      list.push({ ...r });
      byUser.set(r.user_id, list);
    }
    const out = new Map<string, Combined>();
    for (const [u, rows] of byUser) {
      const c = combine(rows);
      if (c) out.set(u, c);
    }
    return out;
  }

  /** Drops devices whose last heartbeat is older than the TTL at `now`. */
  private drop(now: number): void {
    this.sql.exec("DELETE FROM devices WHERE last_seen_at <= ?", now - PRESENCE_TTL_MS);
  }

  /**
   * Drops expired devices and, when that changed anyone's presence, publishes the roster.
   * Returns whether it changed.
   */
  private async expire(orgId: string | undefined, now: number): Promise<boolean> {
    const before = signature(this.combined());
    this.drop(now);
    if (signature(this.combined()) === before) return false;
    await this.armAlarm();
    if (orgId) await this.publishRoster(orgId, await this.members(orgId));
    return true;
  }

  /** Publishes the roster to every member, each seeing only the shares they may view. */
  private async publishRoster(orgId: string, roster: PresenceEntry[]): Promise<void> {
    const forViewer = await visibleRosters(this.env, roster);
    const ids = await this.memberIds(orgId);
    const results = await Promise.allSettled(
      ids.map((id) =>
        this.env.USER_HUB.get(this.env.USER_HUB.idFromName(id)).publish("team", { type: "presence", orgId, members: forViewer(id) }),
      ),
    );
    results.forEach((r, i) => {
      if (r.status === "rejected") console.warn(`OrgHub.publishRoster: user ${ids[i]} not reached`, r.reason);
    });
  }

  private async armAlarm(): Promise<void> {
    const next = this.sql.exec<{ m: number | null }>("SELECT MIN(last_seen_at) AS m FROM devices").toArray()[0]?.m;
    if (next === null || next === undefined) {
      await this.ctx.storage.deleteAlarm();
      return;
    }
    await this.ctx.storage.setAlarm(next + PRESENCE_TTL_MS + 1);
  }

  /** Records a member's heartbeat and returns the org's whole roster. Publishes on change. */
  async heartbeat(orgId: string, beat: Heartbeat, now: number = Date.now()): Promise<PresenceEntry[]> {
    this.setOrg(orgId);
    // Before expiring: a teammate who expired since the last call is a change to publish too.
    const before = signature(this.combined());
    this.drop(now);
    if (beat.state === "offline") {
      this.sql.exec("DELETE FROM devices WHERE user_id = ? AND device_id = ?", beat.userId, beat.deviceId);
    } else {
      this.sql.exec(
        `INSERT INTO devices (user_id, device_id, state, device_name, share_id, last_seen_at) VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT(user_id, device_id) DO UPDATE SET state = excluded.state, device_name = excluded.device_name,
           share_id = excluded.share_id, last_seen_at = excluded.last_seen_at`,
        beat.userId,
        beat.deviceId,
        beat.state,
        beat.deviceName ?? null,
        beat.shareId ?? null,
        now,
      );
    }
    this.sql.exec(
      "INSERT INTO seen (user_id, last_seen_at) VALUES (?, ?) ON CONFLICT(user_id) DO UPDATE SET last_seen_at = excluded.last_seen_at",
      beat.userId,
      now,
    );
    await this.armAlarm();
    const roster = await this.members(orgId);
    if (signature(this.combined()) !== before) await this.publishRoster(orgId, roster);
    return roster;
  }

  /** Live entries only: members with at least one device seen within the TTL. */
  async presence(orgId: string, now: number = Date.now()): Promise<PresenceEntry[]> {
    if (this.orgId() !== undefined && this.orgId() !== orgId) return [];
    await this.expire(orgId, now);
    const live = this.combined();
    if (live.size === 0) return [];
    return (await this.members(orgId)).filter((e) => live.has(e.userId));
  }

  /** Every member of the org with their presence (offline when no device is live). */
  async roster(orgId: string, now: number = Date.now()): Promise<PresenceEntry[]> {
    if (this.orgId() === undefined || this.orgId() === orgId) await this.expire(orgId, now);
    return this.members(orgId);
  }

  /** The roster as it stands (no expiry). */
  private async members(orgId: string): Promise<PresenceEntry[]> {
    const live = this.combined();
    const seen = new Map(
      this.sql.exec<{ user_id: string; last_seen_at: number }>("SELECT * FROM seen").toArray().map((r) => [r.user_id, r.last_seen_at]),
    );
    const { results } = await this.env.DB.prepare(
      `SELECT u.id, u.login, u.name, u.avatar_url FROM memberships m JOIN users u ON u.id = m.user_id
        WHERE m.org_id = ? ORDER BY u.login COLLATE NOCASE`,
    )
      .bind(orgId)
      .all<{ id: string; login: string; name: string | null; avatar_url: string | null }>();
    return results.map((u) => {
      const c = live.get(u.id);
      return {
        userId: u.id,
        login: u.login,
        ...(u.name ? { name: u.name } : {}),
        ...(u.avatar_url ? { avatarUrl: u.avatar_url } : {}),
        state: c?.state ?? "offline",
        ...(c?.deviceName ? { deviceName: c.deviceName } : {}),
        ...(c?.shareId ? { shareId: c.shareId } : {}),
        lastSeenAt: c?.lastSeenAt ?? seen.get(u.id) ?? 0,
      };
    });
  }

  /** Expires stale devices at `now`; publishes the roster when that changed anyone's presence. */
  async sweep(now: number = Date.now()): Promise<boolean> {
    const changed = await this.expire(this.orgId(), now);
    if (!changed) await this.armAlarm();
    return changed;
  }

  override async alarm(): Promise<void> {
    await this.sweep(Date.now());
  }
}
