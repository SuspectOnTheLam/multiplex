/**
 * Published HTML artifacts (protocols.md §6.9; owner: cloud): upload to R2 with sha256,
 * versions (≤ 50 kept), size limit, visibility rules for owner / org member / stranger /
 * anonymous, the sandboxed public pages and comments with resolve.
 */
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ARTIFACT_CSP, MAX_ARTIFACT_BYTES } from "../src/routes/artifacts";
import type { TokenResponse } from "../src/routes/auth";
import { api, authed, teamOrg, twoUsers, type TestOrg } from "./helpers";

afterEach(() => vi.restoreAllMocks());

function req(method: string, path: string, token?: string, body?: unknown): Promise<Response> {
  const init: RequestInit = { method };
  if (body !== undefined) {
    init.headers = { "Content-Type": "application/json" };
    init.body = JSON.stringify(body);
  }
  return api(path, token ? authed(token, init) : init);
}

const errCode = async (res: Response) => ((await res.json()) as any).error?.code;

interface World {
  owner: TokenResponse;
  member: TokenResponse;
  stranger: TokenResponse;
  org: TestOrg;
}

async function world(): Promise<World> {
  const { a: owner, b: member, gh } = await twoUsers();
  const stranger = (await twoUsers(gh)).a;
  const org = await teamOrg(owner, [member]);
  return { owner, member, stranger, org };
}

async function publish(w: World, visibility: "private" | "org" | "public", html = "<h1>v1</h1>", title = "Report"): Promise<any> {
  const res = await req("POST", "/v1/artifacts", w.owner.accessToken, { orgId: w.org.id, title, visibility, html });
  expect(res.status).toBe(201);
  return res.json();
}

async function sha256(s: string): Promise<string> {
  const d = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s));
  return Array.from(new Uint8Array(d), (b) => b.toString(16).padStart(2, "0")).join("");
}

