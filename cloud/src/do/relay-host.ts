/**
 * RelayHost: one Durable Object per host device (keyed by deviceId = the host's device session id),
 * forwarding opaque frames between the host Mac and up to 8 client connections
 * (protocols.md §4 "Relay"). Payloads are never decoded or inspected: since M3 each data frame is one
 * Noise message of an end-to-end encrypted session between the client and the host (§5.9).
 *
 * Host socket:
 *   s→h {"type":"open","conn":"<id>"}            a client connected
 *   s→h {"type":"close","conn":"<id>"}           a client went away
 *   s→h {"conn":"<id>","dataB64":"…"}            data from a client
 *   h→s {"conn":"<id>","dataB64":"…"}            data to a client (forwarded verbatim)
 *   h→s {"type":"close","conn":"<id>"}           drop a client
 * Client socket:
 *   s→c {"type":"open","conn":"<id>"}            sent once on connect (its own id)
 *   c→s {"dataB64":"…"}                          data to the host (the DO stamps `conn`)
 *   s→c {"conn":"<id>","dataB64":"…"}            data from the host
 *   c→s {"type":"close"}                         hang up
 * Both: {"type":"ping"} → {"type":"pong"}. Frames over 1 MiB close the sender with 1009.
 * Both: {"type":"auth","token":"<fresh access JWT>"} → {"type":"authed","exp":N}. Every socket is
 *   authorized by its access token only until that token expires (plus a short grace); it must
 *   re-auth with a token of the same device session or it is closed with 4401 (src/lib/socket-auth.ts).
 *
 * Revocation: closeSession(sid) closes every socket opened with that device session, host or
 * client. The Worker calls it on each of the user's relay hosts when a device session is revoked.
 */
import { DurableObject } from "cloudflare:workers";
import type { Env } from "../env";
import { uuidv7 } from "../lib/ids";
import {
  CLOSE_TOKEN_EXPIRED,
  SocketAuthError,
  assertSessionLive,
  parseTokenExp,
  reauthenticate,
  socketDeadline,
} from "../lib/socket-auth";

export const MAX_CONNECTIONS_PER_HOST = 8;
export const MAX_FRAME_BYTES = 1024 * 1024;

export const RELAY_CLOSE = {
  unsupportedData: 1003,
  tooLarge: 1009,
  hostGone: 1012,
  badFrame: 4400,
  revoked: 4401,
  replaced: 4409,
} as const;

/** `exp` is the expiry (unix seconds) of the access token currently authorizing the socket. */
type Attachment =
  | { role: "host"; userId: string; deviceId: string; sid: string; gen: number; exp: number }
  | {
      role: "conn";
      userId: string;
      deviceId: string;
      sid: string;
      connId: string;
      gen: number;
      exp: number;
      /** Set when the server closed this client and already told the host. */
      hostTold?: boolean;
    };
type ConnAttachment = Extract<Attachment, { role: "conn" }>;
type HostAttachment = Extract<Attachment, { role: "host" }>;

const errorJson = (status: number, code: string, message: string) =>
  Response.json({ error: { code, message } }, { status, headers: { "Cache-Control": "no-store" } });

