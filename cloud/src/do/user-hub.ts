/**
 * UserHub: one Durable Object per user, the uplink endpoint (protocols.md §4 "Uplink").
 *
 * WebSocket Hibernation API. Frames (JSON text):
 *   c→s {"type":"hello","protocol":"mx-uplink-v1","token":"<access JWT>","deviceId":"…"}
 *   s→c {"type":"welcome","revision":N,"offset":H}
 *   c→s {"type":"subscribe","topics":["sync","relay"],"after":N}       (after optional; an uplink OFFSET, never a sync revision)
 *   s→c {"type":"event","topic":"sync","offset":N,"data":{…}}         (replayed, then live)
 *   s→c {"type":"gap","topic":"sync","after":N,"offset":H}            (log no longer covers `after`: repair with /v1/sync/pull)
 *   s→c {"type":"subscribed","topics":[…],"offset":H}                 (replay done)
 *   c→s {"type":"unsubscribe","topics":[…]}
 *   c→s {"type":"ack","offset":N}
 *   c→s {"type":"ping"} / s→c {"type":"pong"}
 *   c→s {"type":"auth","token":"<fresh access JWT>"} / s→c {"type":"authed","exp":N}
 *       (re-auth with a token of the same device session; a socket whose token expired more than
 *       30 s ago without one is closed with 4401, see src/lib/socket-auth.ts)
 *   s→c {"type":"error","code":"…","message":"…"}
 *
 * Offsets are one increasing sequence per user across topics. The log keeps, per topic, at most
 * 500 events and nothing older than 5 minutes. `after` in subscribe is the last offset the client
 * processed (welcome.offset / event.offset), which clients persist separately from their sync
 * revision; the two counters are unrelated (relay presence consumes offsets, not revisions).
 *
 * Sync events carry the push's server revision. Each accepted push bumps the user's revision by
 * exactly one, so a sync event whose revision skips past the last one published here means a
 * fan-out was lost: subscribers get a live gap frame before the event, and later resumes from an
 * offset before it get a gap too, so devices repair with /v1/sync/pull.
 */
import { DurableObject } from "cloudflare:workers";
import type { Env } from "../env";
import { JwtError, verifyAccessToken } from "../lib/jwt";
import { utf8Length } from "../lib/crypto";
import { CLOSE_TOKEN_EXPIRED, SocketAuthError, parseTokenExp, reauthenticate, socketDeadline } from "../lib/socket-auth";

// M4 foundation: `team` carries OrgHub fan-out (presence, notifications, org.* changes).
export const UPLINK_TOPICS = ["sync", "relay", "team"] as const;
export type UplinkTopic = (typeof UPLINK_TOPICS)[number];
export const LOG_MAX_EVENTS_PER_TOPIC = 500;
export const LOG_MAX_AGE_MS = 5 * 60 * 1000;
export const HELLO_TIMEOUT_MS = 10_000;
export const MAX_SOCKETS_PER_USER = 32;
const MAX_FRAME_BYTES = 64 * 1024;
const MAX_EVENT_BYTES = 512 * 1024;

/** Close codes (4xxx are application-defined). */
export const CLOSE = {
  unsupportedData: 1003,
  tooLarge: 1009,
  badFrame: 4400,
  unauthorized: 4401,
  protocol: 4426,
  revoked: 4403,
} as const;

interface Attachment {
  userId: string;
  sid: string;
  connectedAt: number;
  authed: boolean;
  deviceId?: string;
  topics: UplinkTopic[];
  lastAck: number;
  /** Expiry (unix seconds) of the access token currently authorizing the socket. */
  exp: number;
}

const isTopic = (t: unknown): t is UplinkTopic => typeof t === "string" && (UPLINK_TOPICS as readonly string[]).includes(t);

