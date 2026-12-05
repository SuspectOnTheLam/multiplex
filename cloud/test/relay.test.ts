import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MAX_CONNECTIONS_PER_HOST, MAX_FRAME_BYTES, type RelayHost } from "../src/do/relay-host";
import { signAccessToken } from "../src/lib/jwt";
import type { TokenResponse } from "../src/routes/auth";
import { api, authed, mockGitHub, postJson, newGitHubUser, ofType, openSocket, signIn, type GitHubMock, type TestSocket } from "./helpers";

let gh: GitHubMock;
let mac: TokenResponse;
let phone: TokenResponse;
beforeEach(async () => {
  gh = mockGitHub();
  const u = newGitHubUser();
  mac = await signIn(gh, u, "Mac");
  phone = await signIn(gh, u, "Phone");
});
afterEach(() => vi.restoreAllMocks());

async function host(t: TokenResponse = mac): Promise<TestSocket> {
  const { res, socket } = await openSocket(`/v1/relay/host?deviceId=${t.deviceId}`, t.accessToken);
  expect(res.status).toBe(101);
  return socket!;
}

async function client(t: TokenResponse = phone, hostId = mac.deviceId): Promise<{ s: TestSocket; conn: string }> {
  const { res, socket } = await openSocket(`/v1/relay/connect?host=${hostId}`, t.accessToken);
  expect(res.status, await (res.status === 101 ? "" : res.clone().text())).toBe(101);
  const open = await socket!.next(ofType("open"));
  return { s: socket!, conn: open.conn };
}