describe("publishing", () => {
  it("uploads version 1 to R2 with its sha256 and answers a PublishedArtifact", async () => {
    const w = await world();
    const a = await publish(w, "private", "<h1>Hello</h1>");
    expect(a).toMatchObject({
      orgId: w.org.id,
      ownerId: w.owner.user.id,
      ownerLogin: w.owner.user.login,
      title: "Report",
      visibility: "private",
      version: 1,
      comments: 0,
      url: `https://api.multiplex.build/a/${a.id}`,
    });
    expect(await (await env.BLOBS.get(`artifacts/${a.id}/1.html`))!.text()).toBe("<h1>Hello</h1>");
    const row = await env.DB.prepare("SELECT sha256, size FROM artifact_versions WHERE artifact_id = ?").bind(a.id).first<any>();
    expect(row.sha256).toBe(await sha256("<h1>Hello</h1>"));
    expect(row.size).toBe(14);
  });

  it("adds versions, lists them newest first and serves any version", async () => {
    const w = await world();
    const a = await publish(w, "org");
    const v2 = await req("POST", `/v1/artifacts/${a.id}/versions`, w.owner.accessToken, { html: "<h1>v2</h1>" });
    expect(v2.status).toBe(200);
    expect(((await v2.json()) as any).version).toBe(2);
    const versions: any = await (await req("GET", `/v1/artifacts/${a.id}/versions`, w.member.accessToken)).json();
    expect(versions.versions.map((v: any) => v.version)).toEqual([2, 1]);
    expect(versions.versions[0].createdBy).toBe(w.owner.user.login);
    const latest: any = await (await req("GET", `/v1/artifacts/${a.id}/content`, w.member.accessToken)).json();
    expect(latest).toMatchObject({ html: "<h1>v2</h1>", version: 2 });
    const first: any = await (await req("GET", `/v1/artifacts/${a.id}/content?version=1`, w.member.accessToken)).json();
    expect(first).toMatchObject({ html: "<h1>v1</h1>", version: 1 });
    expect((await req("GET", `/v1/artifacts/${a.id}/content?version=9`, w.member.accessToken)).status).toBe(404);
    // Only the owner adds versions.
    const denied = await req("POST", `/v1/artifacts/${a.id}/versions`, w.member.accessToken, { html: "x" });
    expect(denied.status).toBe(403);
    expect(await errCode(denied)).toBe("NOT_OWNER");
    expect((await req("POST", `/v1/artifacts/${a.id}/versions`, w.stranger.accessToken, { html: "x" })).status).toBe(404);
  });

  it("concurrent uploads get distinct versions and never overwrite each other's bytes", async () => {
    const w = await world();
    const a = await publish(w, "private", "<p>v1</p>");
    const bodies = ["<p>A</p>", "<p>B</p>", "<p>C</p>", "<p>D</p>"];
    const results = await Promise.all(bodies.map((html) => req("POST", `/v1/artifacts/${a.id}/versions`, w.owner.accessToken, { html })));
    const ok = results.filter((r) => r.status === 200);
    // A lost race is retried in the Worker; nothing may fail with a 500.
    expect(results.every((r) => r.status === 200 || r.status === 409)).toBe(true);
    expect(ok.length).toBeGreaterThan(0);
    const versions: any = await (await req("GET", `/v1/artifacts/${a.id}/versions`, w.owner.accessToken)).json();
    const numbers = versions.versions.map((v: any) => v.version);
    expect(new Set(numbers).size).toBe(numbers.length);
    expect(numbers).toHaveLength(ok.length + 1);
    // Every version's bytes match its recorded sha256, and each body is stored once.
    const seen: string[] = [];
    for (const v of versions.versions) {
      const html = await (await env.BLOBS.get(`artifacts/${a.id}/${v.version}.html`))!.text();
      expect(await sha256(html)).toBe(v.sha256);
      seen.push(html);
    }
    expect(new Set(seen).size).toBe(seen.length);
    const current: any = await (await req("GET", `/v1/artifacts/${a.id}`, w.owner.accessToken)).json();
    expect(current.version).toBe(Math.max(...numbers));
  });

  it("keeps the newest 50 versions", async () => {
    const w = await world();
    const a = await publish(w, "private", "<p>1</p>");
    for (let i = 2; i <= 52; i++) {
      const r = await req("POST", `/v1/artifacts/${a.id}/versions`, w.owner.accessToken, { html: `<p>${i}</p>` });
      expect(r.status).toBe(200);
    }
    const versions: any = await (await req("GET", `/v1/artifacts/${a.id}/versions`, w.owner.accessToken)).json();
    expect(versions.versions).toHaveLength(50);
    expect(versions.versions[0].version).toBe(52);
    expect(versions.versions.at(-1).version).toBe(3);
    expect(await env.BLOBS.get(`artifacts/${a.id}/1.html`)).toBeNull();
    expect(await env.BLOBS.get(`artifacts/${a.id}/2.html`)).toBeNull();
    expect(await env.BLOBS.get(`artifacts/${a.id}/3.html`)).not.toBeNull();
  });

  it("refuses more than 2 MiB (413), org visibility in a personal org, non-members", async () => {
    const w = await world();
    const big = await req("POST", "/v1/artifacts", w.owner.accessToken, { orgId: w.org.id, title: "Big", visibility: "private", html: "x".repeat(MAX_ARTIFACT_BYTES + 1) });
    expect(big.status).toBe(413);
    const exact = await req("POST", "/v1/artifacts", w.owner.accessToken, { orgId: w.org.id, title: "Max", visibility: "private", html: "x".repeat(MAX_ARTIFACT_BYTES) });
    expect(exact.status).toBe(201);
    const personal = await req("POST", "/v1/artifacts", w.owner.accessToken, { orgId: w.owner.user.id, title: "P", visibility: "org", html: "x" });
    expect(personal.status).toBe(409);
    expect(await errCode(personal)).toBe("PERSONAL_ORG");
    expect((await req("POST", "/v1/artifacts", w.owner.accessToken, { orgId: w.owner.user.id, title: "P", visibility: "public", html: "x" })).status).toBe(201);
    const stranger = await req("POST", "/v1/artifacts", w.stranger.accessToken, { orgId: w.org.id, title: "S", visibility: "private", html: "x" });
    expect(stranger.status).toBe(404);
    expect((await req("POST", "/v1/artifacts", w.owner.accessToken, { orgId: w.org.id, title: "", visibility: "private", html: "x" })).status).toBe(400);
  });
});

