import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { UserHub } from "../src/do/user-hub";
import { LOG_MAX_AGE_MS, LOG_MAX_EVENTS_PER_TOPIC } from "../src/do/user-hub";
import type { TokenResponse } from "../src/routes/auth";
import { signAccessToken } from "../src/lib/jwt";
import { api, authed, mockGitHub, newGitHubUser, ofType, openSocket, postJson, signIn, type GitHubMock, type TestSocket } from "./helpers";

let gh: GitHubMock;
let me: TokenResponse;
beforeEach(async () => {
  gh = mockGitHub();
  me = await signIn(gh);
});
afterEach(() => vi.restoreAllMocks());

const hubFor = (userId: string) => env.USER_HUB.get(env.USER_HUB.idFromName(userId));

async function connect(t: TokenResponse = me, deviceId = "mac-1"): Promise<TestSocket> {
  const { res, socket } = await openSocket("/v1/uplink", t.accessToken);
  expect(res.status).toBe(101);
  socket!.send({ type: "hello", protocol: "mx-uplink-v1", token: t.accessToken, deviceId });
  const welcome = await socket!.next(ofType("welcome"));
  expect(welcome).toEqual({ type: "welcome", revision: expect.any(Number), offset: expect.any(Number) });
  return socket!;
}

async function subscribe(s: TestSocket, topics: string[], after?: number) {
  s.send({ type: "subscribe", topics, ...(after !== undefined ? { after } : {}) });
  return s.next(ofType("subscribed"));
}