describe("RelayHost", () => {
  it("only lets a device host as itself", async () => {
    const res = await openSocket(`/v1/relay/host?deviceId=${phone.deviceId}`, mac.accessToken);
    expect(res.res.status).toBe(403);
    expect((await res.res.json<any>()).error.code).toBe("DEVICE_MISMATCH");
    expect((await openSocket(`/v1/relay/host?deviceId=${mac.deviceId}`)).res.status).toBe(401);
  });

  it("refuses connections when the host is offline, unknown or another user's", async () => {
    const offline = await openSocket(`/v1/relay/connect?host=${mac.deviceId}`, phone.accessToken);
    expect(offline.res.status).toBe(503);
    expect((await offline.res.json<any>()).error.code).toBe("HOST_OFFLINE");

    await host();
    const stranger = await signIn(gh, newGitHubUser());
    const foreign = await openSocket(`/v1/relay/connect?host=${mac.deviceId}`, stranger.accessToken);
    expect(foreign.res.status).toBe(404);
    expect((await foreign.res.json<any>()).error.code).toBe("HOST_NOT_FOUND");
    const unknown = await openSocket(`/v1/relay/connect?host=nope`, phone.accessToken);
    expect(unknown.res.status).toBe(404);
  });

  it("enforces the same user inside the Durable Object too", async () => {
    await host();
    const stub = env.RELAY_HOST.get(env.RELAY_HOST.idFromName(mac.deviceId));
    const identity = { Upgrade: "websocket", "x-mx-session-id": "s", "x-mx-device-id": mac.deviceId };
    const exp = String(Math.floor(Date.now() / 1000) + 600);
    const res = await stub.fetch("https://internal/connect", { headers: { ...identity, "x-mx-user-id": "someone-else", "x-mx-token-exp": exp } });
    expect(res.status).toBe(403);
    // The token expiry is part of the identity the Worker must pass along.
    const noExp = await stub.fetch("https://internal/connect", { headers: { ...identity, "x-mx-user-id": mac.user.id } });
    expect(noExp.status).toBe(400);
  });

  it("re-checks the caller's device session inside the Durable Object", async () => {
    await host();
    await api("/v1/auth/signout", authed(phone.accessToken, { method: "POST" }));
    const stub = env.RELAY_HOST.get(env.RELAY_HOST.idFromName(mac.deviceId));
    const res = await stub.fetch("https://internal/connect", {
      headers: {
        Upgrade: "websocket",
        "x-mx-user-id": mac.user.id,
        "x-mx-session-id": phone.deviceId,
        "x-mx-device-id": mac.deviceId,
        "x-mx-token-exp": String(Math.floor(Date.now() / 1000) + 600),
      },
    });
    expect(res.status).toBe(401);
    expect((await res.json<any>()).error.code).toBe("SESSION_REVOKED");
  });

  it("forwards opaque frames both ways and reports open/close", async () => {
    const h = await host();
    const { s: p, conn } = await client();
    expect(await h.next()).toEqual({ type: "open", conn });

    p.send({ dataB64: "aGVsbG8=" });
    expect(await h.next()).toEqual({ conn, dataB64: "aGVsbG8=" });
    // The client cannot spoof another conn id: the DO stamps its own.
    p.send({ conn: "forged", dataB64: "eA==" });
    expect(await h.next()).toEqual({ conn, dataB64: "eA==" });

    const raw = `{"conn":"${conn}","dataB64":"d29ybGQ=","extra":"kept verbatim"}`;
    h.send(raw);
    expect(await p.next()).toEqual({ conn, dataB64: "d29ybGQ=", extra: "kept verbatim" });

    // Frames to an unknown conn bounce back as a close.
    h.send({ conn: "gone", dataB64: "eA==" });
    expect(await h.next()).toEqual({ type: "close", conn: "gone" });

    p.send({ type: "close" });
    expect((await p.closed).code).toBe(1000);
    expect(await h.next()).toEqual({ type: "close", conn });
  });

  it("lets the host drop a client", async () => {
    const h = await host();
    const { s: p, conn } = await client();
    await h.next(ofType("open"));
    h.send({ type: "close", conn });
    expect((await p.closed).code).toBe(1000);
  });

  it(`caps a host at ${MAX_CONNECTIONS_PER_HOST} connections`, async () => {
    const h = await host();
    const clients = [];
    for (let i = 0; i < MAX_CONNECTIONS_PER_HOST; i++) clients.push(await client());
    const ninth = await openSocket(`/v1/relay/connect?host=${mac.deviceId}`, phone.accessToken);
    expect(ninth.res.status).toBe(429);
    expect((await ninth.res.json<any>()).error.code).toBe("TOO_MANY_CONNECTIONS");
    // Freeing a slot admits a new client.
    clients[0]!.s.send({ type: "close" });
    await clients[0]!.s.closed;
    await h.next((m) => m.type === "close");
    const status = await env.RELAY_HOST.get(env.RELAY_HOST.idFromName(mac.deviceId)).status();
    expect(status).toEqual({ hostOnline: true, connections: MAX_CONNECTIONS_PER_HOST - 1 });
    await client();
  });

  it("closes the sender of a frame over 1 MiB", async () => {
    const h = await host();
    const { s: p } = await client();
    await h.next(ofType("open"));
    p.send({ dataB64: "A".repeat(MAX_FRAME_BYTES) });
    expect((await p.closed).code).toBe(1009);
    expect(await h.next()).toMatchObject({ type: "close" });

    const { s: p2, conn: c2 } = await client();
    await h.next(ofType("open"));
    // Exactly at the cap is fine.
    const prefix = `{"conn":"${c2}","dataB64":"`;
    const fits = prefix + "A".repeat(MAX_FRAME_BYTES - prefix.length - 2) + `"}`;
    expect(fits.length).toBe(MAX_FRAME_BYTES);
    h.send(fits);
    expect((await p2.next()).dataB64.length).toBe(MAX_FRAME_BYTES - prefix.length - 2);
    h.send(fits + " ");
    expect((await h.closed).code).toBe(1009);
  });

  it("drops clients when the host disconnects and supersedes an old host", async () => {
    const h1 = await host();
    const { s: p } = await client();
    await h1.next(ofType("open"));
    const h2 = await host();
    expect((await h1.closed).code).toBe(4409);
    expect((await p.closed).code).toBe(1012);
    // The new host is not told about the old host's clients.
    h2.send({ type: "ping" });
    expect(await h2.next()).toEqual({ type: "pong" });

    const { s: p2 } = await client();
    await h2.next(ofType("open"));
    h2.ws.close(1000, "bye");
    expect((await p2.closed).code).toBe(1012);
  });

  it("rejects binary and malformed frames", async () => {
    const h = await host();
    h.send({ conn: 1 });
    expect(await h.next()).toMatchObject({ type: "error", code: "INVALID_FRAME" });
    h.ws.send(new Uint8Array([1, 2, 3]));
    expect((await h.closed).code).toBe(1003);
  });

  it("publishes host presence on the uplink relay topic", async () => {
    const { socket: u } = await openSocket("/v1/uplink", phone.accessToken);
    u!.send({ type: "hello", protocol: "mx-uplink-v1", token: phone.accessToken, deviceId: "phone" });
    await u!.next(ofType("welcome"));
    u!.send({ type: "subscribe", topics: ["relay"] });
    await u!.next(ofType("subscribed"));
    const h = await host();
    expect(await u!.next(ofType("event"))).toMatchObject({ topic: "relay", data: { deviceId: mac.deviceId, online: true } });
    h.ws.close(1000, "bye");
    expect(await u!.next(ofType("event"))).toMatchObject({ topic: "relay", data: { deviceId: mac.deviceId, online: false } });
  });

  it("closes the host socket when the host device signs out", async () => {
    const h = await host();
    await api("/v1/auth/signout", authed(mac.accessToken, { method: "POST" }));
    expect((await h.closed).code).toBe(4401);
    const again = await openSocket(`/v1/relay/host?deviceId=${mac.deviceId}`, mac.accessToken);
    expect(again.res.status).toBe(401);
  });

  it("closes a client's relay connections when that client device signs out", async () => {
    const h = await host();
    const { s: p, conn } = await client();
    expect(await h.next()).toEqual({ type: "open", conn });
    expect((await api("/v1/auth/signout", authed(phone.accessToken, { method: "POST" }))).status).toBe(200);
    expect((await p.closed).code).toBe(4401);
    expect(await h.next()).toEqual({ type: "close", conn });
    // Nothing the revoked client sends can reach the host any more; the host itself stays up.
    h.send({ type: "ping" });
    expect(await h.next()).toEqual({ type: "pong" });
    expect(await env.RELAY_HOST.get(env.RELAY_HOST.idFromName(mac.deviceId)).status()).toEqual({ hostOnline: true, connections: 0 });
  });

  it("closes a client's relay connections when its refresh token is reused", async () => {
    const h = await host();
    const { s: p, conn } = await client();
    await h.next(ofType("open"));
    const rotated = await postJson("/v1/auth/refresh", { refreshToken: phone.refreshToken });
    expect(rotated.status).toBe(200);
    const reuse = await postJson("/v1/auth/refresh", { refreshToken: phone.refreshToken });
    expect((await reuse.json<any>()).error.code).toBe("REFRESH_TOKEN_REUSED");
    expect((await p.closed).code).toBe(4401);
    expect(await h.next()).toEqual({ type: "close", conn });
  });

  it("only closes the revoked device's clients among several", async () => {
    const h = await host();
    const { s: p1, conn: c1 } = await client();
    const { s: p2, conn: c2 } = await client(mac, mac.deviceId); // the Mac may also be its own client
    await h.next((m) => m.type === "open" && m.conn === c1);
    await h.next((m) => m.type === "open" && m.conn === c2);
    await api("/v1/auth/signout", authed(phone.accessToken, { method: "POST" }));
    expect((await p1.closed).code).toBe(4401);
    expect(await h.next(ofType("close"))).toEqual({ type: "close", conn: c1 });
    p2.send({ dataB64: "eA==" });
    // Exactly one close notice per client: the next frame is the data, not a duplicate.
    expect(await h.next()).toEqual({ conn: c2, dataB64: "eA==" });
  });

  it("closes sockets whose access token expired without a re-auth", async () => {
    const { socket: u } = await openSocket("/v1/uplink", phone.accessToken);
    u!.send({ type: "hello", protocol: "mx-uplink-v1", token: phone.accessToken, deviceId: "phone" });
    await u!.next(ofType("welcome"));
    u!.send({ type: "subscribe", topics: ["relay"] });
    await u!.next(ofType("subscribed"));

    const h = await host();
    await u!.next(ofType("event"));
    const { s: p, conn } = await client();
    await h.next(ofType("open"));
    const stub = env.RELAY_HOST.get(env.RELAY_HOST.idFromName(mac.deviceId));

    // Client token lapses first: it is closed and the host is told.
    await expireSockets(stub, "conn");
    expect(await runDurableObjectAlarm(stub)).toBe(true);
    expect(await p.closed).toEqual({ code: 4401, reason: "access token expired" });
    expect(await h.next()).toEqual({ type: "close", conn });

    // Then the host's: it goes, its clients go with 1012 and presence turns offline.
    const { s: p2 } = await client();
    await h.next(ofType("open"));
    await expireSockets(stub, "host");
    expect(await runDurableObjectAlarm(stub)).toBe(true);
    expect((await h.closed).code).toBe(4401);
    expect((await p2.closed).code).toBe(1012);
    expect(await u!.next(ofType("event"))).toMatchObject({ topic: "relay", data: { deviceId: mac.deviceId, online: false } });
  });

  it("keeps sockets open past the original token's expiry after a re-auth", async () => {
    const h = await host();
    const { s: p, conn } = await client();
    await h.next(ofType("open"));
    const stub = env.RELAY_HOST.get(env.RELAY_HOST.idFromName(mac.deviceId));
    await expireSockets(stub, "conn");
    await expireSockets(stub, "host");

    const fresh = await postJson("/v1/auth/refresh", { refreshToken: phone.refreshToken }).then((r) => r.json<TokenResponse>());
    p.send({ type: "auth", token: fresh.accessToken });
    expect(await p.next()).toEqual({ type: "authed", exp: expect.any(Number) });
    const macFresh = await postJson("/v1/auth/refresh", { refreshToken: mac.refreshToken }).then((r) => r.json<TokenResponse>());
    h.send({ type: "auth", token: macFresh.accessToken });
    const authedFrame = await h.next();
    expect(authedFrame.type).toBe("authed");
    expect(authedFrame.exp * 1000).toBeGreaterThan(Date.now());

    await runDurableObjectAlarm(stub);
    p.send({ dataB64: "c3RpbGw=" });
    expect(await h.next()).toEqual({ conn, dataB64: "c3RpbGw=" });
  });

  it("rejects a re-auth token from another device session or user, and an invalid one", async () => {
    const h = await host();
    const { s: p, conn } = await client();
    await h.next(ofType("open"));
    // The phone presenting the Mac's token: valid JWT, wrong device session.
    p.send({ type: "auth", token: mac.accessToken });
    expect((await p.closed).code).toBe(4401);
    expect(await h.next()).toEqual({ type: "close", conn });

    const { s: p2 } = await client();
    await h.next(ofType("open"));
    const forged = await signAccessToken(env, { sub: "someone-else", sid: phone.deviceId });
    p2.send({ type: "auth", token: forged.token });
    expect((await p2.closed).code).toBe(4401);
    await h.next(ofType("close"));

    h.send({ type: "auth", token: "not-a-jwt" });
    expect((await h.closed).code).toBe(4401);
  });
});

/** Moves the token expiry of every socket with `tag` far enough into the past that the alarm closes it. */
async function expireSockets(stub: DurableObjectStub<RelayHost>, tag: "host" | "conn"): Promise<void> {
  await runInDurableObject(stub, (_o: RelayHost, state) => {
    for (const ws of state.getWebSockets(tag)) {
      const a = ws.deserializeAttachment() as { exp: number };
      ws.serializeAttachment({ ...a, exp: Math.floor(Date.now() / 1000) - 120 });
    }
  });
}