describe("visibility", () => {
  it("private: owner only; org: org members; public: anyone reads the content", async () => {
    const w = await world();
    const priv = await publish(w, "private");
    const org = await publish(w, "org");
    const pub = await publish(w, "public");
    const can = async (id: string, token?: string) => (await req("GET", `/v1/artifacts/${id}/content`, token)).status;
    expect(await can(priv.id, w.owner.accessToken)).toBe(200);
    expect(await can(priv.id, w.member.accessToken)).toBe(404);
    expect(await can(priv.id, w.stranger.accessToken)).toBe(404);
    expect(await can(priv.id)).toBe(404);
    expect(await can(org.id, w.member.accessToken)).toBe(200);
    expect(await can(org.id, w.stranger.accessToken)).toBe(404);
    expect(await can(org.id)).toBe(404);
    expect(await can(pub.id, w.stranger.accessToken)).toBe(200);
    expect(await can(pub.id)).toBe(200);
    // Metadata needs a signed-in viewer.
    expect((await req("GET", `/v1/artifacts/${pub.id}`, w.stranger.accessToken)).status).toBe(200);
    expect((await req("GET", `/v1/artifacts/${org.id}`, w.member.accessToken)).status).toBe(200);
    expect((await req("GET", `/v1/artifacts/${priv.id}`, w.member.accessToken)).status).toBe(404);
    expect((await req("GET", `/v1/artifacts/not-a-uuid`, w.owner.accessToken)).status).toBe(404);
  });

  it("lists mine and the org's", async () => {
    const w = await world();
    const priv = await publish(w, "private", "<p/>", "Private");
    const org = await publish(w, "org", "<p/>", "Org");
    const pub = await publish(w, "public", "<p/>", "Public");
    const mine: any = await (await req("GET", "/v1/artifacts?scope=mine", w.owner.accessToken)).json();
    expect(mine.artifacts.map((a: any) => a.id).sort()).toEqual([priv.id, org.id, pub.id].sort());
    const memberMine: any = await (await req("GET", "/v1/artifacts", w.member.accessToken)).json();
    expect(memberMine.artifacts).toEqual([]);
    const orgList: any = await (await req("GET", `/v1/artifacts?scope=org&orgId=${w.org.id}`, w.member.accessToken)).json();
    expect(orgList.artifacts.map((a: any) => a.title).sort()).toEqual(["Org", "Public"]);
    expect((await req("GET", `/v1/artifacts?scope=org&orgId=${w.org.id}`, w.stranger.accessToken)).status).toBe(404);
    expect((await req("GET", "/v1/artifacts?scope=org", w.member.accessToken)).status).toBe(400);
    expect((await req("GET", "/v1/artifacts?scope=all", w.member.accessToken)).status).toBe(400);
  });

  it("only the owner changes visibility, renames or unpublishes", async () => {
    const w = await world();
    const a = await publish(w, "org");
    const denied = await req("PATCH", `/v1/artifacts/${a.id}`, w.member.accessToken, { visibility: "public" });
    expect(denied.status).toBe(403);
    expect(await errCode(denied)).toBe("NOT_OWNER");
    const ok = await req("PATCH", `/v1/artifacts/${a.id}`, w.owner.accessToken, { visibility: "public", title: "Renamed" });
    expect(ok.status).toBe(200);
    expect(await ok.json()).toMatchObject({ visibility: "public", title: "Renamed" });
    expect((await req("GET", `/v1/artifacts/${a.id}/content`)).status).toBe(200);
    expect((await req("PATCH", `/v1/artifacts/${a.id}`, w.owner.accessToken, { visibility: "secret" })).status).toBe(400);

    expect((await req("DELETE", `/v1/artifacts/${a.id}`, w.member.accessToken)).status).toBe(403);
    expect((await req("DELETE", `/v1/artifacts/${a.id}`, w.owner.accessToken)).status).toBe(200);
    expect(await env.BLOBS.get(`artifacts/${a.id}/1.html`)).toBeNull();
    expect((await req("GET", `/v1/artifacts/${a.id}`, w.owner.accessToken)).status).toBe(404);
    expect((await api(`/a/${a.id}`)).status).toBe(404);
  });
});