export class UserHub extends DurableObject<Env> {
  private sql: SqlStorage;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS events (offset INTEGER PRIMARY KEY, topic TEXT NOT NULL, ts INTEGER NOT NULL, data TEXT NOT NULL);
      CREATE INDEX IF NOT EXISTS events_topic ON events(topic, offset);
      CREATE INDEX IF NOT EXISTS events_ts ON events(ts);
      CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
    `);
    // Exact-match heartbeats are answered without waking the object.
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair('{"type":"ping"}', '{"type":"pong"}'));
  }

  // ---- storage helpers ----

  private meta(key: string): number {
    const row = this.sql.exec<{ value: number }>("SELECT value FROM meta WHERE key = ?", key).toArray()[0];
    return row?.value ?? 0;
  }
  private setMeta(key: string, value: number): void {
    this.sql.exec("INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value", key, value);
  }
  head(): number {
    return this.meta("head");
  }

  /** Applies retention; records per topic the highest offset ever dropped. */
  private trim(now: number): void {
    const dropped = new Map<string, number>();
    for (const r of this.sql.exec<{ topic: string; m: number }>(
      "SELECT topic, MAX(offset) AS m FROM events WHERE ts < ? GROUP BY topic",
      now - LOG_MAX_AGE_MS,
    )) {
      dropped.set(r.topic, r.m);
    }
    this.sql.exec("DELETE FROM events WHERE ts < ?", now - LOG_MAX_AGE_MS);
    for (const topic of UPLINK_TOPICS) {
      const cut = this.sql
        .exec<{ offset: number }>(
          "SELECT offset FROM events WHERE topic = ? ORDER BY offset DESC LIMIT 1 OFFSET ?",
          topic,
          LOG_MAX_EVENTS_PER_TOPIC,
        )
        .toArray()[0];
      if (cut) {
        this.sql.exec("DELETE FROM events WHERE topic = ? AND offset <= ?", topic, cut.offset);
        dropped.set(topic, Math.max(dropped.get(topic) ?? 0, cut.offset));
      }
    }
    for (const [topic, m] of dropped) {
      if (m > this.meta(`dropped:${topic}`)) this.setMeta(`dropped:${topic}`, m);
    }
  }

  // ---- RPC (called by the Worker and other DOs) ----

  /** Appends an event to `topic` and fans it out to every subscribed device. Returns its offset. */
  async publish(topic: UplinkTopic, data: unknown): Promise<number> {
    if (!isTopic(topic)) throw new Error(`unknown uplink topic ${String(topic)}`);
    const payload = JSON.stringify(data ?? null);
    if (utf8Length(payload) > MAX_EVENT_BYTES) throw new Error("uplink event too large");
    const now = Date.now();
    const offset = this.head() + 1;
    this.sql.exec("INSERT INTO events (offset, topic, ts, data) VALUES (?, ?, ?, ?)", offset, topic, now, payload);
    this.setMeta("head", offset);
    this.trim(now);
    const missed = topic === "sync" && this.noteSyncRevision(data, offset);
    const frame = `{"type":"event","topic":${JSON.stringify(topic)},"offset":${offset},"data":${payload}}`;
    const gap = missed ? JSON.stringify({ type: "gap", topic, after: offset - 1, offset: offset - 1 }) : null;
    for (const ws of this.ctx.getWebSockets()) {
      const a = this.attachment(ws);
      if (!a?.authed || !a.topics.includes(topic)) continue;
      if (gap) this.send(ws, gap);
      this.send(ws, frame);
    }
    return offset;
  }

  /**
   * Tracks the highest sync revision published. Returns true when `data.revision` skips one or more
   * revisions (a lost fan-out); then any resume from before `offset` must be told about the gap.
   */
  private noteSyncRevision(data: unknown, offset: number): boolean {
    const rev = (data as { revision?: unknown } | null)?.revision;
    if (typeof rev !== "number" || !Number.isSafeInteger(rev) || rev < 1) return false;
    const last = this.meta("syncRevision");
    if (rev > last) this.setMeta("syncRevision", rev);
    if (rev <= last + 1) return false;
    if (offset > this.meta("dropped:sync")) this.setMeta("dropped:sync", offset);
    return true;
  }

  /** Disconnects every socket opened with the given (now revoked) device session. */
  async closeDeviceSession(sid: string, reason: string): Promise<number> {
    let n = 0;
    for (const ws of this.ctx.getWebSockets()) {
      if (this.attachment(ws)?.sid === sid) {
        this.closeSocket(ws, CLOSE.revoked, reason);
        n++;
      }
    }
    return n;
  }

  /** Test/diagnostic view of connected sockets. */
  async connections(): Promise<{ authed: boolean; deviceId?: string; topics: string[]; lastAck: number }[]> {
    return this.ctx.getWebSockets().flatMap((ws) => {
      const a = this.attachment(ws);
      return a ? [{ authed: a.authed, deviceId: a.deviceId, topics: a.topics, lastAck: a.lastAck }] : [];
    });
  }

  // ---- WebSocket lifecycle ----

  /** Internal: the Worker forwards authenticated upgrade requests with x-mx-user-id / x-mx-session-id. */
  override async fetch(request: Request): Promise<Response> {
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") return new Response("expected websocket", { status: 426 });
    const userId = request.headers.get("x-mx-user-id");
    const sid = request.headers.get("x-mx-session-id");
    const exp = parseTokenExp(request.headers.get("x-mx-token-exp"));
    if (!userId || !sid || exp === null) return new Response("missing identity", { status: 400 });
    if (this.ctx.getWebSockets().length >= MAX_SOCKETS_PER_USER) {
      return Response.json({ error: { code: "TOO_MANY_CONNECTIONS", message: "Too many uplink connections." } }, { status: 429 });
    }
    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair) as [WebSocket, WebSocket];
    this.ctx.acceptWebSocket(server);
    const now = Date.now();
    const a: Attachment = { userId, sid, connectedAt: now, authed: false, topics: [], lastAck: 0, exp };
    server.serializeAttachment(a);
    await this.armAlarm(this.deadline(a));
    return new Response(null, { status: 101, webSocket: client });
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message !== "string") return this.closeSocket(ws, CLOSE.unsupportedData, "text frames only");
    if (message.length > MAX_FRAME_BYTES) return this.closeSocket(ws, CLOSE.tooLarge, "frame too large");
    let msg: Record<string, unknown>;
    try {
      const parsed: unknown = JSON.parse(message);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new Error();
      msg = parsed as Record<string, unknown>;
    } catch {
      return this.closeSocket(ws, CLOSE.badFrame, "invalid JSON frame");
    }
    const a = this.attachment(ws);
    if (!a) return this.closeSocket(ws, CLOSE.badFrame, "unknown socket");

    if (msg.type === "ping") return this.send(ws, '{"type":"pong"}');
    if (msg.type === "pong") return;
    if (msg.type === "hello") return this.onHello(ws, a, msg);
    if (!a.authed) return this.closeSocket(ws, CLOSE.unauthorized, "hello required");

    switch (msg.type) {
      case "auth":
        return this.onAuth(ws, a, msg.token);
      case "subscribe":
        return this.onSubscribe(ws, a, msg);
      case "unsubscribe": {
        const topics = Array.isArray(msg.topics) ? msg.topics : [];
        a.topics = a.topics.filter((t) => !topics.includes(t));
        ws.serializeAttachment(a);
        return;
      }
      case "ack": {
        const off = msg.offset;
        if (typeof off !== "number" || !Number.isSafeInteger(off) || off < 0 || off > this.head()) {
          return this.sendError(ws, "INVALID_OFFSET", "ack offset is not a delivered offset");
        }
        if (off > a.lastAck) {
          a.lastAck = off;
          ws.serializeAttachment(a);
        }
        return;
      }
      default:
        return this.sendError(ws, "UNKNOWN_TYPE", `unknown frame type ${JSON.stringify(msg.type)}`);
    }
  }

  private async onHello(ws: WebSocket, a: Attachment, msg: Record<string, unknown>): Promise<void> {
    if (a.authed) return this.sendError(ws, "ALREADY_AUTHENTICATED", "hello already received");
    const protocol = typeof msg.protocol === "string" ? msg.protocol : "";
    const m = /^mx-uplink-v(\d+)$/.exec(protocol);
    if (!m || m[1] !== "1") {
      this.sendError(ws, "UNSUPPORTED_PROTOCOL", `unsupported protocol ${JSON.stringify(protocol)}; this server speaks mx-uplink-v1`);
      return this.closeSocket(ws, CLOSE.protocol, "unsupported protocol");
    }
    const deviceId = msg.deviceId;
    if (typeof deviceId !== "string" || !/^[A-Za-z0-9._:-]{1,128}$/.test(deviceId)) {
      return this.closeSocket(ws, CLOSE.badFrame, "invalid deviceId");
    }
    let helloExp: number;
    try {
      const claims = await verifyAccessToken(this.env, typeof msg.token === "string" ? msg.token : "");
      helloExp = claims.exp;
      if (claims.sub !== a.userId) return this.closeSocket(ws, CLOSE.unauthorized, "token belongs to another user");
      if (claims.sid !== a.sid) {
        const s = await this.env.DB.prepare("SELECT revoked_at FROM device_sessions WHERE id = ? AND user_id = ?")
          .bind(claims.sid, a.userId)
          .first<{ revoked_at: number | null }>();
        if (!s || s.revoked_at !== null) return this.closeSocket(ws, CLOSE.unauthorized, "device session signed out");
        a.sid = claims.sid;
      }
    } catch (e) {
      const why = e instanceof JwtError ? e.message : "invalid token";
      return this.closeSocket(ws, CLOSE.unauthorized, why);
    }
    a.authed = true;
    a.deviceId = deviceId;
    a.exp = helloExp;
    ws.serializeAttachment(a);
    await this.armAlarm(this.deadline(a));
    const rev = await this.env.DB.prepare("SELECT revision FROM user_revisions WHERE user_id = ?")
      .bind(a.userId)
      .first<{ revision: number }>();
    this.send(ws, JSON.stringify({ type: "welcome", revision: rev?.revision ?? 0, offset: this.head() }));
  }

  /** {"type":"auth","token"}: extends the socket's authorization to the new token's expiry. */
  private async onAuth(ws: WebSocket, a: Attachment, token: unknown): Promise<void> {
    try {
      const claims = await reauthenticate(this.env, token, { userId: a.userId, sid: a.sid, scope: "sync" });
      const current = this.attachment(ws);
      if (!current || ws.readyState !== WebSocket.OPEN) return;
      if (claims.exp > current.exp) {
        current.exp = claims.exp;
        ws.serializeAttachment(current);
      }
      this.send(ws, JSON.stringify({ type: "authed", exp: current.exp }));
    } catch (e) {
      if (!(e instanceof SocketAuthError)) throw e;
      this.closeSocket(ws, CLOSE.unauthorized, e.message);
    }
  }

  private onSubscribe(ws: WebSocket, a: Attachment, msg: Record<string, unknown>): void {
    const topics = msg.topics;
    if (!Array.isArray(topics) || topics.length === 0 || !topics.every(isTopic)) {
      return this.sendError(ws, "INVALID_TOPIC", `topics must be a non-empty subset of ${UPLINK_TOPICS.join(", ")}`);
    }
    const after = msg.after;
    if (after !== undefined && (typeof after !== "number" || !Number.isSafeInteger(after) || after < 0)) {
      return this.sendError(ws, "INVALID_OFFSET", "after must be a non-negative integer");
    }
    const fresh = [...new Set(topics)].filter((t) => !a.topics.includes(t));
    a.topics = [...a.topics, ...fresh];
    ws.serializeAttachment(a);

    this.trim(Date.now());
    const head = this.head();
    if (after !== undefined) {
      const replayTopics: UplinkTopic[] = [];
      for (const t of fresh) {
        if (after > head || after < this.meta(`dropped:${t}`)) {
          this.send(ws, JSON.stringify({ type: "gap", topic: t, after, offset: head }));
        } else replayTopics.push(t);
      }
      if (replayTopics.length) {
        const marks = replayTopics.map(() => "?").join(",");
        for (const r of this.sql.exec<{ offset: number; topic: string; data: string }>(
          `SELECT offset, topic, data FROM events WHERE offset > ? AND topic IN (${marks}) ORDER BY offset`,
          after,
          ...replayTopics,
        )) {
          this.send(ws, `{"type":"event","topic":${JSON.stringify(r.topic)},"offset":${r.offset},"data":${r.data}}`);
        }
      }
    }
    this.send(ws, JSON.stringify({ type: "subscribed", topics: a.topics, offset: head }));
  }

  override async webSocketClose(ws: WebSocket, code: number, reason: string): Promise<void> {
    try {
      ws.close(code === 1005 || code === 1006 ? 1000 : code, reason);
    } catch {
      /* already closed */
    }
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    try {
      ws.close(1011, "error");
    } catch {
      /* already closed */
    }
  }

  /** When a socket must be closed: hello timeout before hello, token expiry (plus grace) after. */
  private deadline(a: Attachment): number {
    return a.authed ? socketDeadline(a.exp) : Math.min(a.connectedAt + HELLO_TIMEOUT_MS, socketDeadline(a.exp));
  }

  private async armAlarm(at: number): Promise<void> {
    const current = await this.ctx.storage.getAlarm();
    if (current === null || current > at) await this.ctx.storage.setAlarm(at);
  }

  /** Closes sockets that never said hello in time or whose token expired; re-arms for the next deadline. */
  override async alarm(): Promise<void> {
    const now = Date.now();
    let next: number | null = null;
    for (const ws of this.ctx.getWebSockets()) {
      if (ws.readyState !== WebSocket.OPEN) continue;
      const a = this.attachment(ws);
      if (!a) continue;
      const deadline = this.deadline(a);
      if (deadline > now) next = Math.min(next ?? deadline, deadline);
      else if (!a.authed) this.closeSocket(ws, CLOSE.unauthorized, "hello timeout");
      else this.closeSocket(ws, CLOSE_TOKEN_EXPIRED, "access token expired");
    }
    if (next !== null) await this.ctx.storage.setAlarm(next);
  }

  // ---- utilities ----

  private attachment(ws: WebSocket): Attachment | null {
    try {
      return (ws.deserializeAttachment() as Attachment | null) ?? null;
    } catch {
      return null;
    }
  }

  private send(ws: WebSocket, frame: string): void {
    try {
      ws.send(frame);
    } catch {
      /* the close handler cleans up */
    }
  }

  private sendError(ws: WebSocket, code: string, message: string): void {
    this.send(ws, JSON.stringify({ type: "error", code, message }));
  }

  private closeSocket(ws: WebSocket, code: number, reason: string): void {
    try {
      ws.close(code, reason.slice(0, 120));
    } catch {
      /* already closed */
    }
  }
}
