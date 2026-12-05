/**
 * Team routes (protocols.md §6.9, owner: team): presence with TTL and fan-out, pokes with a rate
 * limit, workspace sharing with access rules and snapshots, watchers, comments with mentions, and
 * notifications. Two fake accounts from twoUsers()/teamOrg().
 */
import { runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { combine, PRESENCE_TTL_MS, type OrgHub } from "../src/do/org-hub";
import type { TokenResponse } from "../src/routes/auth";
import { MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_INFLATED_BYTES, mentionTokens } from "../src/routes/team";
import { api, authed, newGitHubUser, ofType, openSocket, postJson, signIn, teamOrg, twoUsers, type TestSocket } from "./helpers";

afterEach(() => vi.restoreAllMocks());

const code = async (res: Response) => ((await res.json()) as any).error?.code;

function send(method: string, path: string, token: string, body?: unknown): Promise<Response> {
  const init: RequestInit = { method };
  if (body !== undefined) {
    init.headers = { "Content-Type": "application/json" };
    init.body = JSON.stringify(body);
  }
  return api(path, authed(token, init));
}

async function ok<T = any>(res: Promise<Response> | Response, status = 200): Promise<T> {
  const r = await res;
  const text = await r.text();
  expect(r.status, text).toBe(status);
  return JSON.parse(text) as T;
}

async function uplink(t: TokenResponse, deviceId: string): Promise<TestSocket> {
  const { res, socket } = await openSocket("/v1/uplink", t.accessToken);
  expect(res.status).toBe(101);
  socket!.send({ type: "hello", protocol: "mx-uplink-v1", token: t.accessToken, deviceId });
  await socket!.next(ofType("welcome"));
  socket!.send({ type: "subscribe", topics: ["team"] });
  await socket!.next(ofType("subscribed"));
  return socket!;
}

const teamEvent = (type: string) => (m: any) => m?.type === "event" && m.topic === "team" && m.data?.type === type;

async function setup() {
  const { a, b, gh } = await twoUsers();
  const org = await teamOrg(a, [b]);
  return { a, b, gh, org };
}

async function share(t: TokenResponse, orgId: string, body: Record<string, unknown> = {}) {
  return ok(
    send("POST", `/v1/orgs/${orgId}/shared-workspaces`, t.accessToken, {
      workspaceId: "ws-1",
      title: "Fix the login bug",
      access: "org",
      data: { branch: "wilson/login", status: "inProgress" },
      ...body,
    }),
    201,
  );
}

describe("presence", () => {
  it("heartbeats return the roster and fan out to the other member", async () => {
    const { a, b, org } = await setup();
    const sb = await uplink(b, "mac-b");
    const first = await ok(send("POST", `/v1/orgs/${org.id}/presence`, a.accessToken, { state: "active", deviceName: "Mac A" }));
    expect(first.members).toHaveLength(2);
    const me = first.members.find((m: any) => m.userId === a.user.id);
    expect(me).toMatchObject({ login: a.user.login, state: "active", deviceName: "Mac A" });
    expect(first.members.find((m: any) => m.userId === b.user.id)).toMatchObject({ state: "offline" });
    const ev = await sb.next(teamEvent("presence"));
    expect(ev.data.orgId).toBe(org.id);
    expect(ev.data.members.find((m: any) => m.userId === a.user.id).state).toBe("active");

    // The same heartbeat again changes nothing: no second event.
    await ok(send("POST", `/v1/orgs/${org.id}/presence`, a.accessToken, { state: "active", deviceName: "Mac A" }));
    await expect(sb.next(teamEvent("presence"), 300)).rejects.toThrow();
    // Idle is a change.
    await ok(send("POST", `/v1/orgs/${org.id}/presence`, a.accessToken, { state: "idle", deviceName: "Mac A" }));
    expect((await sb.next(teamEvent("presence"))).data.members.find((m: any) => m.userId === a.user.id).state).toBe("idle");

    const got = await ok(api(`/v1/orgs/${org.id}/presence`, authed(b.accessToken)));
    expect(got.members.find((m: any) => m.userId === a.user.id).state).toBe("idle");
  });

  it("expires entries after the TTL and publishes the change", async () => {
    const { a, b, org } = await setup();
    await ok(send("POST", `/v1/orgs/${org.id}/presence`, a.accessToken, { state: "active" }));
    const sb = await uplink(b, "mac-b");
    const hub = env.ORG_HUB.get(env.ORG_HUB.idFromName(org.id));
    expect((await hub.presence(org.id)).map((e) => e.userId)).toEqual([a.user.id]);
    // Not yet expired just before the TTL.
    expect(await runInDurableObject(hub, (o: OrgHub) => o.sweep(Date.now() + PRESENCE_TTL_MS - 5_000))).toBe(false);
    expect(await runInDurableObject(hub, (o: OrgHub) => o.sweep(Date.now() + PRESENCE_TTL_MS + 1_000))).toBe(true);
    const ev = await sb.next(teamEvent("presence"));
    expect(ev.data.members.every((m: any) => m.state === "offline")).toBe(true);
    // lastSeenAt of an offline member is their last heartbeat.
    expect(ev.data.members.find((m: any) => m.userId === a.user.id).lastSeenAt).toBeGreaterThan(0);
  });

  it("publishes an expiry noticed by another member's unchanged heartbeat", async () => {
    const { a, b, org } = await setup();
    const hub = env.ORG_HUB.get(env.ORG_HUB.idFromName(org.id));
    const t0 = Date.now();
    await runInDurableObject(hub, (o: OrgHub) => o.heartbeat(org.id, { userId: a.user.id, deviceId: "da", state: "active" }, t0));
    await runInDurableObject(hub, (o: OrgHub) => o.heartbeat(org.id, { userId: b.user.id, deviceId: "db", state: "active" }, t0));
    // B's device expires; A's next heartbeat is the same as before, before the alarm runs.
    const t1 = t0 + PRESENCE_TTL_MS - 1_000;
    await runInDurableObject(hub, (o: OrgHub) => o.heartbeat(org.id, { userId: a.user.id, deviceId: "da", state: "active" }, t1));
    const sa = await uplink(a, "mac-a");
    const t2 = t0 + PRESENCE_TTL_MS + 1_000;
    const roster = await runInDurableObject(hub, (o: OrgHub) =>
      o.heartbeat(org.id, { userId: a.user.id, deviceId: "da", state: "active" }, t2),
    );
    expect(roster.find((m) => m.userId === b.user.id)?.state).toBe("offline");
    const ev = await sa.next(teamEvent("presence"));
    expect(ev.data.members.find((m: any) => m.userId === b.user.id).state).toBe("offline");
    // The alarm finds nothing left to publish.
    expect(await runInDurableObject(hub, (o: OrgHub) => o.sweep(t2 + 1))).toBe(false);
  });

  it("shows a member's shared workspace only to members who may view it", async () => {
    const { a, b, gh } = await setup();
    const c = await signIn(gh, newGitHubUser(), "Mac C");
    const org = await teamOrg(a, [b, c]);
    const s = await share(a, org.id, { access: "users", userIds: [b.user.id] });
    const sc = await uplink(c, "mac-c");
    const sb = await uplink(b, "mac-b");
    const mine = await ok(send("POST", `/v1/orgs/${org.id}/presence`, a.accessToken, { state: "active", shareId: s.id }));
    expect(mine.members.find((m: any) => m.userId === a.user.id).shareId).toBe(s.id);
    expect((await sb.next(teamEvent("presence"))).data.members.find((m: any) => m.userId === a.user.id).shareId).toBe(s.id);
    const toC = (await sc.next(teamEvent("presence"))).data.members.find((m: any) => m.userId === a.user.id);
    expect(toC.state).toBe("active");
    expect(toC.shareId).toBeUndefined();
    const readC = await ok(api(`/v1/orgs/${org.id}/presence`, authed(c.accessToken)));
    expect(readC.members.find((m: any) => m.userId === a.user.id).shareId).toBeUndefined();
    // C can't claim to be looking at a share they can't view.
    const claim = await ok(send("POST", `/v1/orgs/${org.id}/presence`, c.accessToken, { state: "active", shareId: s.id }));
    expect(claim.members.find((m: any) => m.userId === c.user.id).shareId).toBeUndefined();
    // Comments on it are announced to its viewers only.
    await ok(send("POST", `/v1/shared-workspaces/${s.id}/comments`, b.accessToken, { body: "looks good" }), 201);
    expect((await sb.next(teamEvent("comments"))).data.shareId).toBe(s.id);
    await expect(sc.next(teamEvent("comments"), 300)).rejects.toThrow();
  });

  it("an offline heartbeat removes the device at once", async () => {
    const { a, org } = await setup();
    await ok(send("POST", `/v1/orgs/${org.id}/presence`, a.accessToken, { state: "active" }));
    const r = await ok(send("POST", `/v1/orgs/${org.id}/presence`, a.accessToken, { state: "offline" }));
    expect(r.members.find((m: any) => m.userId === a.user.id).state).toBe("offline");
  });

  it("combines devices: active wins, newest active device shown", () => {
    const rows = [
      { user_id: "u", device_id: "1", state: "idle" as const, device_name: "Old", share_id: null, last_seen_at: 30 },
      { user_id: "u", device_id: "2", state: "active" as const, device_name: "Laptop", share_id: "s1", last_seen_at: 20 },
    ];
    expect(combine(rows)).toEqual({ state: "active", deviceName: "Laptop", shareId: "s1", lastSeenAt: 30 });
    expect(combine([])).toBeUndefined();
  });

  it("404s non-members and 409s personal orgs", async () => {
    const { a, gh, org } = await setup();
    const stranger = await signIn(gh, newGitHubUser());
    const r = await send("POST", `/v1/orgs/${org.id}/presence`, stranger.accessToken, { state: "active" });
    expect(r.status).toBe(404);
    expect(await code(r)).toBe("ORG_NOT_FOUND");
    const p = await send("POST", `/v1/orgs/${a.user.id}/presence`, a.accessToken, { state: "active" });
    expect(p.status).toBe(409);
    expect(await code(p)).toBe("PERSONAL_ORG");
    expect((await api(`/v1/orgs/${org.id}/presence`, authed(stranger.accessToken))).status).toBe(404);
  });
});

describe("pokes", () => {
  it("notifies the target in realtime and rate-limits per pair", async () => {
    const { a, b, org } = await setup();
    const sb = await uplink(b, "mac-b");
    await ok(send("POST", `/v1/orgs/${org.id}/pokes`, a.accessToken, { toUserId: b.user.id, message: "lunch?" }));
    const ev = await sb.next(teamEvent("notification"));
    expect(ev.data.notification).toMatchObject({ kind: "poke", actorId: a.user.id, actorLogin: a.user.login, body: "lunch?", orgId: org.id });
    const again = await send("POST", `/v1/orgs/${org.id}/pokes`, a.accessToken, { toUserId: b.user.id });
    expect(again.status).toBe(429);
    expect(again.headers.get("Retry-After")).toMatch(/^\d+$/);
    expect(await code(again)).toBe("RATE_LIMITED");
    // The other direction is its own pair.
    await ok(send("POST", `/v1/orgs/${org.id}/pokes`, b.accessToken, { toUserId: a.user.id }));
    // A minute later the slot frees.
    await env.DB.prepare("UPDATE pokes SET at = at - 61000").run();
    await ok(send("POST", `/v1/orgs/${org.id}/pokes`, a.accessToken, { toUserId: b.user.id }));
    const list = await ok(api("/v1/notifications", authed(b.accessToken)));
    expect(list.notifications.filter((n: any) => n.kind === "poke")).toHaveLength(2);
  });

  it("refuses self-pokes, non-members and strangers", async () => {
    const { a, gh, org } = await setup();
    const self = await send("POST", `/v1/orgs/${org.id}/pokes`, a.accessToken, { toUserId: a.user.id });
    expect(self.status).toBe(400);
    const stranger = await signIn(gh, newGitHubUser());
    const toStranger = await send("POST", `/v1/orgs/${org.id}/pokes`, a.accessToken, { toUserId: stranger.user.id });
    expect(toStranger.status).toBe(404);
    expect(await code(toStranger)).toBe("MEMBER_NOT_FOUND");
    const fromStranger = await send("POST", `/v1/orgs/${org.id}/pokes`, stranger.accessToken, { toUserId: a.user.id });
    expect(fromStranger.status).toBe(404);
  });
});

describe("workspace sharing", () => {
  it("org access: every member sees it; the owner alone writes; revoked shares 404", async () => {
    const { a, b, gh, org } = await setup();
    const sb = await uplink(b, "mac-b");
    const s = await share(a, org.id);
    expect(s).toMatchObject({ orgId: org.id, ownerId: a.user.id, ownerLogin: a.user.login, workspaceId: "ws-1", access: "org", mine: true, branch: "wilson/login", status: "inProgress", watching: false, watchers: 0 });
    expect(s.deviceId).toBe(a.deviceId);
    expect((await sb.next(teamEvent("shared"))).data).toMatchObject({ orgId: org.id, shareId: s.id });

    const listB = await ok(api(`/v1/orgs/${org.id}/shared-workspaces`, authed(b.accessToken)));
    expect(listB.workspaces).toHaveLength(1);
    expect(listB.workspaces[0]).toMatchObject({ id: s.id, mine: false });
    expect(await ok(api(`/v1/shared-workspaces/${s.id}`, authed(b.accessToken)))).toMatchObject({ id: s.id });

    // Only the owner writes.
    const patchB = await send("PATCH", `/v1/shared-workspaces/${s.id}`, b.accessToken, { title: "mine now" });
    expect(patchB.status).toBe(403);
    expect(await code(patchB)).toBe("NOT_OWNER");
    expect((await send("DELETE", `/v1/shared-workspaces/${s.id}`, b.accessToken)).status).toBe(403);
    const patched = await ok(send("PATCH", `/v1/shared-workspaces/${s.id}`, a.accessToken, { data: { status: "inReview" } }));
    expect(patched).toMatchObject({ status: "inReview", branch: "wilson/login" });

    // A stranger never sees it.
    const stranger = await signIn(gh, newGitHubUser());
    expect((await api(`/v1/shared-workspaces/${s.id}`, authed(stranger.accessToken))).status).toBe(404);
    expect((await api(`/v1/orgs/${org.id}/shared-workspaces`, authed(stranger.accessToken))).status).toBe(404);

    // Re-sharing updates in place (200, same id).
    const again = await ok(send("POST", `/v1/orgs/${org.id}/shared-workspaces`, a.accessToken, { workspaceId: "ws-1", title: "Renamed", access: "org" }));
    expect(again.id).toBe(s.id);
    expect(again.title).toBe("Renamed");

    await ok(send("DELETE", `/v1/shared-workspaces/${s.id}`, a.accessToken));
    for (const t of [a, b]) {
      const r = await api(`/v1/shared-workspaces/${s.id}`, authed(t.accessToken));
      expect(r.status).toBe(404);
      expect(await code(r)).toBe("SHARE_NOT_FOUND");
    }
    expect((await ok(api(`/v1/orgs/${org.id}/shared-workspaces`, authed(b.accessToken)))).workspaces).toHaveLength(0);
  });

  it("users access: only granted members see it, and they are notified", async () => {
    const { a, b, gh } = await twoUsers();
    const c = await signIn(gh, newGitHubUser());
    const org = await teamOrg(a, [b, c]);
    const s = await share(a, org.id, { access: "users", userIds: [b.user.id] });
    expect(s.userIds).toEqual([b.user.id]);
    expect((await api(`/v1/shared-workspaces/${s.id}`, authed(b.accessToken))).status).toBe(200);
    expect((await api(`/v1/shared-workspaces/${s.id}`, authed(c.accessToken))).status).toBe(404);
    expect((await ok(api(`/v1/orgs/${org.id}/shared-workspaces`, authed(c.accessToken)))).workspaces).toHaveLength(0);
    const nb = await ok(api("/v1/notifications", authed(b.accessToken)));
    expect(nb.notifications[0]).toMatchObject({ kind: "share", shareId: s.id, actorId: a.user.id });
    expect(nb.unread).toBe(1);
    // Viewers don't see who else it is shared with.
    expect((await ok(api(`/v1/shared-workspaces/${s.id}`, authed(b.accessToken)))).userIds).toBeUndefined();
    // Granting a non-member is refused; users access needs someone.
    const stranger = await signIn(gh, newGitHubUser());
    const bad = await send("PATCH", `/v1/shared-workspaces/${s.id}`, a.accessToken, { userIds: [stranger.user.id] });
    expect(bad.status).toBe(404);
    const none = await send("POST", `/v1/orgs/${org.id}/shared-workspaces`, a.accessToken, { workspaceId: "ws-2", title: "x", access: "users", userIds: [] });
    expect(none.status).toBe(400);
    // Switching to org access opens it to everyone.
    await ok(send("PATCH", `/v1/shared-workspaces/${s.id}`, a.accessToken, { access: "org" }));
    expect((await api(`/v1/shared-workspaces/${s.id}`, authed(c.accessToken))).status).toBe(200);
  });

  it("personal orgs refuse sharing", async () => {
    const { a } = await twoUsers();
    const r = await send("POST", `/v1/orgs/${a.user.id}/shared-workspaces`, a.accessToken, { workspaceId: "w", title: "t", access: "org" });
    expect(r.status).toBe(409);
  });

  it("snapshots: owner uploads gzip or JSON, viewers read, 413 over the cap", async () => {
    const { a, b, org } = await setup();
    const s = await share(a, org.id);
    expect((await api(`/v1/shared-workspaces/${s.id}/snapshot`, authed(b.accessToken))).status).toBe(404);
    const doc = { items: [{ id: "i1", kind: "user", text: "hello" }], truncated: false };
    const gz = new Uint8Array(await new Response(new Blob([JSON.stringify(doc)]).stream().pipeThrough(new CompressionStream("gzip"))).arrayBuffer());
    const put = await ok(api(`/v1/shared-workspaces/${s.id}/snapshot`, authed(a.accessToken, { method: "PUT", headers: { "Content-Type": "application/gzip" }, body: gz })));
    expect(put.snapshotAt).toBeGreaterThan(0);
    const got = await api(`/v1/shared-workspaces/${s.id}/snapshot`, authed(b.accessToken));
    expect(got.status).toBe(200);
    expect(got.headers.get("Content-Type")).toBe("application/gzip");
    expect(Number(got.headers.get("X-Snapshot-At"))).toBe(put.snapshotAt);
    const text = await new Response(got.body!.pipeThrough(new DecompressionStream("gzip"))).text();
    expect(JSON.parse(text)).toEqual(doc);
    const obj = await env.BLOBS.get(`shares/${s.id}/items.json.gz`);
    expect(obj).not.toBeNull();
    await obj!.arrayBuffer();

    // Plain JSON is stored gzipped too.
    await ok(api(`/v1/shared-workspaces/${s.id}/snapshot`, authed(a.accessToken, { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(doc) })));
    expect((await ok(api(`/v1/shared-workspaces/${s.id}`, authed(b.accessToken)))).snapshotAt).toBeGreaterThan(0);

    // Viewers can't write; oversized uploads are refused.
    const byB = await api(`/v1/shared-workspaces/${s.id}/snapshot`, authed(b.accessToken, { method: "PUT", headers: { "Content-Type": "application/gzip" }, body: gz }));
    expect(byB.status).toBe(403);
    const big = new Uint8Array(MAX_SNAPSHOT_BYTES + 10);
    big[0] = 0x1f;
    big[1] = 0x8b;
    const tooBig = await api(`/v1/shared-workspaces/${s.id}/snapshot`, authed(a.accessToken, { method: "PUT", headers: { "Content-Type": "application/gzip" }, body: big }));
    expect(tooBig.status).toBe(413);
    const junk = await api(`/v1/shared-workspaces/${s.id}/snapshot`, authed(a.accessToken, { method: "PUT", headers: { "Content-Type": "application/octet-stream" }, body: new Uint8Array([1, 2, 3]) }));
    expect(junk.status).toBe(415);

    // Revoking drops the snapshot.
    await ok(send("DELETE", `/v1/shared-workspaces/${s.id}`, a.accessToken));
    expect(await env.BLOBS.get(`shares/${s.id}/items.json.gz`)).toBeNull();
    expect((await api(`/v1/shared-workspaces/${s.id}/snapshot`, authed(b.accessToken))).status).toBe(404);
  });
});

const gzipOf = async (bytes: Uint8Array): Promise<Uint8Array> =>
  new Uint8Array(await new Response(new Blob([bytes]).stream().pipeThrough(new CompressionStream("gzip"))).arrayBuffer());

const putGzip = (t: TokenResponse, shareId: string, body: Uint8Array) =>
  api(`/v1/shared-workspaces/${shareId}/snapshot`, authed(t.accessToken, { method: "PUT", headers: { "Content-Type": "application/gzip" }, body }));

describe("sharing after leaving the org", () => {
  it("removing a member revokes their shares, snapshots, grants and watches", async () => {
    const { a, b, gh } = await twoUsers();
    const c = await signIn(gh, newGitHubUser());
    const org = await teamOrg(a, [b, c]);
    const mine = await share(b, org.id, { workspaceId: "ws-b" });
    const theirs = await share(a, org.id, { workspaceId: "ws-a" });
    expect((await putGzip(b, mine.id, await gzipOf(new TextEncoder().encode('{"items":[],"truncated":false}')))).status).toBe(200);
    await ok(send("PUT", `/v1/shared-workspaces/${theirs.id}/watch`, b.accessToken));
    await ok(send("PUT", `/v1/shared-workspaces/${mine.id}/watch`, c.accessToken));
    const sc = await uplink(c, "mac-c");

    await ok(send("DELETE", `/v1/orgs/${org.id}/members/${b.user.id}`, a.accessToken));
    expect((await sc.next(teamEvent("shared"))).data).toEqual({ type: "shared", orgId: org.id, shareId: mine.id });

    // The ex-member can no longer read, comment on or watch their old share.
    for (const [method, path] of [
      ["GET", `/v1/shared-workspaces/${mine.id}`],
      ["GET", `/v1/shared-workspaces/${mine.id}/snapshot`],
      ["GET", `/v1/shared-workspaces/${mine.id}/comments`],
      ["POST", `/v1/shared-workspaces/${mine.id}/comments`],
      ["PUT", `/v1/shared-workspaces/${mine.id}/watch`],
      ["PUT", `/v1/shared-workspaces/${mine.id}/snapshot`],
    ] as const) {
      const body = method === "POST" ? { body: "still here @" + c.user.login } : undefined;
      const r = await send(method, path, b.accessToken, body);
      expect(r.status, `${method} ${path}`).toBe(404);
    }
    // The org no longer sees it, and the snapshot is gone.
    for (const t of [a, c]) {
      expect((await api(`/v1/shared-workspaces/${mine.id}`, authed(t.accessToken))).status).toBe(404);
      const list = await ok(api(`/v1/orgs/${org.id}/shared-workspaces`, authed(t.accessToken)));
      expect(list.workspaces.map((w: any) => w.id)).toEqual([theirs.id]);
    }
    expect(await env.BLOBS.get(`shares/${mine.id}/items.json.gz`)).toBeNull();
    // Their watch on a teammate's share went too.
    expect((await ok(api(`/v1/shared-workspaces/${theirs.id}`, authed(a.accessToken)))).watchers).toBe(0);
    expect((await ok(api("/v1/notifications", authed(c.accessToken)))).notifications).toHaveLength(0);
  });

  it("leaving revokes your shares; a share whose owner is not a member is treated as revoked", async () => {
    const { a, b, gh, org } = await setup();
    const s = await share(b, org.id);
    await ok(send("DELETE", `/v1/orgs/${org.id}/members/${b.user.id}`, b.accessToken));
    expect((await api(`/v1/shared-workspaces/${s.id}`, authed(b.accessToken))).status).toBe(404);
    expect((await api(`/v1/shared-workspaces/${s.id}`, authed(a.accessToken))).status).toBe(404);

    // A membership that disappeared without the cleanup (e.g. before it existed).
    const s2 = await share(a, org.id, { workspaceId: "ws-2" });
    const d = await signIn(gh, newGitHubUser());
    const org2 = await teamOrg(a, [d]);
    const s3 = await share(d, org2.id, { workspaceId: "ws-3" });
    await env.DB.prepare("DELETE FROM memberships WHERE org_id = ? AND user_id = ?").bind(org2.id, d.user.id).run();
    expect((await api(`/v1/shared-workspaces/${s3.id}`, authed(d.accessToken))).status).toBe(404);
    expect((await api(`/v1/shared-workspaces/${s3.id}`, authed(a.accessToken))).status).toBe(404);
    expect((await send("POST", `/v1/shared-workspaces/${s3.id}/comments`, d.accessToken, { body: "hi" })).status).toBe(404);
    expect((await ok(api(`/v1/orgs/${org2.id}/shared-workspaces`, authed(a.accessToken)))).workspaces).toHaveLength(0);
    expect((await ok(api(`/v1/shared-workspaces/${s2.id}`, authed(a.accessToken)))).id).toBe(s2.id);

    // Rejoining and sharing again starts a fresh share under the same id.
    const inv = await ok(postJson(`/v1/orgs/${org.id}/invites`, { role: "member" }, a.accessToken), 201);
    await ok(postJson(`/v1/invites/${inv.token}/accept`, {}, b.accessToken));
    expect((await api(`/v1/shared-workspaces/${s.id}`, authed(a.accessToken))).status).toBe(404);
    const again = await share(b, org.id);
    expect(again).toMatchObject({ id: s.id, watchers: 0 });
    expect(again.snapshotAt).toBeUndefined();
  });
});

describe("deleting the org", () => {
  it("removes every share's snapshot from R2, tells the viewers, and drops the org's notifications", async () => {
    const { a, b, gh } = await twoUsers();
    const c = await signIn(gh, newGitHubUser());
    const org = await teamOrg(a, [b, c]);
    const other = await teamOrg(b, [a]);
    const snap = async () => gzipOf(new TextEncoder().encode('{"items":[],"truncated":false}'));
    const forOrg = await share(a, org.id, { workspaceId: "ws-org" });
    const granted = await share(b, org.id, { workspaceId: "ws-users", access: "users", userIds: [a.user.id] });
    const revoked = await share(c, org.id, { workspaceId: "ws-revoked" });
    const kept = await share(b, other.id, { workspaceId: "ws-kept" });
    for (const [t, s] of [[a, forOrg], [b, granted], [c, revoked], [b, kept]] as const) {
      expect((await putGzip(t, s.id, await snap())).status).toBe(200);
    }
    await ok(send("DELETE", `/v1/shared-workspaces/${revoked.id}`, c.accessToken));
    // An upload that raced the revoke and left its blob behind.
    await env.BLOBS.put(`shares/${revoked.id}/items.json.gz`, await snap());
    await ok(send("POST", `/v1/shared-workspaces/${forOrg.id}/comments`, a.accessToken, { body: `@${c.user.login} look` }), 201);
    await ok(send("POST", `/v1/orgs/${org.id}/pokes`, a.accessToken, { toUserId: b.user.id }));
    await ok(send("POST", `/v1/orgs/${other.id}/pokes`, b.accessToken, { toUserId: a.user.id }));
    const sb = await uplink(b, "mac-b");
    const sc = await uplink(c, "mac-c");
    const shared = (id: string) => (m: any) => teamEvent("shared")(m) && m.data.shareId === id;

    await ok(send("DELETE", `/v1/orgs/${org.id}`, a.accessToken));

    // Viewers hear about every live share; c never could see the `users` share.
    expect((await sb.next(shared(forOrg.id))).data).toEqual({ type: "shared", orgId: org.id, shareId: forOrg.id });
    await sb.next(shared(granted.id));
    await sc.next(shared(forOrg.id));
    await expect(sc.next(shared(granted.id), 300)).rejects.toThrow();
    // Nothing of the org is left in R2; the other org's share is untouched.
    for (const s of [forOrg, granted, revoked]) {
      expect((await env.BLOBS.list({ prefix: `shares/${s.id}/` })).objects, s.id).toHaveLength(0);
    }
    expect(await env.BLOBS.get(`shares/${kept.id}/items.json.gz`)).not.toBeNull();
    expect((await ok(api(`/v1/shared-workspaces/${kept.id}`, authed(a.accessToken)))).id).toBe(kept.id);
    for (const t of [a, b, c]) {
      for (const s of [forOrg, granted]) expect((await api(`/v1/shared-workspaces/${s.id}`, authed(t.accessToken))).status).toBe(404);
    }
    // The org's shares, grants, notifications and poke limits are gone; the other org's poke stays.
    const count = async (sql: string, ...binds: unknown[]) => (await env.DB.prepare(sql).bind(...binds).first<{ n: number }>())!.n;
    expect(await count("SELECT COUNT(*) AS n FROM shared_workspaces WHERE org_id = ?", org.id)).toBe(0);
    expect(await count("SELECT COUNT(*) AS n FROM notifications WHERE org_id = ?", org.id)).toBe(0);
    expect(await count("SELECT COUNT(*) AS n FROM pokes WHERE org_id = ?", org.id)).toBe(0);
    expect(await count("SELECT COUNT(*) AS n FROM pokes WHERE org_id = ?", other.id)).toBe(1);
    expect((await ok(api("/v1/notifications", authed(c.accessToken)))).notifications).toHaveLength(0);
    expect((await ok(api("/v1/notifications", authed(a.accessToken)))).notifications.map((n: any) => n.orgId)).toEqual([other.id]);
  });
});

describe("snapshot size limits", () => {
  it("refuses gzip that inflates past the cap, and invalid gzip", async () => {
    const { a, org } = await setup();
    const s = await share(a, org.id);
    // A few KiB of gzip that would inflate to more than the cap.
    const bomb = await gzipOf(new Uint8Array(MAX_SNAPSHOT_INFLATED_BYTES + 1024));
    expect(bomb.byteLength).toBeLessThan(MAX_SNAPSHOT_BYTES);
    const r = await putGzip(a, s.id, bomb);
    expect(r.status).toBe(413);
    expect(await code(r)).toBe("PAYLOAD_TOO_LARGE");
    expect(await env.BLOBS.get(`shares/${s.id}/items.json.gz`)).toBeNull();
    // Just under the cap is fine.
    const fits = await gzipOf(new Uint8Array(MAX_SNAPSHOT_INFLATED_BYTES - 1024));
    expect((await putGzip(a, s.id, fits)).status).toBe(200);
    // The gzip magic followed by junk is not a snapshot.
    const junk = new Uint8Array([0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 0xde, 0xad, 0xbe, 0xef]);
    expect((await putGzip(a, s.id, junk)).status).toBe(400);
    // Plain JSON is the uncompressed form: the same cap applies.
    const bigJson = JSON.stringify({ items: [], pad: "x".repeat(MAX_SNAPSHOT_INFLATED_BYTES) });
    const pj = await api(`/v1/shared-workspaces/${s.id}/snapshot`, authed(a.accessToken, { method: "PUT", headers: { "Content-Type": "application/json" }, body: bigJson }));
    expect(pj.status).toBe(413);
  });
});

describe("share realtime fan-out", () => {
  it("reaches only the people who may view the share, before and after a change", async () => {
    const { a, b, gh } = await twoUsers();
    const c = await signIn(gh, newGitHubUser());
    const org = await teamOrg(a, [b, c]);
    const sb = await uplink(b, "mac-b");
    const sc = await uplink(c, "mac-c");
    const shared = (id: string) => (m: any) => teamEvent("shared")(m) && m.data.shareId === id;

    const s = await share(a, org.id, { access: "users", userIds: [b.user.id] });
    await sb.next(shared(s.id));
    await expect(sc.next(shared(s.id), 300)).rejects.toThrow();

    // A snapshot upload only reaches the grantees.
    expect((await putGzip(a, s.id, await gzipOf(new TextEncoder().encode('{"items":[]}')))).status).toBe(200);
    await sb.next(shared(s.id));
    await expect(sc.next(shared(s.id), 300)).rejects.toThrow();

    // Moving the grant from b to c tells both (b's list drops it, c's gains it).
    await ok(send("PATCH", `/v1/shared-workspaces/${s.id}`, a.accessToken, { userIds: [c.user.id] }));
    await sb.next(shared(s.id));
    await sc.next(shared(s.id));
    await ok(send("PATCH", `/v1/shared-workspaces/${s.id}`, a.accessToken, { data: { status: "inReview" } }));
    await sc.next(shared(s.id));
    await expect(sb.next(shared(s.id), 300)).rejects.toThrow();

    // Revoking reaches the current grantees only.
    await ok(send("DELETE", `/v1/shared-workspaces/${s.id}`, a.accessToken));
    await sc.next(shared(s.id));
    await expect(sb.next(shared(s.id), 300)).rejects.toThrow();

    // Org access reaches everyone, and narrowing it again still tells everyone once.
    const o = await share(a, org.id, { workspaceId: "ws-org" });
    await sb.next(shared(o.id));
    await sc.next(shared(o.id));
    await ok(send("PATCH", `/v1/shared-workspaces/${o.id}`, a.accessToken, { access: "users", userIds: [b.user.id] }));
    await sb.next(shared(o.id));
    await sc.next(shared(o.id));
  });
});

describe("watchers and mentions", () => {
  it("watchers get activity; the author never gets their own", async () => {
    const { a, b, org } = await setup();
    const s = await share(a, org.id);
    const w = await ok(send("PUT", `/v1/shared-workspaces/${s.id}/watch`, b.accessToken));
    expect(w).toMatchObject({ watching: true, watchers: 1 });
    expect((await ok(api(`/v1/shared-workspaces/${s.id}`, authed(a.accessToken)))).watching).toBe(false);
    const sb = await uplink(b, "mac-b");
    const act = await ok(send("POST", `/v1/shared-workspaces/${s.id}/activity`, a.accessToken, { kind: "prOpened", text: "Opened PR #12" }));
    expect(act.notified).toBe(1);
    expect((await sb.next(teamEvent("notification"))).data.notification).toMatchObject({ kind: "activity", body: "Opened PR #12", shareId: s.id });
    expect((await send("POST", `/v1/shared-workspaces/${s.id}/activity`, b.accessToken, { kind: "x", text: "y" })).status).toBe(403);
    const un = await ok(send("DELETE", `/v1/shared-workspaces/${s.id}/watch`, b.accessToken));
    expect(un).toMatchObject({ watching: false, watchers: 0 });
    expect((await ok(send("POST", `/v1/shared-workspaces/${s.id}/activity`, a.accessToken, { kind: "prMerged", text: "Merged" }))).notified).toBe(0);
    expect((await ok(api("/v1/notifications", authed(a.accessToken)))).notifications).toHaveLength(0);
  });

  it("comments resolve @mentions; mentioned users, watchers and the owner are notified, never the author", async () => {
    const { a, b, gh } = await twoUsers();
    const c = await signIn(gh, newGitHubUser());
    const org = await teamOrg(a, [b, c]);
    const s = await share(a, org.id);
    await ok(send("PUT", `/v1/shared-workspaces/${s.id}/watch`, c.accessToken));
    const sa = await uplink(a, "mac-a");
    const comment = await ok(
      send("POST", `/v1/shared-workspaces/${s.id}/comments`, b.accessToken, { body: `Looks good @${a.user.login.toUpperCase()} cc @nobody and @${b.user.login}` }),
      201,
    );
    expect(comment).toMatchObject({ shareId: s.id, userId: b.user.id, login: b.user.login });
    expect(comment.mentions).toEqual([a.user.login, b.user.login]);
    expect((await sa.next(teamEvent("comments"))).data).toEqual({ type: "comments", shareId: s.id });

    const na = await ok(api("/v1/notifications", authed(a.accessToken)));
    expect(na.notifications.map((n: any) => n.kind)).toEqual(["mention"]);
    const nc = await ok(api("/v1/notifications", authed(c.accessToken)));
    expect(nc.notifications.map((n: any) => n.kind)).toEqual(["comment"]);
    const nb = await ok(api("/v1/notifications", authed(b.accessToken)));
    expect(nb.notifications).toHaveLength(0);

    const list = await ok(api(`/v1/shared-workspaces/${s.id}/comments`, authed(c.accessToken)));
    expect(list.comments.map((x: any) => x.id)).toEqual([comment.id]);
    const long = await send("POST", `/v1/shared-workspaces/${s.id}/comments`, b.accessToken, { body: "x".repeat(4001) });
    expect(long.status).toBe(400);
  });

  it("parses mention tokens", () => {
    expect(mentionTokens("hi @alice, @bob-smith! email a@b.com @@x @Alice")).toEqual(["alice", "bob-smith"]);
    expect(mentionTokens("@carol-")).toEqual(["carol"]);
  });
});

describe("notifications", () => {
  it("lists newest first with a cursor and marks read by id or all", async () => {
    const { a, b, org } = await setup();
    const s = await share(a, org.id);
    for (let i = 0; i < 3; i++) {
      await ok(send("POST", `/v1/shared-workspaces/${s.id}/comments`, b.accessToken, { body: `note ${i}` }), 201);
    }
    const page1 = await ok(api("/v1/notifications?limit=2", authed(a.accessToken)));
    expect(page1.notifications).toHaveLength(2);
    expect(page1.unread).toBe(3);
    expect(page1.notifications[0].body).toBe("note 2");
    const page2 = await ok(api(`/v1/notifications?limit=2&after=${page1.notifications[1].id}`, authed(a.accessToken)));
    expect(page2.notifications.map((n: any) => n.body)).toEqual(["note 0"]);

    const r1 = await ok(postJson("/v1/notifications/read", { ids: [page1.notifications[0].id] }, a.accessToken));
    expect(r1.unread).toBe(2);
    // Someone else's ids change nothing.
    expect((await ok(postJson("/v1/notifications/read", { ids: [page1.notifications[1].id] }, b.accessToken))).unread).toBe(0);
    const r2 = await ok(postJson("/v1/notifications/read", { all: true }, a.accessToken));
    expect(r2.unread).toBe(0);
    const after = await ok(api("/v1/notifications", authed(a.accessToken)));
    expect(after.notifications.every((n: any) => typeof n.readAt === "number")).toBe(true);
    expect((await postJson("/v1/notifications/read", {}, a.accessToken)).status).toBe(400);
  });
});