describe("leaving the org", () => {
  /** `member` publishes one artifact of each visibility to the org; the org owner comments on the org one. */
  async function memberPublishes(w: World) {
    const pub = async (visibility: string, title: string) => {
      const res = await req("POST", "/v1/artifacts", w.member.accessToken, { orgId: w.org.id, title, visibility, html: `<p>${title}</p>` });
      expect(res.status).toBe(201);
      return res.json<any>();
    };
    const priv = await pub("private", "Private");
    const org = await pub("org", "Org");
    const open = await pub("public", "Public");
    expect((await req("POST", `/v1/artifacts/${org.id}/comments`, w.owner.accessToken, { version: 1, body: "internal note" })).status).toBe(201);
    return { priv, org, open, all: [priv, org, open] };
  }

  async function expectGone(w: World, ids: string[]) {
    for (const id of ids) {
      for (const t of [w.member.accessToken, w.owner.accessToken, undefined]) {
        expect((await req("GET", `/v1/artifacts/${id}/content`, t)).status).toBe(404);
        expect((await req("GET", `/v1/artifacts/${id}/comments`, t)).status).toBe(404);
      }
      expect((await req("POST", `/v1/artifacts/${id}/versions`, w.member.accessToken, { html: "<p>v2</p>" })).status).toBe(404);
      expect((await req("PATCH", `/v1/artifacts/${id}`, w.member.accessToken, { visibility: "public" })).status).toBe(404);
      expect((await api(`/a/${id}`)).status).toBe(404);
      expect(await env.BLOBS.get(`artifacts/${id}/1.html`)).toBeNull();
    }
    const mine: any = await (await req("GET", "/v1/artifacts?scope=mine", w.member.accessToken)).json();
    expect(mine.artifacts.filter((a: any) => ids.includes(a.id))).toEqual([]);
    const orgList: any = await (await req("GET", `/v1/artifacts?scope=org&orgId=${w.org.id}`, w.owner.accessToken)).json();
    expect(orgList.artifacts.filter((a: any) => ids.includes(a.id))).toEqual([]);
  }

  it("a removed member's artifacts in the org are unpublished; the owner keeps theirs", async () => {
    const w = await world();
    const kept = await publish(w, "org");
    const m = await memberPublishes(w);
    const removed = await req("DELETE", `/v1/orgs/${w.org.id}/members/${w.member.user.id}`, w.owner.accessToken);
    expect(removed.status).toBe(200);
    await expectGone(w, m.all.map((a) => a.id));
    const comments = await env.DB.prepare("SELECT COUNT(*) AS n FROM artifact_comments WHERE artifact_id = ?").bind(m.org.id).first<{ n: number }>();
    expect(comments?.n).toBe(0);
    expect((await req("GET", `/v1/artifacts/${kept.id}/content`, w.owner.accessToken)).status).toBe(200);
  });

  it("leaving unpublishes your artifacts there", async () => {
    const w = await world();
    const m = await memberPublishes(w);
    expect((await req("DELETE", `/v1/orgs/${w.org.id}/members/${w.member.user.id}`, w.member.accessToken)).status).toBe(200);
    await expectGone(w, m.all.map((a) => a.id));
  });

  it("ownership needs membership even before the cleanup runs", async () => {
    const w = await world();
    const m = await memberPublishes(w);
    // The membership row disappears without the route's cleanup (e.g. a failed request after the delete).
    await env.DB.prepare("DELETE FROM memberships WHERE org_id = ? AND user_id = ?").bind(w.org.id, w.member.user.id).run();
    for (const a of m.all) {
      expect((await req("POST", `/v1/artifacts/${a.id}/versions`, w.member.accessToken, { html: "<p>v2</p>" })).status).toBe(404);
      expect((await req("PATCH", `/v1/artifacts/${a.id}`, w.member.accessToken, { visibility: "public" })).status).toBe(404);
      expect((await req("DELETE", `/v1/artifacts/${a.id}`, w.member.accessToken)).status).toBe(404);
      expect((await req("GET", `/v1/artifacts/${a.id}/comments`, w.member.accessToken)).status).toBe(404);
      expect((await req("GET", `/v1/artifacts/${a.id}`, w.owner.accessToken)).status).toBe(404);
      expect((await api(`/a/${a.id}`)).status).toBe(404);
    }
    const orgList: any = await (await req("GET", `/v1/artifacts?scope=org&orgId=${w.org.id}`, w.owner.accessToken)).json();
    expect(orgList.artifacts).toEqual([]);
  });

  it("deleting the org unpublishes all of its artifacts", async () => {
    const w = await world();
    const mine = await publish(w, "public");
    const m = await memberPublishes(w);
    expect((await req("DELETE", `/v1/orgs/${w.org.id}`, w.owner.accessToken)).status).toBe(200);
    for (const a of [mine, ...m.all]) {
      expect((await api(`/a/${a.id}`)).status).toBe(404);
      expect(await env.BLOBS.get(`artifacts/${a.id}/1.html`)).toBeNull();
    }
    const rows = await env.DB.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE org_id = ?").bind(w.org.id).first<{ n: number }>();
    expect(rows?.n).toBe(0);
  });
});

