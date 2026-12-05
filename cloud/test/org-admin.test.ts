/**
 * Org admin routes (protocols.md §6.9; owner: cloud): settings, MCP servers, snippets and
 * templates. Every route is checked with an owner, an admin, a member and a non-member; writes
 * fan `{kind: "org.<what>", orgId}` out to the members' uplinks.
 */
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { TokenResponse } from "../src/routes/auth";
import { api, authed, ofType, openSocket, teamOrg, twoUsers, type TestOrg, type TestSocket } from "./helpers";

afterEach(() => vi.restoreAllMocks());

interface Team {
  owner: TokenResponse;
  admin: TokenResponse;
  member: TokenResponse;
  stranger: TokenResponse;
  org: TestOrg;
}

async function team(): Promise<Team> {
  const { a: owner, b: admin, gh } = await twoUsers();
  const { a: member, b: stranger } = await twoUsers(gh);
  const org = await teamOrg(owner, [admin, member], { roles: ["admin", "member"] });
  return { owner, admin, member, stranger, org };
}

function req(method: string, path: string, token: string, body?: unknown): Promise<Response> {
  const init: RequestInit = { method };
  if (body !== undefined) {
    init.headers = { "Content-Type": "application/json" };
    init.body = JSON.stringify(body);
  }
  return api(path, authed(token, init));
}

const errCode = async (res: Response) => ((await res.json()) as any).error?.code;

async function uplink(t: TokenResponse, deviceId: string): Promise<TestSocket> {
  const { res, socket } = await openSocket("/v1/uplink", t.accessToken);
  expect(res.status).toBe(101);
  socket!.send({ type: "hello", protocol: "mx-uplink-v1", token: t.accessToken, deviceId });
  await socket!.next(ofType("welcome"));
  socket!.send({ type: "subscribe", topics: ["team"] });
  await socket!.next(ofType("subscribed"));
  return socket!;
}

describe("org settings", () => {
  it("members read, admins write, non-members 404, personal 409", async () => {
    const t = await team();
    const path = `/v1/orgs/${t.org.id}/settings`;
    const empty = await req("GET", path, t.member.accessToken);
    expect(empty.status).toBe(200);
    expect(await empty.json()).toEqual({ managed: {}, prompts: {}, updatedAt: 0 });

    const patch = {
      managed: { defaultPermissionMode: "default", maxPermissionMode: "acceptEdits", enterprisePrivacy: true, allowAgentsUsePreviews: false },
      prompts: { general: "Be concise.", createPr: "Use the PR template." },
    };
    for (const who of [t.owner, t.admin]) {
      const res = await req("PATCH", path, who.accessToken, patch);
      expect(res.status).toBe(200);
      const body: any = await res.json();
      expect(body.managed).toEqual(patch.managed);
      expect(body.prompts).toEqual(patch.prompts);
      expect(body.updatedAt).toBeGreaterThan(0);
      expect(body.updatedBy).toBe(who.user.login);
    }
    const denied = await req("PATCH", path, t.member.accessToken, patch);
    expect(denied.status).toBe(403);
    expect(await errCode(denied)).toBe("INSUFFICIENT_ROLE");
    for (const m of ["GET", "PATCH"]) {
      const res = await req(m, path, t.stranger.accessToken, m === "PATCH" ? patch : undefined);
      expect(res.status, m).toBe(404);
      expect(await errCode(res)).toBe("ORG_NOT_FOUND");
    }
    const personal = await req("GET", `/v1/orgs/${t.owner.user.id}/settings`, t.owner.accessToken);
    expect(personal.status).toBe(409);
    expect(await errCode(personal)).toBe("PERSONAL_ORG");
    const personalWrite = await req("PATCH", `/v1/orgs/${t.owner.user.id}/settings`, t.owner.accessToken, patch);
    expect(personalWrite.status).toBe(409);

    // Members read what admins wrote.
    const read: any = await (await req("GET", path, t.member.accessToken)).json();
    expect(read.managed).toEqual(patch.managed);
    expect(read.prompts.general).toBe("Be concise.");
  });

  it("validates managed settings and clears fields with null", async () => {
    const t = await team();
    const path = `/v1/orgs/${t.org.id}/settings`;
    for (const bad of [
      { managed: { maxPermissionMode: "yolo" } },
      { managed: { enterprisePrivacy: false } },
      { managed: { allowAgentsEditWorkspaces: true } },
      { managed: { defaultPermissionMode: "bypassPermissions", maxPermissionMode: "default" } },
      { managed: { unknown: 1 } },
      { prompts: { general: "x".repeat(20_001) } },
      { other: {} },
    ]) {
      const res = await req("PATCH", path, t.owner.accessToken, bad);
      expect(res.status, JSON.stringify(bad).slice(0, 80)).toBe(400);
    }
    await req("PATCH", path, t.owner.accessToken, { managed: { defaultModel: "opus", enterprisePrivacy: true }, prompts: { general: "hi" } });
    // Only managed given: prompts stay.
    const res: any = await (await req("PATCH", path, t.owner.accessToken, { managed: { defaultModel: null, enterprisePrivacy: true } })).json();
    expect(res.managed).toEqual({ enterprisePrivacy: true });
    expect(res.prompts).toEqual({ general: "hi" });
  });

  it("fans org.settings out to every member's uplink", async () => {
    const t = await team();
    const sm = await uplink(t.member, "mac-m");
    const ss = await uplink(t.stranger, "mac-s");
    const res = await req("PATCH", `/v1/orgs/${t.org.id}/settings`, t.admin.accessToken, { prompts: { general: "x" } });
    expect(res.status).toBe(200);
    expect(await sm.next(ofType("event"))).toMatchObject({ topic: "team", data: { kind: "org.settings", orgId: t.org.id } });
    await expect(ss.next(ofType("event"), 300)).rejects.toThrow();
  });
});

