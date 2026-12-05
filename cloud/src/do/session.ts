/**
 * Session: one Durable Object per cloud session (protocols.md §4 "Cloud workspaces", §6.4.9).
 *
 * - **Inbox.** Messages from users are stored durably (`enqueue`). A `steer` message is delivered
 *   to the connected container at once; a `queue` message only when the agent is idle (after the
 *   current turn) and nothing else awaits a claim. The container claims each delivered message
 *   (`{type:"claimed", id}`); the first claim wins and a claimed message is never delivered again.
 *   Delivered-but-unclaimed messages are delivered again when the container reconnects.
 * - **Event log head.** The container appends its events (idempotent by eventId; the newest
 *   EVENT_LOG_HEAD are kept). Events of type `status` set the session status.
 * - **Items.** The container sends display items (`ChatItem`-shaped, derived in the container);
 *   the DO upserts them by id and serves them by revision (`readItems(after)`). The DO itself adds
 *   one `user` item per message (delivery `queued`, then `sent`/`steer` once claimed).
 * - **Interactions** (M1): pending interactions with first-claim-wins resolution.
 * - **Idle sleep.** An alarm puts the session to sleep after 5 minutes without events or messages
 *   (and nothing working or pending), closing the container socket and asking the Workspace DO to
 *   stop the container. While the container reports uncommitted or unpushed work (`checkout`
 *   events), it stays awake for up to UNSAVED_WORK_GRACE_MS: stopping it deletes that work.
 * - **Changes.** After a turn that changed the checkout, the container sends its changes relative
 *   to the remote as one patch (`{type:"changes"}`); the DO keeps the latest per container
 *   generation (the newest MAX_CHANGE_RUNS), so a run's results survive the container.
 * - **Container generations.** Each launch has a generation (the Workspace DO's counter). When a
 *   container of a new generation connects, no turn can be in flight: the status goes back to
 *   `idle` and pending interactions expire. A claim is idempotent for the generation that made it.
 *   The welcome frame carries `context` (the conversation so far, condensed) so a fresh agent
 *   process can pick up where the last one left off.
 *
 * The workspace's container connects back over WebSocket (`/connect`), authenticated with the
 * per-workspace secret injected at container start (the DO keeps its hash).
 */
import { DurableObject } from "cloudflare:workers";
import type { Env } from "../env";
import { sha256Hex, timingSafeEqual } from "../lib/crypto";
import { uuidv7 } from "../lib/ids";

export const SESSION_STATUSES = ["idle", "working", "needsPermission", "needsAnswer", "needsPlanReview", "cancelling", "error"] as const;
export type SessionStatus = (typeof SESSION_STATUSES)[number];
export const IDLE_SLEEP_MS = 5 * 60 * 1000;
export const EVENT_LOG_HEAD = 1000;
export const MAX_EVENT_BYTES = 256 * 1024;
export const MAX_ITEM_BYTES = 64 * 1024;
const MAX_ITEMS_PER_READ = 500;
export const MAX_MESSAGE_CHARS = 100_000;
/** How long an idle workspace with uncommitted or unpushed work stays awake. */
export const UNSAVED_WORK_GRACE_MS = 24 * 60 * 60 * 1000;
/** The most characters of earlier conversation a welcome frame carries. */
export const RESUME_CONTEXT_CHARS = 12_000;

/** Container generations whose changes are kept. */
export const MAX_CHANGE_RUNS = 5;
/** The largest patch kept (the container sends at most 900 KiB). */
export const MAX_PATCH_CHARS = 1024 * 1024;

export interface ChangedFile {
  path: string;
  additions: number;
  deletions: number;
  binary?: boolean;
}
/** One container generation's changes relative to the remote. */
export interface ChangeRun {
  generation: number;
  at: number;
  base: string;
  files: ChangedFile[];
  /** `git apply`-able; empty when `truncated`. */
  patch: string;
  truncated: boolean;
}

/** What the container last reported about its checkout (`checkout` events). */
export interface CheckoutState {
  /** Uncommitted changes (tracked or untracked). */
  dirty: boolean;
  /** Commits on no remote branch. */
  unpushedCommits: number;
  at: number;
}

export interface SessionEventInput {
  eventId: string;
  type: string;
  payload: unknown;
  ts: number;
}
/** A stored event; the payload is returned as JSON text (it is opaque to the DO). */
export interface SessionEvent {
  idx: number;
  eventId: string;
  type: string;
  payloadJson: string;
  ts: number;
}

export type SendMode = "queue" | "steer";
export type MessageState = "queued" | "delivered" | "claimed";
export interface InboxMessage {
  id: string;
  seq: number;
  text: string;
  mode: SendMode;
  state: MessageState;
  createdAt: number;
  claimedAt: number | null;
}
export type ClaimResult = { ok: true } | { ok: false; code: "ALREADY_CLAIMED" | "NOT_FOUND" | "NOT_DELIVERED" };

/**
 * A display item as the container sends it (only `id` and `kind` are checked). The other fields
 * are opaque JSON; typed loosely so the RPC stub types stay shallow.
 */
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type ChatItemJson = { id: string; kind: string; ts?: number; [k: string]: any };