export class RelayHost extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair('{"type":"ping"}', '{"type":"pong"}'));
  }

  /** Internal: the Worker forwards authenticated upgrades to /host or /connect with identity headers. */
  override async fetch(request: Request): Promise<Response> {
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") return errorJson(426, "UPGRADE_REQUIRED", "expected websocket");
    const userId = request.headers.get("x-mx-user-id");
    const sid = request.headers.get("x-mx-session-id");
    const deviceId = request.headers.get("x-mx-device-id");
    const exp = parseTokenExp(request.headers.get("x-mx-token-exp"));
    if (!userId || !sid || !deviceId || exp === null) return errorJson(400, "INVALID_REQUEST", "missing identity");
    if (socketDeadline(exp) <= Date.now()) return errorJson(401, "TOKEN_EXPIRED", "Token has expired.");
    const path = new URL(request.url).pathname;
    if (path === "/host") return this.acceptHost(userId, sid, deviceId, exp);
    if (path === "/connect") return this.acceptConn(userId, sid, deviceId, exp);
    return errorJson(404, "NOT_FOUND", "no such relay endpoint");
  }

  private async acceptHost(userId: string, sid: string, deviceId: string, exp: number): Promise<Response> {
    const owner = await this.ctx.storage.get<string>("owner");
    if (owner && owner !== userId) return errorJson(403, "FORBIDDEN", "This host id belongs to another account.");
    if (!owner) await this.ctx.storage.put("owner", userId);

    // A new host connection supersedes the old one; its clients' sessions die with it.
    for (const ws of this.sockets("host")) this.closeSocket(ws, RELAY_CLOSE.replaced, "replaced by a newer host connection");
    for (const ws of this.sockets("conn")) this.closeSocket(ws, RELAY_CLOSE.hostGone, "host reconnected");

    const gen = ((await this.ctx.storage.get<number>("gen")) ?? 0) + 1;
    await this.ctx.storage.put("gen", gen);
    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    this.ctx.acceptWebSocket(server, ["host"]);
    server.serializeAttachment({ role: "host", userId, deviceId, sid, gen, exp } satisfies Attachment);
    await this.armAlarm(socketDeadline(exp));
    await this.ctx.storage.put("presenceGen", gen);
    await this.announce(userId, deviceId, true);
    return new Response(null, { status: 101, webSocket: client });
  }

  private async acceptConn(userId: string, sid: string, deviceId: string, exp: number): Promise<Response> {
    const owner = await this.ctx.storage.get<string>("owner");
    if (owner && owner !== userId) return errorJson(403, "FORBIDDEN", "That host belongs to another account.");
    // Re-check the caller's session here: a revocation that lands between the Worker's check and
    // this upgrade must not leave behind a socket that closeSession() has already swept past.
    try {
      await assertSessionLive(this.env, sid, userId);
    } catch {
      return errorJson(401, "SESSION_REVOKED", "This device session has been signed out.");
    }
    const host = this.sockets("host")[0];
    const hostA = host ? this.attachment(host) : null;
    if (!host || !hostA) return errorJson(503, "HOST_OFFLINE", "That Mac is not connected.");
    if (hostA.userId !== userId) return errorJson(403, "FORBIDDEN", "That host belongs to another account.");
    if (this.sockets("conn").length >= MAX_CONNECTIONS_PER_HOST) {
      return errorJson(429, "TOO_MANY_CONNECTIONS", `A host accepts at most ${MAX_CONNECTIONS_PER_HOST} connections.`);
    }
    const connId = uuidv7();
    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    this.ctx.acceptWebSocket(server, ["conn", `conn:${connId}`]);
    server.serializeAttachment({ role: "conn", userId, deviceId, sid, connId, gen: hostA.gen, exp } satisfies Attachment);
    await this.armAlarm(socketDeadline(exp));
    const open = JSON.stringify({ type: "open", conn: connId });
    this.send(host, open);
    this.send(server, open);
    return new Response(null, { status: 101, webSocket: client });
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message !== "string") return this.closeSocket(ws, RELAY_CLOSE.unsupportedData, "text frames only");
    // String length is a lower bound on UTF-8 bytes; base64 payloads are ASCII so this is exact for them.
    if (message.length > MAX_FRAME_BYTES || new TextEncoder().encode(message).byteLength > MAX_FRAME_BYTES) {
      return this.closeSocket(ws, RELAY_CLOSE.tooLarge, "frame exceeds 1 MiB");
    }
    const a = this.attachment(ws);
    if (!a) return this.closeSocket(ws, RELAY_CLOSE.badFrame, "unknown socket");
    let msg: Record<string, unknown>;
    try {
      const parsed: unknown = JSON.parse(message);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new Error();
      msg = parsed as Record<string, unknown>;
    } catch {
      return this.closeSocket(ws, RELAY_CLOSE.badFrame, "invalid JSON frame");
    }
    if (msg.type === "ping") return this.send(ws, '{"type":"pong"}');
    if (msg.type === "pong") return;
    if (msg.type === "auth") return this.onAuth(ws, a, msg.token);
    return a.role === "host" ? this.fromHost(ws, msg, message) : this.fromConn(ws, a, msg);
  }

  private fromHost(host: WebSocket, msg: Record<string, unknown>, raw: string): void {
    const conn = typeof msg.conn === "string" ? msg.conn : null;
    if (!conn) return this.sendError(host, "INVALID_FRAME", "frame needs a conn id");
    const target = this.ctx.getWebSockets(`conn:${conn}`)[0];
    if (msg.type === "close") {
      if (target) this.closeSocket(target, 1000, "closed by host");
      return;
    }
    if (msg.type !== undefined || typeof msg.dataB64 !== "string") {
      return this.sendError(host, "INVALID_FRAME", "expected {conn, dataB64} or {type:'close', conn}");
    }
    if (!target) return this.send(host, JSON.stringify({ type: "close", conn }));
    this.send(target, raw); // verbatim: the relay never re-encodes payloads
  }

  private fromConn(ws: WebSocket, a: ConnAttachment, msg: Record<string, unknown>): void {
    if (msg.type === "close") return this.closeSocket(ws, 1000, "closed by client"); // host is told in webSocketClose
    if (msg.type !== undefined || typeof msg.dataB64 !== "string") {
      return this.sendError(ws, "INVALID_FRAME", "expected {dataB64}");
    }
    const host = this.sockets("host")[0];
    if (!host) return this.closeSocket(ws, RELAY_CLOSE.hostGone, "host disconnected");
    this.send(host, JSON.stringify({ conn: a.connId, dataB64: msg.dataB64 }));
  }

  /** {"type":"auth","token"}: extends the socket's authorization to the new token's expiry. */
  private async onAuth(ws: WebSocket, a: Attachment, token: unknown): Promise<void> {
    try {
      const claims = await reauthenticate(this.env, token, { userId: a.userId, sid: a.sid, scope: "relay" });
      const current = this.attachment(ws);
      if (!current || ws.readyState !== WebSocket.OPEN) return;
      if (claims.exp > current.exp) {
        current.exp = claims.exp;
        ws.serializeAttachment(current);
      }
      this.send(ws, JSON.stringify({ type: "authed", exp: current.exp }));
    } catch (e) {
      if (!(e instanceof SocketAuthError)) throw e;
      if (a.role === "host") return this.dropHost(ws, a, RELAY_CLOSE.revoked, e.message);
      this.dropConn(ws, a, RELAY_CLOSE.revoked, e.message);
    }
  }

  override async webSocketClose(ws: WebSocket, code: number, reason: string): Promise<void> {
    try {
      ws.close(code === 1005 || code === 1006 ? 1000 : code, reason);
    } catch {
      /* already closed */
    }
    await this.onGone(ws);
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    await this.onGone(ws);
  }

  private async onGone(ws: WebSocket): Promise<void> {
    const a = this.attachment(ws);
    if (!a) return;
    if (a.role === "conn") {
      if (!a.hostTold) this.tellHostClosed(a);
      return;
    }
    // The host left. If it was not replaced, its clients go too.
    if (this.sockets("host").some((h) => h !== ws)) return;
    for (const c of this.sockets("conn")) this.closeSocket(c, RELAY_CLOSE.hostGone, "host disconnected");
    await this.announceOffline(a);
  }

  /** Server-side client disconnect: closes it and tells the host once. */
  private dropConn(ws: WebSocket, a: ConnAttachment, code: number, reason: string): void {
    try {
      ws.serializeAttachment({ ...a, hostTold: true } satisfies Attachment);
    } catch {
      /* already closed: the close handler reports it */
      return;
    }
    this.closeSocket(ws, code, reason);
    this.tellHostClosed(a);
  }

  /** Only the host generation that saw this client open is told it closed. */
  private tellHostClosed(a: ConnAttachment): void {
    const host = this.sockets("host").find((h) => this.attachment(h)?.gen === a.gen);
    if (host) this.send(host, JSON.stringify({ type: "close", conn: a.connId }));
  }

  /** Server-side host disconnect: the host and all its clients go, and presence turns offline. */
  private async dropHost(ws: WebSocket, a: HostAttachment, code: number, reason: string): Promise<void> {
    this.closeSocket(ws, code, reason);
    for (const c of this.sockets("conn")) this.closeSocket(c, RELAY_CLOSE.hostGone, "host disconnected");
    await this.announceOffline(a);
  }

  /**
   * Closes every socket opened with device session `sid` (revoked or signed out): the host socket
   * if this is that device's own relay, and any client connections it opened to this host.
   * Clients closed here are reported to the host as {type:"close",conn}. Returns the count closed.
   */
  async closeSession(sid: string, reason: string): Promise<number> {
    let closed = 0;
    let host: { ws: WebSocket; a: HostAttachment } | null = null;
    for (const ws of this.ctx.getWebSockets()) {
      if (ws.readyState !== WebSocket.OPEN) continue;
      const a = this.attachment(ws);
      if (!a || a.sid !== sid) continue;
      closed++;
      if (a.role === "host") {
        host = { ws, a };
        continue;
      }
      this.dropConn(ws, a, RELAY_CLOSE.revoked, reason);
    }
    if (host) await this.dropHost(host.ws, host.a, RELAY_CLOSE.revoked, reason);
    return closed;
  }

  /** Closes everything (kept for operational use; revocation uses closeSession). */
  async shutdown(reason: string): Promise<void> {
    const hosts = this.sockets("host");
    for (const ws of this.ctx.getWebSockets()) this.closeSocket(ws, RELAY_CLOSE.revoked, reason);
    for (const h of hosts) {
      const a = this.attachment(h);
      if (a?.role === "host") await this.announceOffline(a);
    }
  }

  /** Closes sockets whose access token expired without a re-auth; re-arms for the next deadline. */
  override async alarm(): Promise<void> {
    const now = Date.now();
    let next: number | null = null;
    for (const ws of this.sockets("conn").concat(this.sockets("host"))) {
      const a = this.attachment(ws);
      if (!a || ws.readyState !== WebSocket.OPEN) continue;
      const deadline = socketDeadline(a.exp);
      if (deadline > now) {
        next = Math.min(next ?? deadline, deadline);
        continue;
      }
      if (a.role === "host") await this.dropHost(ws, a, CLOSE_TOKEN_EXPIRED, "access token expired");
      else this.dropConn(ws, a, CLOSE_TOKEN_EXPIRED, "access token expired");
    }
    if (next !== null) await this.ctx.storage.setAlarm(next);
  }

  private async armAlarm(at: number): Promise<void> {
    const current = await this.ctx.storage.getAlarm();
    if (current === null || current > at) await this.ctx.storage.setAlarm(at);
  }

  /** Announces offline once per host generation (a replaced host's generation never does). */
  private async announceOffline(a: HostAttachment): Promise<void> {
    if ((await this.ctx.storage.get<number>("presenceGen")) !== a.gen) return;
    await this.ctx.storage.delete("presenceGen");
    await this.announce(a.userId, a.deviceId, false);
  }

  /** Diagnostic snapshot. */
  async status(): Promise<{ hostOnline: boolean; connections: number }> {
    return { hostOnline: this.sockets("host").length > 0, connections: this.sockets("conn").length };
  }

  private async announce(userId: string, deviceId: string, online: boolean): Promise<void> {
    try {
      await this.env.USER_HUB.get(this.env.USER_HUB.idFromName(userId)).publish("relay", { deviceId, online, ts: Date.now() });
    } catch (e) {
      console.warn("relay presence publish failed", e);
    }
  }

  private sockets(tag: "host" | "conn"): WebSocket[] {
    return this.ctx.getWebSockets(tag).filter((ws) => ws.readyState === WebSocket.OPEN);
  }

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
      /* close handler cleans up */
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