describe("org MCP servers", () => {
  it("CRUD with the role matrix, https only, unique names", async () => {
    const t = await team();
    const base = `/v1/orgs/${t.org.id}/mcp-servers`;
    const server = { name: "linear", url: "https://mcp.linear.app/sse", transport: "sse", auth: "oauth" };
    const created = await req("POST", base, t.admin.accessToken, server);
    expect(created.status).toBe(201);
    const s: any = await created.json();
    expect(s).toMatchObject({ ...server, orgId: t.org.id });
    expect(typeof s.id).toBe("string");

    expect((await req("POST", base, t.member.accessToken, { ...server, name: "x" })).status).toBe(403);
    expect((await req("POST", base, t.stranger.accessToken, { ...server, name: "x" })).status).toBe(404);
    const dup = await req("POST", base, t.owner.accessToken, server);
    expect(dup.status).toBe(409);
    expect(await errCode(dup)).toBe("DUPLICATE_NAME");
    // Names are unique whatever their case (agents match them that way).
    const caseDup = await req("POST", base, t.owner.accessToken, { ...server, name: "Linear" });
    expect(caseDup.status).toBe(409);
    expect(await errCode(caseDup)).toBe("DUPLICATE_NAME");
    const other: any = await (await req("POST", base, t.owner.accessToken, { ...server, name: "docs" })).json();
    const renameDup = await req("PATCH", `${base}/${other.id}`, t.owner.accessToken, { name: "LINEAR" });
    expect(renameDup.status).toBe(409);
    expect(await errCode(renameDup)).toBe("DUPLICATE_NAME");
    expect((await req("DELETE", `${base}/${other.id}`, t.owner.accessToken)).status).toBe(200);
    for (const url of ["http://mcp.example.com", "https://user:pw@mcp.example.com", "not a url", "file:///etc/passwd"]) {
      expect((await req("POST", base, t.owner.accessToken, { ...server, name: "bad", url })).status, url).toBe(400);
    }
    expect((await req("POST", base, t.owner.accessToken, { ...server, name: "bad name!" })).status).toBe(400);

    const listed: any = await (await req("GET", base, t.member.accessToken)).json();
    expect(listed.servers.map((x: any) => x.name)).toEqual(["linear"]);
    expect((await req("GET", base, t.stranger.accessToken)).status).toBe(404);

    const patched = await req("PATCH", `${base}/${s.id}`, t.owner.accessToken, { url: "https://mcp.linear.app/mcp", transport: "http" });
    expect(patched.status).toBe(200);
    expect(await patched.json()).toMatchObject({ id: s.id, name: "linear", url: "https://mcp.linear.app/mcp", transport: "http" });
    expect((await req("PATCH", `${base}/${s.id}`, t.member.accessToken, { auth: "none" })).status).toBe(403);
    expect((await req("PATCH", `${base}/nope`, t.owner.accessToken, { auth: "none" })).status).toBe(404);

    expect((await req("DELETE", `${base}/${s.id}`, t.member.accessToken)).status).toBe(403);
    expect((await req("DELETE", `${base}/${s.id}`, t.stranger.accessToken)).status).toBe(404);
    expect((await req("DELETE", `${base}/${s.id}`, t.admin.accessToken)).status).toBe(200);
    expect((await req("DELETE", `${base}/${s.id}`, t.admin.accessToken)).status).toBe(404);
    expect(((await (await req("GET", base, t.member.accessToken)).json()) as any).servers).toEqual([]);
  });

  it("a server of one org is not reachable through another", async () => {
    const t = await team();
    const other = await teamOrg(t.stranger, [], { name: "Other" });
    const s: any = await (
      await req("POST", `/v1/orgs/${t.org.id}/mcp-servers`, t.owner.accessToken, { name: "a", url: "https://a.example", transport: "http", auth: "none" })
    ).json();
    const res = await req("DELETE", `/v1/orgs/${other.id}/mcp-servers/${s.id}`, t.stranger.accessToken);
    expect(res.status).toBe(404);
  });
});