describe("public pages", () => {
  it("serve public HTML with the sandbox CSP, nosniff and a short private cache", async () => {
    const w = await world();
    const a = await publish(w, "public", "<script>document.title='x'</script><h1>Hi</h1>");
    await req("POST", `/v1/artifacts/${a.id}/versions`, w.owner.accessToken, { html: "<h1>Two</h1>" });
    const page = await api(`/a/${a.id}`);
    expect(page.status).toBe(200);
    expect(page.headers.get("content-type")).toBe("text/html; charset=utf-8");
    expect(page.headers.get("content-security-policy")).toBe(ARTIFACT_CSP);
    expect(page.headers.get("content-security-policy")).toContain("sandbox allow-scripts");
    expect(page.headers.get("x-content-type-options")).toBe("nosniff");
    expect(page.headers.get("cache-control")).toBe("private, max-age=60");
    expect(page.headers.get("set-cookie")).toBeNull();
    expect(await page.text()).toBe("<h1>Two</h1>");
    const v1 = await api(`/a/${a.id}/v/1`);
    expect(v1.status).toBe(200);
    expect(v1.headers.get("content-security-policy")).toBe(ARTIFACT_CSP);
    expect(await v1.text()).toContain("<h1>Hi</h1>");
    expect((await api(`/a/${a.id}/v/7`)).status).toBe(404);
    expect((await api(`/a/${a.id}/v/zero`)).status).toBe(404);
  });

  it("private and org artifacts are 404 on the public pages", async () => {
    const w = await world();
    for (const v of ["private", "org"] as const) {
      const a = await publish(w, v);
      expect((await api(`/a/${a.id}`)).status, v).toBe(404);
      expect((await api(`/a/${a.id}/v/1`)).status, v).toBe(404);
    }
  });
});