describe("UserHub uplink", () => {
  it("requires a device token on the upgrade", async () => {
    const { res } = await openSocket("/v1/uplink");
    expect(res.status).toBe(401);
  });

  it("handshakes hello → welcome with the user's sync revision", async () => {
    await postJson("/v1/sync/push", { deviceId: "mac-1", changes: [{ entity: "repo", id: "r", revision: 1, data: {} }] }, me.accessToken);
    const { socket } = await openSocket("/v1/uplink", me.accessToken);
    socket!.send({ type: "hello", protocol: "mx-uplink-v1", token: me.accessToken, deviceId: "mac-1" });
    expect(await socket!.next()).toEqual({ type: "welcome", revision: 1, offset: 1 });
  });

  it("rejects frames before hello, unknown protocol versions and foreign tokens", async () => {
    const a = (await openSocket("/v1/uplink", me.accessToken)).socket!;
    a.send({ type: "subscribe", topics: ["sync"] });
    expect((await a.closed).code).toBe(4401);

    const b = (await openSocket("/v1/uplink", me.accessToken)).socket!;
    b.send({ type: "hello", protocol: "mx-uplink-v2", token: me.accessToken, deviceId: "d" });
    expect(await b.next()).toMatchObject({ type: "error", code: "UNSUPPORTED_PROTOCOL" });
    expect((await b.closed).code).toBe(4426);

    const other = await signIn(gh, newGitHubUser());
    const c = (await openSocket("/v1/uplink", me.accessToken)).socket!;
    c.send({ type: "hello", protocol: "mx-uplink-v1", token: other.accessToken, deviceId: "d" });
    expect((await c.closed).code).toBe(4401);

    const d = (await openSocket("/v1/uplink", me.accessToken)).socket!;
    d.send({ type: "hello", protocol: "mx-uplink-v1", token: "garbage", deviceId: "d" });
    expect((await d.closed).code).toBe(4401);

    const e = (await openSocket("/v1/uplink", me.accessToken)).socket!;
    e.send("not json");
    expect((await e.closed).code).toBe(4400);
  });

  it("fans out sync pushes to every subscribed device of the user", async () => {
    const mac = await connect(me, "mac-1");
    const laptop = await connect(me, "mac-2");
    const unsubscribed = await connect(me, "mac-3");
    await subscribe(mac, ["sync"]);
    await subscribe(laptop, ["sync", "relay"]);

    const res = await postJson(
      "/v1/sync/push",
      { deviceId: "mac-1", changes: [{ entity: "workspace", id: "w1", revision: 2, data: { title: "Hello" } }] },
      me.accessToken,
    );
    expect(res.status).toBe(200);
    for (const s of [mac, laptop]) {
      const ev = await s.next(ofType("event"));
      expect(ev).toEqual({
        type: "event",
        topic: "sync",
        offset: 1,
        data: {
          revision: 1,
          deviceId: me.deviceId,
          sessionId: me.deviceId,
          changes: [{ entity: "workspace", id: "w1", revision: 2, data: { title: "Hello" }, serverRevision: 1, deviceId: me.deviceId }],
        },
      });
    }
    unsubscribed.send({ type: "ping" });
    expect(await unsubscribed.next()).toEqual({ type: "pong" });
    expect(unsubscribed.pending()).toEqual([]);

    // Another user's devices hear nothing.
    const other = await signIn(gh, newGitHubUser());
    const theirs = await connect(other);
    await subscribe(theirs, ["sync"]);
    await postJson("/v1/sync/push", { deviceId: "x", changes: [{ entity: "repo", id: "r", revision: 1, data: {} }] }, me.accessToken);
    expect((await mac.next(ofType("event"))).offset).toBe(2);
    theirs.send({ type: "ping" });
    expect(await theirs.next()).toEqual({ type: "pong" });
  });

  it("resumes after an offset from the bounded log", async () => {
    const hub = hubFor(me.user.id);
    for (let i = 1; i <= 5; i++) await hub.publish("sync", { n: i });
    await hub.publish("relay", { deviceId: "d", online: true });
    const s = await connect();
    s.send({ type: "subscribe", topics: ["sync"], after: 3 });
    expect(await s.next()).toEqual({ type: "event", topic: "sync", offset: 4, data: { n: 4 } });
    expect(await s.next()).toEqual({ type: "event", topic: "sync", offset: 5, data: { n: 5 } });
    expect(await s.next()).toEqual({ type: "subscribed", topics: ["sync"], offset: 6 });
    // Subscribing to relay later replays only relay events.
    s.send({ type: "subscribe", topics: ["relay"], after: 0 });
    expect(await s.next()).toMatchObject({ type: "event", topic: "relay", offset: 6 });
    expect(await s.next()).toEqual({ type: "subscribed", topics: ["sync", "relay"], offset: 6 });
    // Live events continue after replay.
    await hub.publish("sync", { n: 7 });
    expect(await s.next()).toEqual({ type: "event", topic: "sync", offset: 7, data: { n: 7 } });
  });

  it("signals a gap when the log no longer covers the requested offset (count bound)", async () => {
    const hub = hubFor(me.user.id);
    const total = LOG_MAX_EVENTS_PER_TOPIC + 5;
    for (let i = 1; i <= total; i++) await hub.publish("sync", { n: i });
    const kept = await runInDurableObject(hub, (_o: UserHub, state) =>
      state.storage.sql.exec<{ n: number; lo: number }>("SELECT COUNT(*) AS n, MIN(offset) AS lo FROM events").one(),
    );
    expect(kept).toEqual({ n: LOG_MAX_EVENTS_PER_TOPIC, lo: 6 });

    const s = await connect();
    s.send({ type: "subscribe", topics: ["sync"], after: 2 });
    expect(await s.next()).toEqual({ type: "gap", topic: "sync", after: 2, offset: total });
    expect(await s.next()).toEqual({ type: "subscribed", topics: ["sync"], offset: total });

    // An offset still covered replays normally.
    const t = await connect();
    t.send({ type: "subscribe", topics: ["sync"], after: total - 1 });
    expect(await t.next()).toEqual({ type: "event", topic: "sync", offset: total, data: { n: total } });
  });

  it("drops events older than 5 minutes and signals a gap for them", async () => {
    const hub = hubFor(me.user.id);
    await hub.publish("sync", { n: 1 });
    await hub.publish("sync", { n: 2 });
    await runInDurableObject(hub, (_o: UserHub, state) => {
      state.storage.sql.exec("UPDATE events SET ts = ? WHERE offset = 1", Date.now() - LOG_MAX_AGE_MS - 1000);
    });
    const s = await connect();
    s.send({ type: "subscribe", topics: ["sync"], after: 0 });
    expect(await s.next()).toEqual({ type: "gap", topic: "sync", after: 0, offset: 2 });
    const t = await connect();
    t.send({ type: "subscribe", topics: ["sync"], after: 1 });
    expect(await t.next()).toEqual({ type: "event", topic: "sync", offset: 2, data: { n: 2 } });
  });

  it("treats an offset ahead of the server as a gap", async () => {
    const s = await connect();
    s.send({ type: "subscribe", topics: ["sync"], after: 99 });
    expect(await s.next()).toEqual({ type: "gap", topic: "sync", after: 99, offset: 0 });
  });

  it("tracks acks and validates frames", async () => {
    const hub = hubFor(me.user.id);
    await hub.publish("sync", { n: 1 });
    const s = await connect();
    await subscribe(s, ["sync"]);
    s.send({ type: "ack", offset: 1 });
    s.send({ type: "ack", offset: 50 });
    expect(await s.next()).toMatchObject({ type: "error", code: "INVALID_OFFSET" });
    s.send({ type: "subscribe", topics: ["nope"] });
    expect(await s.next()).toMatchObject({ type: "error", code: "INVALID_TOPIC" });
    s.send({ type: "wat" });
    expect(await s.next()).toMatchObject({ type: "error", code: "UNKNOWN_TYPE" });
    s.send({ type: "hello", protocol: "mx-uplink-v1", token: me.accessToken, deviceId: "x" });
    expect(await s.next()).toMatchObject({ type: "error", code: "ALREADY_AUTHENTICATED" });
    const conns = await hub.connections();
    expect(conns.find((c) => c.deviceId === "mac-1")).toMatchObject({ authed: true, topics: ["sync"], lastAck: 1 });
  });

  it("answers heartbeats, including the hibernation auto-response", async () => {
    const s = await connect();
    s.send('{"type":"ping"}');
    expect(await s.next()).toEqual({ type: "pong" });
    s.send({ type: "ping", ts: 1 });
    expect(await s.next()).toEqual({ type: "pong" });
  });

  it("closes sockets that never say hello", async () => {
    const hub = hubFor(me.user.id);
    const s = (await openSocket("/v1/uplink", me.accessToken)).socket!;
    await runInDurableObject(hub, (_o: UserHub, state) => {
      for (const ws of state.getWebSockets()) {
        const a = ws.deserializeAttachment() as { connectedAt: number };
        ws.serializeAttachment({ ...a, connectedAt: 0 });
      }
    });
    expect(await runDurableObjectAlarm(hub)).toBe(true);
    expect((await s.closed).code).toBe(4401);
  });

  it("disconnects a device's uplink when it signs out, leaving its other devices", async () => {
    const u = newGitHubUser();
    const a = await signIn(gh, u, "Desk");
    const b = await signIn(gh, u, "Laptop");
    const sa = await connect(a, "desk");
    const sb = await connect(b, "laptop");
    expect((await api("/v1/auth/signout", authed(a.accessToken, { method: "POST" }))).status).toBe(200);
    expect((await sa.closed).code).toBe(4403);
    sb.send({ type: "ping" });
    expect(await sb.next()).toEqual({ type: "pong" });
  });

  it("closes an authenticated socket whose access token expired without a re-auth", async () => {
    const hub = hubFor(me.user.id);
    const s = await connect();
    const keep = await connect(me, "mac-2");
    await runInDurableObject(hub, (_o: UserHub, state) => {
      for (const ws of state.getWebSockets()) {
        const a = ws.deserializeAttachment() as { exp: number; deviceId: string };
        if (a.deviceId === "mac-1") ws.serializeAttachment({ ...a, exp: Math.floor(Date.now() / 1000) - 120 });
      }
    });
    expect(await runDurableObjectAlarm(hub)).toBe(true);
    expect(await s.closed).toEqual({ code: 4401, reason: "access token expired" });
    keep.send({ type: "ping" });
    expect(await keep.next()).toEqual({ type: "pong" });
  });

  it("extends a socket's authorization with a re-auth frame", async () => {
    const hub = hubFor(me.user.id);
    const s = await connect();
    await subscribe(s, ["sync"]);
    await runInDurableObject(hub, (_o: UserHub, state) => {
      for (const ws of state.getWebSockets()) {
        const a = ws.deserializeAttachment() as { exp: number };
        ws.serializeAttachment({ ...a, exp: Math.floor(Date.now() / 1000) - 120 });
      }
    });
    const fresh = await postJson("/v1/auth/refresh", { refreshToken: me.refreshToken }).then((r) => r.json<TokenResponse>());
    s.send({ type: "auth", token: fresh.accessToken });
    const ok = await s.next();
    expect(ok).toEqual({ type: "authed", exp: expect.any(Number) });
    expect(ok.exp * 1000).toBeGreaterThan(Date.now());
    await runDurableObjectAlarm(hub);
    await hub.publish("sync", { n: 1 });
    expect(await s.next()).toMatchObject({ type: "event", topic: "sync", data: { n: 1 } });
  });

  it("closes a socket that re-auths with another device session's or user's token", async () => {
    const u = newGitHubUser();
    const a = await signIn(gh, u, "Desk");
    const b = await signIn(gh, u, "Laptop");
    const sa = await connect(a, "desk");
    sa.send({ type: "auth", token: b.accessToken });
    expect((await sa.closed).code).toBe(4401);

    const sb = await connect(b, "laptop");
    const forged = await signAccessToken(env, { sub: "someone-else", sid: b.deviceId });
    sb.send({ type: "auth", token: forged.token });
    expect((await sb.closed).code).toBe(4401);

    const before = (await openSocket("/v1/uplink", me.accessToken)).socket!;
    before.send({ type: "auth", token: me.accessToken });
    expect((await before.closed).code).toBe(4401); // auth is not a substitute for hello
  });

  it("signals a sync gap when a fan-out was lost (the revision skips)", async () => {
    const hub = hubFor(me.user.id);
    const s = await connect();
    await subscribe(s, ["sync"]);
    expect(await hub.publish("sync", { revision: 1, changes: [] })).toBe(1);
    expect(await s.next()).toMatchObject({ type: "event", offset: 1, data: { revision: 1 } });
    // Revision 2's fan-out never arrived; revision 3 reveals the hole.
    expect(await hub.publish("sync", { revision: 3, changes: [] })).toBe(2);
    expect(await s.next()).toEqual({ type: "gap", topic: "sync", after: 1, offset: 1 });
    expect(await s.next()).toMatchObject({ type: "event", offset: 2, data: { revision: 3 } });
    // Duplicates and out-of-order revisions are not holes.
    await hub.publish("sync", { revision: 3, changes: [] });
    await hub.publish("sync", { revision: 4, changes: [] });
    expect(await s.next()).toMatchObject({ type: "event", offset: 3 });
    expect(await s.next()).toMatchObject({ type: "event", offset: 4 });

    // A resume from before the hole is told to repair; one from after it replays normally.
    const t = await connect(me, "mac-2");
    t.send({ type: "subscribe", topics: ["sync"], after: 1 });
    expect(await t.next()).toEqual({ type: "gap", topic: "sync", after: 1, offset: 4 });
    const v = await connect(me, "mac-3");
    v.send({ type: "subscribe", topics: ["sync"], after: 2 });
    expect(await v.next()).toMatchObject({ type: "event", offset: 3 });
  });

  it("does not let relay presence offsets be mistaken for gaps", async () => {
    const hub = hubFor(me.user.id);
    await hub.publish("relay", { deviceId: "d", online: true, ts: 1 });
    await hub.publish("sync", { revision: 1, changes: [] });
    const s = await connect();
    s.send({ type: "subscribe", topics: ["sync"], after: 0 });
    expect(await s.next()).toMatchObject({ type: "event", topic: "sync", offset: 2, data: { revision: 1 } });
  });
});