describe("org snippets", () => {
  it("CRUD with the role matrix and unique keywords", async () => {
    const t = await team();
    const base = `/v1/orgs/${t.org.id}/snippets`;
    const created = await req("POST", base, t.owner.accessToken, { name: "Review", keyword: "review", body: "Review this PR." });
    expect(created.status).toBe(201);
    const s: any = await created.json();
    expect(s).toMatchObject({ name: "Review", keyword: "review", body: "Review this PR.", source: "org", orgId: t.org.id });
    expect((await req("POST", base, t.member.accessToken, { name: "x", body: "y" })).status).toBe(403);
    expect((await req("POST", base, t.stranger.accessToken, { name: "x", body: "y" })).status).toBe(404);
    const dup = await req("POST", base, t.admin.accessToken, { name: "Other", keyword: "review", body: "z" });
    expect(dup.status).toBe(409);
    expect(await errCode(dup)).toBe("DUPLICATE_KEYWORD");
    expect((await req("POST", base, t.admin.accessToken, { name: "Other", keyword: "Bad Key", body: "z" })).status).toBe(400);
    expect((await req("POST", base, t.admin.accessToken, { name: "Other", body: "   " })).status).toBe(400);
    // No keyword twice is fine.
    expect((await req("POST", base, t.admin.accessToken, { name: "A", body: "1" })).status).toBe(201);
    expect((await req("POST", base, t.admin.accessToken, { name: "B", body: "2" })).status).toBe(201);

    const list: any = await (await req("GET", base, t.member.accessToken)).json();
    expect(list.snippets.map((x: any) => x.name)).toEqual(["A", "B", "Review"]);

    const p = await req("PATCH", `${base}/${s.id}`, t.admin.accessToken, { keyword: null, body: "Review carefully." });
    expect(p.status).toBe(200);
    const pb: any = await p.json();
    expect(pb.keyword).toBeUndefined();
    expect(pb.body).toBe("Review carefully.");
    expect((await req("PATCH", `${base}/${s.id}`, t.member.accessToken, { name: "x" })).status).toBe(403);
    expect((await req("DELETE", `${base}/${s.id}`, t.member.accessToken)).status).toBe(403);
    expect((await req("DELETE", `${base}/${s.id}`, t.owner.accessToken)).status).toBe(200);
    expect((await req("PATCH", `${base}/${s.id}`, t.owner.accessToken, { name: "x" })).status).toBe(404);
  });
});

