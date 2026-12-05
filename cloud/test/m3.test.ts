/** M3 routes (protocols.md §5.9): orgs, members, invites, devices, export, share links, sync stamping. */
import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { sha256Hex } from "../src/lib/crypto";
import type { TokenResponse } from "../src/routes/auth";
import { api, authed, mockGitHub, newGitHubUser, postJson, signIn, type GitHubMock } from "./helpers";

let gh: GitHubMock;
let me: TokenResponse;
beforeEach(async () => {
  gh = mockGitHub();
  me = await signIn(gh);
});
afterEach(() => vi.restoreAllMocks());

function send(method: string, path: string, token: string, body?: unknown): Promise<Response> {
  const init: RequestInit = { method };
  if (body !== undefined) {
    init.headers = { "Content-Type": "application/json" };
    init.body = JSON.stringify(body);
  }
  return api(path, authed(token, init));
}
const getJson = async (path: string, token: string) => {
  const res = await api(path, authed(token));
  return { status: res.status, body: await res.json<any>() };
};
const code = async (res: Response) => ((await res.json()) as any).error?.code;

async function newOrg(token = me.accessToken, name = "Acme") {
  const res = await postJson("/v1/orgs", { name }, token);
  expect(res.status).toBe(201);
  return res.json<any>();
}

async function invite(orgId: string, role: "admin" | "member" = "member", token = me.accessToken) {
  const res = await postJson(`/v1/orgs/${orgId}/invites`, { role }, token);
  expect(res.status).toBe(201);
  return res.json<{ token: string; url: string; expiresAt: number }>();
}

describe("/v1/me (M3)", () => {
  it("adds the email, org plans and roles", async () => {
    const { body } = await getJson("/v1/me", me.accessToken);
    expect(body.user.email).toBe(`${me.user.login}@example.com`);
    expect(body.orgs).toEqual([{ id: me.user.id, name: me.user.login, kind: "personal", plan: "free", role: "owner" }]);
  });

  it("keeps the email empty when GitHub has no primary verified one", async () => {
    const u = newGitHubUser();
    u.emails = [{ email: "x@example.com", primary: true, verified: false }];
    const t = await signIn(gh, u);
    const { body } = await getJson("/v1/me", t.accessToken);
    expect(body.user.email).toBeNull();
  });
});

describe("organizations", () => {
  it("creates, renames, lists and deletes a team org", async () => {
    const org = await newOrg();
    expect(org).toMatchObject({ name: "Acme", kind: "team", plan: "free", role: "owner" });
    const renamed = await send("PATCH", `/v1/orgs/${org.id}`, me.accessToken, { name: "Acme Inc" });
    expect(renamed.status).toBe(200);
    expect((await renamed.json<any>()).name).toBe("Acme Inc");
    const { body: m } = await getJson("/v1/me", me.accessToken);
    expect(m.orgs.map((o: any) => o.name)).toEqual([me.user.login, "Acme Inc"]);
    const { body: members } = await getJson(`/v1/orgs/${org.id}/members`, me.accessToken);
    expect(members.members).toEqual([
      expect.objectContaining({ userId: me.user.id, login: me.user.login, role: "owner", joinedAt: expect.any(Number) }),
    ]);
    expect((await send("DELETE", `/v1/orgs/${org.id}`, me.accessToken)).status).toBe(200);
    expect((await getJson(`/v1/orgs/${org.id}/members`, me.accessToken)).status).toBe(404);
  });

  it("validates names and hides other people's orgs", async () => {
    expect((await postJson("/v1/orgs", { name: "  " }, me.accessToken)).status).toBe(400);
    expect((await postJson("/v1/orgs", { name: "x".repeat(81) }, me.accessToken)).status).toBe(400);
    const org = await newOrg();
    const stranger = await signIn(gh);
    expect((await getJson(`/v1/orgs/${org.id}/members`, stranger.accessToken)).status).toBe(404);
    expect((await send("PATCH", `/v1/orgs/${org.id}`, stranger.accessToken, { name: "Mine" })).status).toBe(404);
    expect((await api(`/v1/orgs/${org.id}/members`)).status).toBe(401);
  });

  it("protects the personal org", async () => {
    const personal = me.user.id;
    const del = await send("DELETE", `/v1/orgs/${personal}`, me.accessToken);
    expect(del.status).toBe(409);
    expect(await code(del)).toBe("PERSONAL_ORG");
    const inv = await postJson(`/v1/orgs/${personal}/invites`, { role: "member" }, me.accessToken);
    expect(inv.status).toBe(409);
    const leave = await send("DELETE", `/v1/orgs/${personal}/members/${me.user.id}`, me.accessToken);
    expect(leave.status).toBe(409);
  });
});