describe("comments", () => {
  it("viewers comment per version; the owner or author resolves", async () => {
    const w = await world();
    const a = await publish(w, "org");
    const c1 = await req("POST", `/v1/artifacts/${a.id}/comments`, w.member.accessToken, { version: 1, body: "Typo in the header", anchor: { selector: "h1", x: 10, y: 4 } });
    expect(c1.status).toBe(201);
    const comment: any = await c1.json();
    expect(comment).toMatchObject({ artifactId: a.id, version: 1, userId: w.member.user.id, login: w.member.user.login, body: "Typo in the header", anchor: { selector: "h1", x: 10, y: 4 } });
    expect(comment.resolvedAt).toBeUndefined();
    expect((await req("POST", `/v1/artifacts/${a.id}/comments`, w.stranger.accessToken, { version: 1, body: "hi" })).status).toBe(404);
    expect((await req("POST", `/v1/artifacts/${a.id}/comments`, w.member.accessToken, { version: 3, body: "hi" })).status).toBe(404);
    expect((await req("POST", `/v1/artifacts/${a.id}/comments`, w.member.accessToken, { version: 1, body: " " })).status).toBe(400);

    const meta: any = await (await req("GET", `/v1/artifacts/${a.id}`, w.owner.accessToken)).json();
    expect(meta.comments).toBe(1);

    const list: any = await (await req("GET", `/v1/artifacts/${a.id}/comments?version=1`, w.owner.accessToken)).json();
    expect(list.comments.map((c: any) => c.id)).toEqual([comment.id]);
    expect(((await (await req("GET", `/v1/artifacts/${a.id}/comments?version=2`, w.owner.accessToken)).json()) as any).comments).toEqual([]);
    expect((await req("GET", `/v1/artifacts/${a.id}/comments`)).status).toBe(404);

    // A third member who neither owns nor wrote it may not resolve.
    const { a: third } = await twoUsers();
    const resolved = await req("PATCH", `/v1/artifacts/${a.id}/comments/${comment.id}`, w.owner.accessToken, { resolved: true });
    expect(resolved.status).toBe(200);
    expect(((await resolved.json()) as any).resolvedAt).toBeGreaterThan(0);
    expect(((await (await req("GET", `/v1/artifacts/${a.id}`, w.owner.accessToken)).json()) as any).comments).toBe(0);
    const reopened = await req("PATCH", `/v1/artifacts/${a.id}/comments/${comment.id}`, w.member.accessToken, { resolved: false });
    expect(((await reopened.json()) as any).resolvedAt).toBeUndefined();
    expect((await req("PATCH", `/v1/artifacts/${a.id}/comments/${comment.id}`, third.accessToken, { resolved: true })).status).toBe(404);
    expect((await req("PATCH", `/v1/artifacts/${a.id}/comments/00000000-0000-7000-8000-000000000000`, w.owner.accessToken, { resolved: true })).status).toBe(404);
  });

  it("public artifacts: anyone reads comments, any signed-in user comments", async () => {
    const w = await world();
    const a = await publish(w, "public");
    const c = await req("POST", `/v1/artifacts/${a.id}/comments`, w.stranger.accessToken, { version: 1, body: "Nice" });
    expect(c.status).toBe(201);
    const comment: any = await c.json();
    const anon: any = await (await req("GET", `/v1/artifacts/${a.id}/comments`)).json();
    expect(anon.comments).toHaveLength(1);
    expect((await req("POST", `/v1/artifacts/${a.id}/comments`, undefined, { version: 1, body: "anon" })).status).toBe(401);
    // A non-member author may not resolve someone else's, but may resolve their own; a member who
    // neither owns nor wrote it may not.
    const memberTry = await req("PATCH", `/v1/artifacts/${a.id}/comments/${comment.id}`, w.member.accessToken, { resolved: true });
    expect(memberTry.status).toBe(403);
    expect((await req("PATCH", `/v1/artifacts/${a.id}/comments/${comment.id}`, w.stranger.accessToken, { resolved: true })).status).toBe(200);
  });
});