describe("org templates", () => {
  it("CRUD with HTML in R2, ≤ 512 KiB, members read the HTML", async () => {
    const t = await team();
    const base = `/v1/orgs/${t.org.id}/templates`;
    const html = "<!doctype html><title>Report</title><h1>{{title}}</h1>";
    const created = await req("POST", base, t.admin.accessToken, { name: "Report", description: "Weekly report", html });
    expect(created.status).toBe(201);
    const tpl: any = await created.json();
    expect(tpl).toMatchObject({ name: "Report", description: "Weekly report", orgId: t.org.id });
    expect(tpl.html).toBeUndefined();
    expect(await (await env.BLOBS.get(`templates/${tpl.id}.html`))!.text()).toBe(html);

    expect((await req("POST", base, t.member.accessToken, { name: "x", html })).status).toBe(403);
    expect((await req("POST", base, t.stranger.accessToken, { name: "x", html })).status).toBe(404);
    const big = await req("POST", base, t.owner.accessToken, { name: "Big", html: "x".repeat(512 * 1024 + 1) });
    expect(big.status).toBe(413);
    expect(await errCode(big)).toBe("PAYLOAD_TOO_LARGE");
    expect((await req("POST", base, t.owner.accessToken, { name: "Ok", html: "x".repeat(512 * 1024) })).status).toBe(201);

    const list: any = await (await req("GET", base, t.member.accessToken)).json();
    expect(list.templates.map((x: any) => x.name)).toEqual(["Ok", "Report"]);
    const one: any = await (await req("GET", `${base}/${tpl.id}`, t.member.accessToken)).json();
    expect(one.html).toBe(html);
    expect((await req("GET", `${base}/${tpl.id}`, t.stranger.accessToken)).status).toBe(404);

    const p = await req("PATCH", `${base}/${tpl.id}`, t.owner.accessToken, { html: "<p>v2</p>", description: null });
    expect(p.status).toBe(200);
    expect(((await p.json()) as any).description).toBeUndefined();
    expect(((await (await req("GET", `${base}/${tpl.id}`, t.member.accessToken)).json()) as any).html).toBe("<p>v2</p>");
    expect((await req("PATCH", `${base}/${tpl.id}`, t.member.accessToken, { name: "x" })).status).toBe(403);

    expect((await req("DELETE", `${base}/${tpl.id}`, t.member.accessToken)).status).toBe(403);
    expect((await req("DELETE", `${base}/${tpl.id}`, t.owner.accessToken)).status).toBe(200);
    expect(await env.BLOBS.get(`templates/${tpl.id}.html`)).toBeNull();
    expect((await req("GET", `${base}/${tpl.id}`, t.member.accessToken)).status).toBe(404);
  });

  it("fans org.templates, org.snippets and org.mcp out", async () => {
    const t = await team();
    const sm = await uplink(t.member, "mac-m2");
    await req("POST", `/v1/orgs/${t.org.id}/templates`, t.owner.accessToken, { name: "T", html: "<p>t</p>" });
    expect(await sm.next(ofType("event"))).toMatchObject({ data: { kind: "org.templates", orgId: t.org.id } });
    await req("POST", `/v1/orgs/${t.org.id}/snippets`, t.owner.accessToken, { name: "S", body: "s" });
    expect(await sm.next(ofType("event"))).toMatchObject({ data: { kind: "org.snippets", orgId: t.org.id } });
    await req("POST", `/v1/orgs/${t.org.id}/mcp-servers`, t.owner.accessToken, { name: "m", url: "https://m.example", transport: "http", auth: "none" });
    expect(await sm.next(ofType("event"))).toMatchObject({ data: { kind: "org.mcp", orgId: t.org.id } });
  });

  it("personal orgs have no org content", async () => {
    const { a } = await twoUsers();
    for (const what of ["mcp-servers", "snippets", "templates"]) {
      const res = await req("GET", `/v1/orgs/${a.user.id}/${what}`, a.accessToken);
      expect(res.status, what).toBe(409);
      expect(await errCode(res)).toBe("PERSONAL_ORG");
    }
  });
});

describe("per-org limits", () => {
  it("concurrent creates can't pass the 200-item cap", async () => {
    const t = await team();
    const now = Date.now();
    const rows = Array.from({ length: 199 }, (_, i) =>
      env.DB.prepare(
        "INSERT INTO org_snippets (id, org_id, name, keyword, body, created_by, created_at, updated_at) VALUES (?, ?, ?, NULL, 'b', ?, ?, ?)",
      ).bind(`seed-${i}`, t.org.id, `Seed ${i}`, t.owner.user.id, now, now),
    );
    await env.DB.batch(rows);
    const base = `/v1/orgs/${t.org.id}/snippets`;
    const results = await Promise.all(
      Array.from({ length: 4 }, (_, i) => req("POST", base, t.admin.accessToken, { name: `Late ${i}`, body: "x" })),
    );
    expect(results.filter((r) => r.status === 201)).toHaveLength(1);
    for (const r of results.filter((r) => r.status !== 201)) {
      expect(r.status).toBe(409);
      expect(await errCode(r)).toBe("LIMIT_REACHED");
    }
    const n = await env.DB.prepare("SELECT COUNT(*) AS n FROM org_snippets WHERE org_id = ?").bind(t.org.id).first<{ n: number }>();
    expect(n?.n).toBe(200);
  });
});