describe("invites and roles", () => {
  it("joins with an invite once; the token is stored only as a hash", async () => {
    const org = await newOrg();
    const inv = await invite(org.id, "admin");
    expect(inv.url).toBe(`https://api.multiplex.build/i/${inv.token}`);
    expect(inv.expiresAt - Date.now()).toBeGreaterThan(6.9 * 24 * 3600 * 1000);
    const stored = await env.DB.prepare("SELECT token_hash FROM org_invites WHERE org_id = ?").bind(org.id).all<any>();
    expect(stored.results).toEqual([{ token_hash: await sha256Hex(inv.token) }]);

    const bob = await signIn(gh);
    const joined = await postJson(`/v1/invites/${inv.token}/accept`, {}, bob.accessToken);
    expect(joined.status).toBe(200);
    expect(await joined.json()).toEqual({ id: org.id, name: "Acme", kind: "team", plan: "free", role: "admin" });
    // Accepting again as a member is harmless; anyone else is refused.
    expect((await postJson(`/v1/invites/${inv.token}/accept`, {}, bob.accessToken)).status).toBe(200);
    const carol = await signIn(gh);
    const used = await postJson(`/v1/invites/${inv.token}/accept`, {}, carol.accessToken);
    expect(used.status).toBe(409);
    expect(await code(used)).toBe("INVITE_USED");
    expect((await postJson(`/v1/invites/mxi_${"x".repeat(32)}/accept`, {}, carol.accessToken)).status).toBe(404);
  });

  it("keeps the invite unused when joining fails", async () => {
    const org = await newOrg();
    const inv = await invite(org.id);
    const hash = await sha256Hex(inv.token);
    // Make the membership insert fail for this org.
    await env.DB.prepare(
      `CREATE TRIGGER fail_join BEFORE INSERT ON memberships WHEN NEW.org_id = '${org.id}' AND NEW.role = 'member'
         BEGIN SELECT RAISE(ABORT, 'join failed'); END`,
    ).run();
    const bob = await signIn(gh);
    try {
      const res = await postJson(`/v1/invites/${inv.token}/accept`, {}, bob.accessToken);
      expect(res.status).toBe(500);
      const row = await env.DB.prepare("SELECT accepted_at, accepted_by FROM org_invites WHERE token_hash = ?").bind(hash).first<any>();
      expect(row).toEqual({ accepted_at: null, accepted_by: null });
    } finally {
      await env.DB.prepare("DROP TRIGGER fail_join").run();
    }
    // The same link still works.
    const ok = await postJson(`/v1/invites/${inv.token}/accept`, {}, bob.accessToken);
    expect(ok.status).toBe(200);
    expect((await ok.json<any>()).role).toBe("member");
  });

  it("refuses expired invites", async () => {
    const org = await newOrg();
    const inv = await invite(org.id);
    await env.DB.prepare("UPDATE org_invites SET expires_at = ? WHERE token_hash = ?").bind(Date.now() - 1, await sha256Hex(inv.token)).run();
    const bob = await signIn(gh);
    const res = await postJson(`/v1/invites/${inv.token}/accept`, {}, bob.accessToken);
    expect(res.status).toBe(410);
    expect(await code(res)).toBe("INVITE_EXPIRED");
    const page = await api(`/i/${inv.token}`);
    expect(page.status).toBe(410);
  });

  it("serves an invite landing page without scripts", async () => {
    const org = await newOrg(me.accessToken, "<b>Acme</b>");
    const inv = await invite(org.id);
    const page = await api(`/i/${inv.token}`);
    expect(page.status).toBe(200);
    expect(page.headers.get("content-type")).toContain("text/html");
    const html = await page.text();
    expect(html).toContain("&lt;b&gt;Acme&lt;/b&gt;");
    expect(html).not.toContain("<script");
    expect((await api("/i/nope-not-a-token-at-all")).status).toBe(404);
  });

  it("enforces roles and keeps a last owner", async () => {
    const org = await newOrg();
    const bob = await signIn(gh);
    const carol = await signIn(gh);
    await postJson(`/v1/invites/${(await invite(org.id, "admin")).token}/accept`, {}, bob.accessToken);
    await postJson(`/v1/invites/${(await invite(org.id, "member")).token}/accept`, {}, carol.accessToken);

    // Members can't invite, rename or manage.
    expect((await postJson(`/v1/orgs/${org.id}/invites`, { role: "member" }, carol.accessToken)).status).toBe(403);
    expect((await send("PATCH", `/v1/orgs/${org.id}`, carol.accessToken, { name: "X" })).status).toBe(403);
    expect((await send("PATCH", `/v1/orgs/${org.id}/members/${bob.user.id}`, carol.accessToken, { role: "member" })).status).toBe(403);
    // Admins invite and rename, but don't touch owners or make owners.
    expect((await postJson(`/v1/orgs/${org.id}/invites`, { role: "member" }, bob.accessToken)).status).toBe(201);
    expect((await send("PATCH", `/v1/orgs/${org.id}`, bob.accessToken, { name: "Acme 2" })).status).toBe(200);
    expect((await send("PATCH", `/v1/orgs/${org.id}/members/${me.user.id}`, bob.accessToken, { role: "member" })).status).toBe(403);
    expect((await send("PATCH", `/v1/orgs/${org.id}/members/${carol.user.id}`, bob.accessToken, { role: "owner" })).status).toBe(403);
    expect((await send("DELETE", `/v1/orgs/${org.id}`, bob.accessToken)).status).toBe(403);

    // The only owner can't step down or leave.
    const demote = await send("PATCH", `/v1/orgs/${org.id}/members/${me.user.id}`, me.accessToken, { role: "admin" });
    expect(demote.status).toBe(409);
    expect(await code(demote)).toBe("LAST_OWNER");
    const leave = await send("DELETE", `/v1/orgs/${org.id}/members/${me.user.id}`, me.accessToken);
    expect(leave.status).toBe(409);
    expect(await code(leave)).toBe("LAST_OWNER");

    // With a second owner, the first can leave.
    const promoted = await send("PATCH", `/v1/orgs/${org.id}/members/${bob.user.id}`, me.accessToken, { role: "owner" });
    expect(promoted.status).toBe(200);
    expect(await promoted.json()).toMatchObject({ userId: bob.user.id, role: "owner" });
    expect((await send("DELETE", `/v1/orgs/${org.id}/members/${me.user.id}`, me.accessToken)).status).toBe(200);
    expect((await getJson(`/v1/orgs/${org.id}/members`, me.accessToken)).status).toBe(404);

    // Owners remove members; members can leave.
    expect((await send("DELETE", `/v1/orgs/${org.id}/members/${carol.user.id}`, bob.accessToken)).status).toBe(200);
    const { body } = await getJson(`/v1/orgs/${org.id}/members`, bob.accessToken);
    expect(body.members.map((m: any) => m.userId)).toEqual([bob.user.id]);
  });
});