export type InteractionType = "permission" | "question" | "plan";
export interface InteractionResolution {
  decision: "allow" | "allowSession" | "allowAlways" | "deny" | "answer" | "approvePlan" | "rejectPlan";
  message?: string;
  answers?: Record<string, string>;
  by: { clientKind: string; name: string; userId?: string; deviceId?: string };
  at: number;
}
export type ResolveResult =
  | { ok: true }
  | { ok: false; code: "ALREADY_RESOLVED"; by: InteractionResolution["by"] }
  | { ok: false; code: "NOT_FOUND" };

export interface SessionInfo {
  sessionId: string;
  workspaceId: string;
  status: SessionStatus;
  sleeping: boolean;
  archived: boolean;
  connected: boolean;
  head: number;
  itemsRevision: number;
  pendingInteractions: number;
  queuedMessages: number;
  lastActivityAt: number;
  containerGeneration: number;
  checkout: CheckoutState | null;
}

const STATUS_FOR: Record<InteractionType, SessionStatus> = {
  permission: "needsPermission",
  question: "needsAnswer",
  plan: "needsPlanReview",
};

export class Session extends DurableObject<Env> {
  private sql: SqlStorage;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS events (idx INTEGER PRIMARY KEY, event_id TEXT NOT NULL UNIQUE, type TEXT NOT NULL, payload TEXT NOT NULL, ts INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS interactions (id TEXT PRIMARY KEY, type TEXT NOT NULL, payload TEXT NOT NULL, status TEXT NOT NULL,
        resolution TEXT, created_at INTEGER NOT NULL, resolved_at INTEGER);
      CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS messages (seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, text TEXT NOT NULL, mode TEXT NOT NULL,
        state TEXT NOT NULL, created_by TEXT, created_at INTEGER NOT NULL, delivered_at INTEGER, claimed_at INTEGER);
      CREATE TABLE IF NOT EXISTS items (seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, rev INTEGER NOT NULL, json TEXT NOT NULL);
      CREATE INDEX IF NOT EXISTS items_rev ON items(rev);
      CREATE TABLE IF NOT EXISTS changes (generation INTEGER PRIMARY KEY, at INTEGER NOT NULL, base TEXT NOT NULL,
        files TEXT NOT NULL, patch TEXT NOT NULL, truncated INTEGER NOT NULL);
    `);
    // Added after the first M4 build: the container generation that claimed a message.
    const columns = this.sql.exec<{ name: string }>("PRAGMA table_info(messages)").toArray();
    if (!columns.some((c) => c.name === "claimed_gen")) this.sql.exec("ALTER TABLE messages ADD COLUMN claimed_gen INTEGER");
  }

  private get<T>(key: string): T | undefined {
    const r = this.sql.exec<{ value: string }>("SELECT value FROM kv WHERE key = ?", key).toArray()[0];
    return r ? (JSON.parse(r.value) as T) : undefined;
  }
  private put(key: string, value: unknown): void {
    this.sql.exec("INSERT INTO kv (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value", key, JSON.stringify(value));
  }
  private requireInit(): void {
    if (!this.get<string>("sessionId")) throw new Error("session not initialized");
  }

  async init(input: { sessionId: string; workspaceId: string }): Promise<SessionInfo> {
    const existing = this.get<string>("sessionId");
    if (existing && existing !== input.sessionId) throw new Error("session id mismatch");
    if (!existing) {
      this.put("sessionId", input.sessionId);
      this.put("workspaceId", input.workspaceId);
      this.put("status", "idle");
      this.put("sleeping", false);
      this.put("archived", false);
      this.put("containerGeneration", 0);
      this.put("itemsRevision", 0);
    }
    await this.touch();
    return this.info();
  }

  async info(): Promise<SessionInfo> {
    this.requireInit();
    return {
      sessionId: this.get<string>("sessionId")!,
      workspaceId: this.get<string>("workspaceId")!,
      status: this.get<SessionStatus>("status")!,
      sleeping: this.get<boolean>("sleeping") ?? false,
      archived: this.get<boolean>("archived") ?? false,
      connected: this.container() !== undefined,
      head: this.head(),
      itemsRevision: this.get<number>("itemsRevision") ?? 0,
      pendingInteractions: this.pendingCount(),
      queuedMessages: this.sql.exec<{ n: number }>("SELECT COUNT(*) AS n FROM messages WHERE state != 'claimed'").one().n,
      lastActivityAt: this.get<number>("lastActivityAt") ?? 0,
      containerGeneration: this.get<number>("containerGeneration") ?? 0,
      checkout: this.get<CheckoutState>("checkout") ?? null,
    };
  }

  private head(): number {
    return this.sql.exec<{ m: number | null }>("SELECT MAX(idx) AS m FROM events").one().m ?? 0;
  }
  private pendingCount(): number {
    return this.sql.exec<{ n: number }>("SELECT COUNT(*) AS n FROM interactions WHERE status = 'pending'").one().n;
  }
  /** The open container socket (the newest; a replaced one may still be closing). */
  private container(): WebSocket | undefined {
    const open = this.ctx.getWebSockets("container").filter((ws) => ws.readyState === WebSocket.OPEN);
    return open[open.length - 1];
  }

  /** Records activity, wakes the session and (re)arms the idle alarm. */
  private async touch(now = Date.now()): Promise<void> {
    this.put("lastActivityAt", now);
    this.put("sleeping", false);
    if (!this.get<boolean>("archived")) await this.ctx.storage.setAlarm(now + IDLE_SLEEP_MS);
  }

  async setStatus(status: SessionStatus): Promise<SessionInfo> {
    this.requireInit();
    this.applyStatus(status);
    await this.touch();
    this.pump();
    return this.info();
  }

  private applyStatus(status: SessionStatus): void {
    if (!(SESSION_STATUSES as readonly string[]).includes(status)) throw new Error(`invalid status ${status}`);
    if (status === "idle" && this.pendingCount() > 0) throw new Error("INVALID_STATE: pending interactions block idle");
    this.put("status", status);
  }

  // ---- inbox ---------------------------------------------------------------------------------

  /** Stores a user message and delivers it when its mode allows. Returns its id. */
  async enqueue(input: { text: string; mode: SendMode; by?: string }): Promise<{ messageId: string }> {
    this.requireInit();
    if (this.get<boolean>("archived")) throw new Error("ARCHIVED: the session is archived");
    const text = input.text;
    if (typeof text !== "string" || !text.trim() || text.length > MAX_MESSAGE_CHARS) throw new Error("invalid message text");
    const mode: SendMode = input.mode === "steer" ? "steer" : "queue";
    const now = Date.now();
    const id = uuidv7(now);
    this.sql.exec(
      "INSERT INTO messages (id, text, mode, state, created_by, created_at) VALUES (?, ?, ?, 'queued', ?, ?)",
      id,
      text,
      mode,
      input.by ?? null,
      now,
    );
    this.upsertItemsRaw([{ kind: "user", id, ts: now, text, delivery: "queued" }]);
    await this.touch(now);
    this.pump();
    return { messageId: id };
  }

  async messages(): Promise<InboxMessage[]> {
    return this.sql
      .exec<{ seq: number; id: string; text: string; mode: string; state: string; created_at: number; claimed_at: number | null }>(
        "SELECT seq, id, text, mode, state, created_at, claimed_at FROM messages ORDER BY seq",
      )
      .toArray()
      .map((r) => ({
        id: r.id,
        seq: r.seq,
        text: r.text,
        mode: r.mode as SendMode,
        state: r.state as MessageState,
        createdAt: r.created_at,
        claimedAt: r.claimed_at,
      }));
  }

  /**
   * First claim wins. A claim marks the session working and the message's item sent. A container
   * claiming again what its own generation already claimed (its confirmation was lost with a
   * dropped socket) gets `ok` again; anyone else gets ALREADY_CLAIMED.
   */
  async claim(messageId: string, generation?: number): Promise<ClaimResult> {
    this.requireInit();
    const row = this.sql
      .exec<{ state: string; mode: string; text: string; created_at: number; claimed_gen: number | null }>(
        "SELECT state, mode, text, created_at, claimed_gen FROM messages WHERE id = ?",
        messageId,
      )
      .toArray()[0];
    if (!row) return { ok: false, code: "NOT_FOUND" };
    if (row.state === "claimed") {
      return generation !== undefined && row.claimed_gen === generation ? { ok: true } : { ok: false, code: "ALREADY_CLAIMED" };
    }
    if (row.state !== "delivered") return { ok: false, code: "NOT_DELIVERED" };
    const now = Date.now();
    this.sql.exec(
      "UPDATE messages SET state = 'claimed', claimed_at = ?, claimed_gen = ? WHERE id = ? AND state = 'delivered'",
      now,
      generation ?? null,
      messageId,
    );
    this.put("status", "working");
    this.upsertItemsRaw([
      { kind: "user", id: messageId, ts: row.created_at, text: row.text, delivery: row.mode === "steer" ? "steer" : "sent" },
    ]);
    await this.touch(now);
    return { ok: true };
  }

  /**
   * Delivers what may go to the connected container now: every queued steer at once; the oldest
   * queued `queue` message only while the agent is idle and no delivered message awaits a claim.
   */
  private pump(): void {
    const ws = this.container();
    if (!ws || this.get<boolean>("archived")) return;
    const send = (r: { id: string; text: string; mode: string }) => {
      this.sql.exec("UPDATE messages SET state = 'delivered', delivered_at = ? WHERE id = ?", Date.now(), r.id);
      ws.send(JSON.stringify({ type: "message", id: r.id, text: r.text, mode: r.mode }));
    };
    const steers = this.sql
      .exec<{ id: string; text: string; mode: string }>("SELECT id, text, mode FROM messages WHERE state = 'queued' AND mode = 'steer' ORDER BY seq")
      .toArray();
    for (const r of steers) send(r);
    const status = this.get<SessionStatus>("status");
    if (status === "working" || status === "cancelling" || this.pendingCount() > 0) return;
    const awaiting = this.sql.exec<{ n: number }>("SELECT COUNT(*) AS n FROM messages WHERE state = 'delivered' AND mode = 'queue'").one().n;
    if (awaiting > 0) return;
    const next = this.sql
      .exec<{ id: string; text: string; mode: string }>("SELECT id, text, mode FROM messages WHERE state = 'queued' AND mode = 'queue' ORDER BY seq LIMIT 1")
      .toArray()[0];
    if (next) send(next);
  }

  // ---- events and items ----------------------------------------------------------------------

  /**
   * Appends events idempotently (by eventId); keeps the newest EVENT_LOG_HEAD. Returns the watermark.
   * A malformed event refuses the whole batch before anything is written; an oversized payload is
   * replaced by `{truncated: true, bytes}` instead.
   */
  async appendEvents(events: SessionEventInput[]): Promise<{ head: number; accepted: number }> {
    const r = await this.ingestFrame(events, []);
    return { head: r.head, accepted: r.accepted };
  }

  /**
   * One container frame: validates everything, then writes the events and items in one
   * transaction, then records activity and delivers what the new status allows.
   */
  private async ingestFrame(events: unknown, items: unknown): Promise<{ head: number; accepted: number; revision: number }> {
    this.requireInit();
    const r = this.applyFrame(events, items);
    if (r.accepted || r.itemCount) await this.touch();
    if (r.status) this.pump();
    return { head: r.head, accepted: r.accepted, revision: r.revision };
  }

  private applyFrame(
    events: unknown,
    items: unknown,
  ): { head: number; accepted: number; revision: number; itemCount: number; status?: SessionStatus } {
    if (!Array.isArray(events)) throw new Error("events must be an array");
    if (items !== undefined && items !== null && !Array.isArray(items)) throw new Error("items must be an array");
    // Validate and size everything before the first write.
    const rows = events.map((raw) => {
      const e = raw as Partial<SessionEventInput> | null;
      if (!e || typeof e !== "object" || typeof e.eventId !== "string" || !e.eventId || e.eventId.length > 200 || typeof e.type !== "string" || !e.type) {
        throw new Error("invalid event");
      }
      let payload = JSON.stringify(e.payload ?? null);
      if (payload.length > MAX_EVENT_BYTES) payload = JSON.stringify({ truncated: true, bytes: payload.length });
      return { eventId: e.eventId, type: e.type, payload, value: e.payload, ts: typeof e.ts === "number" && Number.isFinite(e.ts) ? e.ts : Date.now() };
    });
    const fitted = ((items as unknown[] | undefined) ?? []).map((raw) => fitItem(validItem(raw)));
    let accepted = 0;
    let status: SessionStatus | undefined;
    let checkout: CheckoutState | undefined;
    let revision = 0;
    this.ctx.storage.transactionSync(() => {
      for (const e of rows) {
        const written = this.sql.exec(
          "INSERT INTO events (event_id, type, payload, ts) VALUES (?, ?, ?, ?) ON CONFLICT(event_id) DO NOTHING",
          e.eventId,
          e.type,
          e.payload,
          e.ts,
        ).rowsWritten;
        if (written === 0) continue;
        accepted += 1;
        const v = e.value as { status?: unknown; dirty?: unknown; unpushedCommits?: unknown } | null;
        if (e.type === "status" && typeof v?.status === "string" && (SESSION_STATUSES as readonly string[]).includes(v.status)) {
          status = v.status as SessionStatus;
        } else if (e.type === "checkout" && v && typeof v === "object") {
          checkout = {
            dirty: v.dirty === true,
            unpushedCommits: typeof v.unpushedCommits === "number" && v.unpushedCommits > 0 ? Math.floor(v.unpushedCommits) : 0,
            at: e.ts,
          };
        }
      }
      const head = this.head();
      this.sql.exec("DELETE FROM events WHERE idx <= ?", head - EVENT_LOG_HEAD);
      revision = this.writeItems(fitted);
      if (checkout) this.put("checkout", checkout);
      if (status) {
        // A status the pending interactions forbid is ignored rather than failing the batch.
        try {
          this.applyStatus(status);
        } catch {
          status = undefined;
        }
      }
    });
    return { head: this.head(), accepted, revision, itemCount: fitted.length, ...(status ? { status } : {}) };
  }

  async readEvents(after = 0, limit = 200): Promise<{ events: SessionEvent[]; head: number }> {
    this.requireInit();
    const rows = this.sql
      .exec<{ idx: number; event_id: string; type: string; payload: string; ts: number }>(
        "SELECT idx, event_id, type, payload, ts FROM events WHERE idx > ? ORDER BY idx LIMIT ?",
        after,
        Math.min(Math.max(1, limit), 1000),
      )
      .toArray();
    return {
      events: rows.map((r) => ({ idx: r.idx, eventId: r.event_id, type: r.type, payloadJson: r.payload, ts: r.ts })),
      head: this.head(),
    };
  }

  /** Upserts display items by id (the container's). Returns the items revision. */
  async upsertItems(items: ChatItemJson[]): Promise<{ revision: number }> {
    this.requireInit();
    const fitted = items.map((i) => fitItem(validItem(i)));
    let revision = 0;
    this.ctx.storage.transactionSync(() => {
      revision = this.writeItems(fitted);
    });
    if (items.length) await this.touch();
    return { revision };
  }

  /** The DO's own items (user messages); never oversized, so written as they are. */
  private upsertItemsRaw(items: ChatItemJson[]): number {
    return this.writeItems(items.map((i) => fitItem(validItem(i))));
  }

  /** Writes already validated and sized items, bumping the revision once per item. */
  private writeItems(items: { id: string; json: string }[]): number {
    let rev = this.get<number>("itemsRevision") ?? 0;
    for (const item of items) {
      rev += 1;
      this.sql.exec(
        "INSERT INTO items (id, rev, json) VALUES (?, ?, ?) ON CONFLICT(id) DO UPDATE SET rev = excluded.rev, json = excluded.json",
        item.id,
        rev,
        item.json,
      );
    }
    if (items.length) this.put("itemsRevision", rev);
    return rev;
  }

  /**
   * Items changed after revision `after`, at most 500, in first-seen order. `revision` is the
   * cursor for the next read; it is lower than `after` when the client's cursor is from elsewhere
   * (start over from 0). `status` is the session status (the composer offers Queue/Steer while working).
   */
  async readItems(after = 0): Promise<{
    items: ChatItemJson[];
    revision: number;
    hasMore: boolean;
    status: SessionStatus;
    checkout?: { dirty: boolean; unpushedCommits: number };
    changes?: { files: number; additions: number; deletions: number; at: number };
  }> {
    this.requireInit();
    const current = this.get<number>("itemsRevision") ?? 0;
    const rows = this.sql
      .exec<{ seq: number; rev: number; json: string }>("SELECT seq, rev, json FROM items WHERE rev > ? ORDER BY rev LIMIT ?", after, MAX_ITEMS_PER_READ + 1)
      .toArray();
    const hasMore = rows.length > MAX_ITEMS_PER_READ;
    const page = rows.slice(0, MAX_ITEMS_PER_READ);
    const revision = hasMore ? page[page.length - 1]!.rev : current;
    page.sort((a, b) => a.seq - b.seq);
    const checkout = this.get<CheckoutState>("checkout");
    return {
      items: page.map((r) => JSON.parse(r.json) as ChatItemJson),
      revision,
      hasMore,
      status: this.get<SessionStatus>("status") ?? "idle",
      ...(checkout ? { checkout: { dirty: checkout.dirty, unpushedCommits: checkout.unpushedCommits } } : {}),
      ...this.changesSummary(),
    };
  }

  /** The newest kept changes, counted (for the page's Changes button). */
  private changesSummary(): { changes?: { files: number; additions: number; deletions: number; at: number } } {
    const r = this.sql.exec<{ at: number; files: string }>("SELECT at, files FROM changes ORDER BY generation DESC LIMIT 1").toArray()[0];
    if (!r) return {};
    const files = JSON.parse(r.files) as ChangedFile[];
    if (!files.length) return {};
    return {
      changes: {
        files: files.length,
        additions: files.reduce((n, f) => n + f.additions, 0),
        deletions: files.reduce((n, f) => n + f.deletions, 0),
        at: r.at,
      },
    };
  }

  /** The kept changes, newest container generation first. */
  async changes(): Promise<{ runs: ChangeRun[] }> {
    this.requireInit();
    const rows = this.sql
      .exec<{ generation: number; at: number; base: string; files: string; patch: string; truncated: number }>(
        "SELECT generation, at, base, files, patch, truncated FROM changes ORDER BY generation DESC",
      )
      .toArray();
    return {
      runs: rows.map((r) => ({
        generation: r.generation,
        at: r.at,
        base: r.base,
        files: JSON.parse(r.files) as ChangedFile[],
        patch: r.patch,
        truncated: r.truncated !== 0,
      })),
    };
  }

  /** Keeps a generation's latest changes (validated; an oversized patch keeps only the file list). */
  async saveChanges(generation: number, raw: unknown): Promise<void> {
    this.requireInit();
    const c = raw as { patch?: unknown; files?: unknown; base?: unknown; truncated?: unknown } | null;
    if (!c || typeof c !== "object" || !Array.isArray(c.files) || typeof c.patch !== "string") throw new Error("invalid changes");
    const files: ChangedFile[] = c.files.slice(0, 5000).map((f) => {
      const x = f as Partial<ChangedFile> | null;
      if (!x || typeof x.path !== "string" || !x.path) throw new Error("invalid changes");
      const file: ChangedFile = {
        path: x.path.slice(0, 1000),
        additions: typeof x.additions === "number" && x.additions > 0 ? Math.floor(x.additions) : 0,
        deletions: typeof x.deletions === "number" && x.deletions > 0 ? Math.floor(x.deletions) : 0,
      };
      if (x.binary === true) file.binary = true;
      return file;
    });
    const truncated = c.truncated === true || c.patch.length > MAX_PATCH_CHARS;
    this.ctx.storage.transactionSync(() => {
      this.sql.exec(
        `INSERT INTO changes (generation, at, base, files, patch, truncated) VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT(generation) DO UPDATE SET at = excluded.at, base = excluded.base, files = excluded.files,
           patch = excluded.patch, truncated = excluded.truncated`,
        generation,
        Date.now(),
        typeof c.base === "string" ? c.base.slice(0, 64) : "",
        JSON.stringify(files),
        truncated ? "" : c.patch,
        truncated ? 1 : 0,
      );
      this.sql.exec(
        "DELETE FROM changes WHERE generation NOT IN (SELECT generation FROM changes ORDER BY generation DESC LIMIT ?)",
        MAX_CHANGE_RUNS,
      );
    });
  }

  // ---- interactions (M1) ---------------------------------------------------------------------

  /** Persists a pending interaction (before it is shown anywhere) and moves the status to needs*. */
  async openInteraction(input: { interactionId: string; type: InteractionType; interaction: unknown }): Promise<SessionInfo> {
    this.requireInit();
    if (!(input.type in STATUS_FOR)) throw new Error(`invalid interaction type ${input.type}`);
    this.sql.exec(
      "INSERT INTO interactions (id, type, payload, status, created_at) VALUES (?, ?, ?, 'pending', ?) ON CONFLICT(id) DO NOTHING",
      input.interactionId,
      input.type,
      JSON.stringify(input.interaction ?? null),
      Date.now(),
    );
    this.put("status", STATUS_FOR[input.type]);
    await this.touch();
    return this.info();
  }

  /** First claim wins; later claims get ALREADY_RESOLVED with the winner's attribution. */
  async resolveInteraction(interactionId: string, resolution: Omit<InteractionResolution, "at">): Promise<ResolveResult> {
    this.requireInit();
    const row = this.sql
      .exec<{ status: string; resolution: string | null }>("SELECT status, resolution FROM interactions WHERE id = ?", interactionId)
      .toArray()[0];
    if (!row) return { ok: false, code: "NOT_FOUND" };
    if (row.status !== "pending") {
      const prev = row.resolution ? (JSON.parse(row.resolution) as InteractionResolution) : null;
      return { ok: false, code: "ALREADY_RESOLVED", by: prev?.by ?? { clientKind: "unknown", name: "unknown" } };
    }
    const now = Date.now();
    const full: InteractionResolution = { ...resolution, at: now };
    // Single-threaded DO + synchronous SQL between the read and this write: no interleaving.
    this.sql.exec(
      "UPDATE interactions SET status = 'resolved', resolution = ?, resolved_at = ? WHERE id = ? AND status = 'pending'",
      JSON.stringify(full),
      now,
      interactionId,
    );
    const next = this.sql
      .exec<{ type: InteractionType }>("SELECT type FROM interactions WHERE status = 'pending' ORDER BY created_at LIMIT 1")
      .toArray()[0];
    this.put("status", next ? STATUS_FOR[next.type] : "working");
    await this.touch(now);
    return { ok: true };
  }

  // ---- container -----------------------------------------------------------------------------

  /** Workspace hands over the hash of the secret it injected into the container it just started. */
  async setContainerSecret(secretHash: string, generation: number): Promise<void> {
    this.requireInit();
    this.put("containerSecretHash", secretHash);
    this.put("containerGeneration", generation);
    this.put("sleeping", false);
  }

  /** The Workspace DO stopped the container: drop its socket; no turn runs any more. */
  async setSleeping(sleeping: boolean): Promise<void> {
    this.requireInit();
    this.put("sleeping", sleeping);
    if (sleeping) {
      this.closeContainer(1000, "session sleeping");
      this.containerGoneState();
    }
  }

  /**
   * The container of `generation` exited (crash, failed clone, start timeout): its turn is over.
   * Ignored for an older generation (a newer container already took over).
   */
  async containerStopped(generation: number): Promise<void> {
    this.requireInit();
    if (generation !== (this.get<number>("containerGeneration") ?? 0)) return;
    this.closeContainer(1011, "container stopped");
    this.containerGoneState();
  }

  /** No container runs: idle, nothing pending, and the next container's checkout is a fresh clone. */
  private containerGoneState(): void {
    this.sql.exec("UPDATE interactions SET status = 'expired', resolved_at = ? WHERE status = 'pending'", Date.now());
    this.put("status", "idle");
    this.sql.exec("DELETE FROM kv WHERE key = 'checkout'");
  }

  /**
   * The conversation so far, condensed for a fresh agent process (the user's messages, the
   * agent's top-level text and one line per tool call), newest last, at most
   * RESUME_CONTEXT_CHARS. Empty before the first message was claimed.
   */
  private resumeContext(): string {
    const claimed = this.sql.exec<{ n: number }>("SELECT COUNT(*) AS n FROM messages WHERE state = 'claimed'").one().n;
    if (!claimed) return "";
    const lines: string[] = [];
    for (const r of this.sql.exec<{ json: string }>("SELECT json FROM items ORDER BY seq").toArray()) {
      let item: ChatItemJson;
      try {
        item = JSON.parse(r.json) as ChatItemJson;
      } catch {
        continue;
      }
      if (item.parentToolUseId) continue;
      if (item.kind === "user" && item.delivery !== "queued" && typeof item.text === "string") lines.push(`User: ${item.text}`);
      else if (item.kind === "assistant" && typeof item.text === "string") lines.push(`Assistant: ${item.text}`);
      else if (item.kind === "tool" && typeof item.name === "string") {
        lines.push(`(tool ${item.name}${typeof item.summary === "string" && item.summary ? `: ${item.summary}` : ""}${item.status === "error" ? " — failed" : ""})`);
      }
    }
    const text = lines.join("\n");
    return text.length > RESUME_CONTEXT_CHARS ? `…${text.slice(text.length - RESUME_CONTEXT_CHARS + 1)}` : text;
  }

  /** Archived: no more messages, no more connections. */
  async archive(): Promise<void> {
    this.requireInit();
    this.put("archived", true);
    this.put("containerSecretHash", "");
    this.closeContainer(1000, "workspace archived");
    await this.ctx.storage.deleteAlarm();
  }

  private closeContainer(code: number, reason: string): void {
    for (const ws of this.ctx.getWebSockets("container")) {
      try {
        ws.close(code, reason);
      } catch {
        /* already closed */
      }
    }
  }

  /** Idle sleep: with no activity for 5 minutes and nothing working or pending, stop the container. */
  override async alarm(): Promise<void> {
    if (!this.get<string>("sessionId") || this.get<boolean>("archived")) return;
    const now = Date.now();
    const last = this.get<number>("lastActivityAt") ?? 0;
    if (now - last < IDLE_SLEEP_MS) {
      await this.ctx.storage.setAlarm(last + IDLE_SLEEP_MS);
      return;
    }
    let status = this.get<SessionStatus>("status");
    if ((status === "working" || status === "cancelling") && !this.container()) {
      // Working, but no container is connected (it died without saying so): nothing is running.
      this.put("status", "idle");
      status = "idle";
    }
    const idle = (status === "idle" || status === "error") && this.pendingCount() === 0;
    if (!idle) {
      // Working or waiting on a human: check again later (no timeout on pending interactions).
      await this.ctx.storage.setAlarm(now + IDLE_SLEEP_MS);
      return;
    }
    const checkout = this.get<CheckoutState>("checkout");
    if (checkout && (checkout.dirty || checkout.unpushedCommits > 0) && now - last < UNSAVED_WORK_GRACE_MS) {
      // Stopping the container would delete work no remote has: stay awake (bounded).
      await this.ctx.storage.setAlarm(Math.min(now + IDLE_SLEEP_MS, last + UNSAVED_WORK_GRACE_MS));
      return;
    }
    this.put("sleeping", true);
    this.closeContainer(1000, "session sleeping");
    const wsId = this.get<string>("workspaceId")!;
    try {
      await this.env.WORKSPACE.get(this.env.WORKSPACE.idFromName(wsId)).sleep();
    } catch (e) {
      console.warn("workspace sleep failed", e);
    }
  }

  /** Container connect-back: GET /connect with `Authorization: Bearer <workspace secret>`. */
  override async fetch(request: Request): Promise<Response> {
    if (new URL(request.url).pathname !== "/connect") return new Response("not found", { status: 404 });
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") return new Response("expected websocket", { status: 426 });
    if (!this.get<string>("sessionId")) return Response.json({ error: { code: "NOT_FOUND", message: "No such session." } }, { status: 404 });
    const expected = this.get<string>("containerSecretHash");
    const presented = /^Bearer\s+(\S+)$/i.exec(request.headers.get("authorization") ?? "")?.[1];
    if (!expected || !presented || !(await timingSafeEqual(await sha256Hex(presented), expected))) {
      return Response.json({ error: { code: "UNAUTHENTICATED", message: "Invalid workspace secret." } }, { status: 401 });
    }
    if (this.get<boolean>("archived")) {
      return Response.json({ error: { code: "ARCHIVED", message: "This cloud workspace is archived." } }, { status: 409 });
    }
    this.closeContainer(4409, "replaced");
    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    const generation = this.get<number>("containerGeneration") ?? 0;
    this.ctx.acceptWebSocket(server, ["container"]);
    server.serializeAttachment({ generation });
    // Messages delivered to an earlier connection but never claimed go out again.
    this.sql.exec("UPDATE messages SET state = 'queued', delivered_at = NULL WHERE state = 'delivered'");
    if (this.get<number>("connectedGeneration") !== generation) {
      // A new container: whatever the last one reported, no turn is in flight in this one.
      this.put("connectedGeneration", generation);
      this.containerGoneState();
    }
    await this.touch();
    const welcome: { type: "welcome"; head: number; revision: number; context?: string } = {
      type: "welcome",
      head: this.head(),
      revision: this.get<number>("itemsRevision") ?? 0,
    };
    const context = this.resumeContext();
    if (context) welcome.context = context;
    server.send(JSON.stringify(welcome));
    const wsId = this.get<string>("workspaceId")!;
    try {
      await this.env.WORKSPACE.get(this.env.WORKSPACE.idFromName(wsId)).containerConnected(generation);
    } catch (e) {
      console.warn("workspace connect notice failed", e);
    }
    this.pump();
    return new Response(null, { status: 101, webSocket: client });
  }

  /**
   * Container frames:
   * - `{"type":"events","events":[…],"items"?:[…]}` → `{"type":"watermark","head":N,"revision":R}`
   * - `{"type":"claimed","id"}` → `{"type":"claimed","id","ok":true}` or `{…,"ok":false,"code"}`
   * - `{"type":"changes","patch","files","base","truncated"}` → `{"type":"changesSaved"}`
   * - `{"type":"ping"}` → `{"type":"pong"}`
   */
  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message !== "string") return ws.close(1003, "text frames only");
    let msg: { type?: unknown; events?: unknown; items?: unknown; id?: unknown };
    try {
      msg = JSON.parse(message);
    } catch {
      return ws.close(4400, "invalid JSON");
    }
    if (msg.type === "ping") return ws.send('{"type":"pong"}');
    if (msg.type === "events" && Array.isArray(msg.events)) {
      try {
        // Validated whole, then written in one transaction: a refused frame writes nothing.
        const { head, revision } = await this.ingestFrame(msg.events, msg.items);
        ws.send(JSON.stringify({ type: "watermark", head, revision }));
      } catch (e) {
        ws.send(JSON.stringify({ type: "error", code: "INVALID_EVENTS", message: e instanceof Error ? e.message : "invalid" }));
      }
      return;
    }
    if (msg.type === "changes") {
      const attachment = ws.deserializeAttachment() as { generation?: number } | null;
      try {
        await this.saveChanges(typeof attachment?.generation === "number" ? attachment.generation : 0, msg);
        ws.send(JSON.stringify({ type: "changesSaved" }));
      } catch (e) {
        ws.send(JSON.stringify({ type: "error", code: "INVALID_CHANGES", message: e instanceof Error ? e.message : "invalid" }));
      }
      return;
    }
    if (msg.type === "claimed" && typeof msg.id === "string") {
      const attachment = ws.deserializeAttachment() as { generation?: number } | null;
      const r = await this.claim(msg.id, typeof attachment?.generation === "number" ? attachment.generation : undefined);
      ws.send(JSON.stringify(r.ok ? { type: "claimed", id: msg.id, ok: true } : { type: "claimed", id: msg.id, ok: false, code: r.code }));
      if (r.ok) this.pump();
      return;
    }
    ws.send(JSON.stringify({ type: "error", code: "UNKNOWN_TYPE", message: "unknown frame type" }));
  }

  override async webSocketClose(ws: WebSocket, code: number, reason: string): Promise<void> {
    try {
      ws.close(code === 1005 || code === 1006 ? 1000 : code, reason);
    } catch {
      /* already closed */
    }
  }
}

/** Checks an item's shape (an object with a non-empty string `id` and `kind`). */
function validItem(raw: unknown): ChatItemJson {
  const item = raw as ChatItemJson | null;
  if (!item || typeof item !== "object" || Array.isArray(item) || typeof item.id !== "string" || !item.id || item.id.length > 200) {
    throw new Error("invalid item");
  }
  if (typeof item.kind !== "string" || !item.kind) throw new Error("invalid item");
  return item;
}

/** Cuts every string inside `v` to `max` characters; reports whether anything was cut. */
function cutStrings(v: unknown, max: number, cut: { any: boolean }): unknown {
  if (typeof v === "string") {
    if (v.length <= max) return v;
    cut.any = true;
    return `${v.slice(0, max)}…`;
  }
  if (Array.isArray(v)) return v.map((x) => cutStrings(x, max, cut));
  if (v && typeof v === "object") {
    const out: Record<string, unknown> = {};
    for (const [k, x] of Object.entries(v)) out[k] = cutStrings(x, max, cut);
    return out;
  }
  return v;
}

/**
 * An item as stored: its JSON with `ts`, at most MAX_ITEM_BYTES. An oversized item has its long
 * strings cut (`truncated: true`; a tool's `outputTruncated` too) rather than being refused; one
 * that still doesn't fit becomes a short notice with the same id.
 */
export function fitItem(item: ChatItemJson): { id: string; json: string } {
  const withTs = { ...item, ts: typeof item.ts === "number" ? item.ts : Date.now() };
  const json = JSON.stringify(withTs);
  if (json.length <= MAX_ITEM_BYTES) return { id: item.id, json };
  for (const max of [8000, 2000, 500]) {
    const cut = { any: false };
    const { id, kind, ...rest } = withTs;
    const smaller: Record<string, unknown> = { id, kind, ...(cutStrings(rest, max, cut) as Record<string, unknown>), truncated: true };
    const output = (rest as Record<string, unknown>).output;
    if (kind === "tool" && typeof output === "string" && output.length > max) smaller.outputTruncated = true;
    const j = JSON.stringify(smaller);
    if (j.length <= MAX_ITEM_BYTES) return { id, json: j };
  }
  return {
    id: item.id,
    json: JSON.stringify({ kind: "notice", id: item.id, ts: withTs.ts, level: "warning", title: "This item was too large to show" }),
  };
}