describe("devices and export", () => {
  it("revokes another device but not this one", async () => {
    // Two devices of one user: the same GitHub account signs in twice.
    const ghUser = { id: 777_001, login: "devices" };
    const mac = await signIn(gh, ghUser, "Mac");
    const laptop = await signIn(gh, ghUser, "Laptop");
    const cur = await send("DELETE", `/v1/devices/${mac.deviceId}`, mac.accessToken);
    expect(cur.status).toBe(409);
    expect(await code(cur)).toBe("CURRENT_DEVICE");
    // Someone else's device looks missing.
    expect((await send("DELETE", `/v1/devices/${me.deviceId}`, mac.accessToken)).status).toBe(404);

    expect((await send("DELETE", `/v1/devices/${laptop.deviceId}`, mac.accessToken)).status).toBe(200);
    const after = await api("/v1/me", authed(laptop.accessToken));
    expect(after.status).toBe(401);
    expect((await postJson("/v1/auth/refresh", { refreshToken: laptop.refreshToken })).status).toBe(401);
    const { body } = await getJson("/v1/me", mac.accessToken);
    expect(body.devices.map((d: any) => d.id)).toEqual([mac.deviceId]);
    expect((await send("DELETE", `/v1/devices/${laptop.deviceId}`, mac.accessToken)).status).toBe(404);
  });

  it("exports the account", async () => {
    await postJson("/v1/sync/push", { deviceId: "x", changes: [{ entity: "repo", id: "r1", revision: 1, data: { name: "app" } }] }, me.accessToken);
    await postJson("/v1/shares", { kind: "theme", data: { name: "Dusk" } }, me.accessToken);
    const res = await api("/v1/export", authed(me.accessToken));
    expect(res.status).toBe(200);
    expect(res.headers.get("content-disposition")).toContain("multiplex-export.json");
    const body = await res.json<any>();
    expect(body.user).toMatchObject({ id: me.user.id, login: me.user.login, email: `${me.user.login}@example.com` });
    expect(body.orgs).toEqual([expect.objectContaining({ id: me.user.id, kind: "personal", role: "owner" })]);
    expect(body.devices).toEqual([expect.objectContaining({ id: me.deviceId, name: "Test Mac" })]);
    expect(body.syncEntities).toEqual([
      expect.objectContaining({ entity: "repo", id: "r1", data: { name: "app" }, deviceId: me.deviceId, deleted: false }),
    ]);
    expect(body.shares).toEqual([expect.objectContaining({ kind: "theme", data: { name: "Dusk" } })]);
    expect(JSON.stringify(body)).not.toContain("mxr_");
    expect((await api("/v1/export")).status).toBe(401);
  });
});

describe("share links", () => {
  it("creates, reads publicly, and serves a landing page", async () => {
    const res = await postJson("/v1/shares", { kind: "loadout", data: { name: "Fast <Opus>", model: "opus" } }, me.accessToken);
    expect(res.status).toBe(201);
    const { id, url } = await res.json<any>();
    expect(url).toBe(`https://api.multiplex.build/s/${id}`);
    const get = await api(`/v1/shares/${id}`);
    expect(get.status).toBe(200);
    expect(get.headers.get("access-control-allow-origin")).toBe("*");
    expect(await get.json()).toEqual({ kind: "loadout", data: { name: "Fast <Opus>", model: "opus" }, createdAt: expect.any(Number) });
    const page = await api(`/s/${id}`);
    expect(page.status).toBe(200);
    const html = await page.text();
    expect(html).toContain(`href="multiplex://equip-loadout?share=${id}"`);
    expect(html).toContain("Fast &lt;Opus&gt;");
    const theme = await (await postJson("/v1/shares", { kind: "theme", data: {} }, me.accessToken)).json<any>();
    expect(await (await api(`/s/${theme.id}`)).text()).toContain(`multiplex://use-theme?share=${theme.id}`);
    expect((await api("/v1/shares/doesnotexist1")).status).toBe(404);
    expect((await api("/s/doesnotexist1")).status).toBe(404);
  });

  it("caps share data at 32 KiB and needs auth to create", async () => {
    const ok = await postJson("/v1/shares", { kind: "theme", data: { x: "a".repeat(32 * 1024 - 10) } }, me.accessToken);
    expect(ok.status).toBe(201);
    const big = await postJson("/v1/shares", { kind: "theme", data: { x: "a".repeat(32 * 1024) } }, me.accessToken);
    expect(big.status).toBe(413);
    expect((await postJson("/v1/shares", { kind: "plugin", data: {} }, me.accessToken)).status).toBe(400);
    expect((await postJson("/v1/shares", { kind: "theme", data: {} })).status).toBe(401);
  });
});

describe("sync (M3)", () => {
  it("stamps the pushing device from the token and syncs sections", async () => {
    const ghUser = { id: 777_002, login: "syncer" };
    const mac = await signIn(gh, ghUser, "Mac");
    const laptop = await signIn(gh, ghUser, "Laptop");
    const res = await postJson(
      "/v1/sync/push",
      { deviceId: "whatever-the-body-says", changes: [{ entity: "section", id: "s1", revision: 1, data: { name: "Review" } }] },
      mac.accessToken,
    );
    expect(res.status).toBe(200);
    await postJson(
      "/v1/sync/push",
      { deviceId: "x", changes: [{ entity: "workspace", id: "w1", revision: 2, data: { title: "T", shortId: 3, status: "inReview" } }] },
      laptop.accessToken,
    );
    const pull = await getJson("/v1/sync/pull?after=0", mac.accessToken);
    expect(pull.body.changes).toEqual([
      { entity: "section", id: "s1", revision: 1, data: { name: "Review" }, serverRevision: 1, deviceId: mac.deviceId },
      { entity: "workspace", id: "w1", revision: 2, data: { title: "T", shortId: 3, status: "inReview" }, serverRevision: 2, deviceId: laptop.deviceId },
    ]);
  });
});
