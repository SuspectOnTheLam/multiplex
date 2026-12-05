/**
 * M4 foundation (m4-plan §5 F5): every M4 route is registered with its access policy and answers
 * 501 NOT_IMPLEMENTED until its owner builds it; `optionalDevice` routes accept anonymous callers
 * but refuse a bad token; OrgHub fans `team` events out to every member's uplink; the D1
 * migration 0003 is applied; `twoUsers()` and `teamOrg()` work.
 */
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ROUTES } from "../src/routes";
import type { TokenResponse } from "../src/routes/auth";
import { api, authed, ofType, openSocket, teamOrg, twoUsers, type TestSocket } from "./helpers";

afterEach(() => vi.restoreAllMocks());

/** Every M4 route of protocols.md §6.9 ("METHOD path"), and its access kind. */
const M4_ROUTES: Record<string, "device" | "public" | "optionalDevice"> = {
  "POST /v1/orgs/:id/presence": "device",
  "GET /v1/orgs/:id/presence": "device",
  "POST /v1/orgs/:id/pokes": "device",
  "POST /v1/orgs/:id/shared-workspaces": "device",
  "GET /v1/orgs/:id/shared-workspaces": "device",
  "GET /v1/shared-workspaces/:id": "device",
  "PATCH /v1/shared-workspaces/:id": "device",
  "DELETE /v1/shared-workspaces/:id": "device",
  "PUT /v1/shared-workspaces/:id/snapshot": "device",
  "GET /v1/shared-workspaces/:id/snapshot": "device",
  "POST /v1/shared-workspaces/:id/activity": "device",
  "PUT /v1/shared-workspaces/:id/watch": "device",
  "DELETE /v1/shared-workspaces/:id/watch": "device",
  "GET /v1/shared-workspaces/:id/comments": "device",
  "POST /v1/shared-workspaces/:id/comments": "device",
  "GET /v1/notifications": "device",
  "POST /v1/notifications/read": "device",
  "GET /v1/orgs/:id/settings": "device",
  "PATCH /v1/orgs/:id/settings": "device",
  "GET /v1/orgs/:id/mcp-servers": "device",
  "POST /v1/orgs/:id/mcp-servers": "device",
  "PATCH /v1/orgs/:id/mcp-servers/:sid": "device",
  "DELETE /v1/orgs/:id/mcp-servers/:sid": "device",
  "GET /v1/orgs/:id/snippets": "device",
  "POST /v1/orgs/:id/snippets": "device",
  "PATCH /v1/orgs/:id/snippets/:sid": "device",
  "DELETE /v1/orgs/:id/snippets/:sid": "device",
  "GET /v1/orgs/:id/templates": "device",
  "POST /v1/orgs/:id/templates": "device",
  "GET /v1/orgs/:id/templates/:tid": "device",
  "PATCH /v1/orgs/:id/templates/:tid": "device",
  "DELETE /v1/orgs/:id/templates/:tid": "device",
  "POST /v1/artifacts": "device",
  "GET /v1/artifacts": "device",
  "GET /v1/artifacts/:id": "device",
  "PATCH /v1/artifacts/:id": "device",
  "DELETE /v1/artifacts/:id": "device",
  "POST /v1/artifacts/:id/versions": "device",
  "GET /v1/artifacts/:id/versions": "device",
  "GET /v1/artifacts/:id/content": "optionalDevice",
  "GET /v1/artifacts/:id/comments": "optionalDevice",
  "POST /v1/artifacts/:id/comments": "device",
  "PATCH /v1/artifacts/:id/comments/:cid": "device",
  "GET /a/:id": "public",
  "GET /a/:id/v/:version": "public",
  "POST /v1/feedback": "optionalDevice",
  "GET /v1/cloud/workspaces": "device",
  "POST /v1/cloud/workspaces/:id/sleep": "device",
  "POST /v1/cloud/workspaces/:id/wake": "device",
  "POST /v1/cloud/workspaces/:id/archive": "device",
  "POST /v1/cloud/workspaces/:id/messages": "device",
  "GET /v1/cloud/sessions/:id/items": "device",
};

// M4 cloudws: routes whose owner has built them answer for real now (their own tests cover them);
// owners add theirs here.
const BUILT = new Set<string>([
  "GET /v1/cloud/workspaces",
  "POST /v1/cloud/workspaces/:id/sleep",
  "POST /v1/cloud/workspaces/:id/wake",
  "POST /v1/cloud/workspaces/:id/archive",
  "POST /v1/cloud/workspaces/:id/messages",
  "GET /v1/cloud/sessions/:id/items",
  // M4 team (cloud/test/team.test.ts covers them)
  "POST /v1/orgs/:id/presence",
  "GET /v1/orgs/:id/presence",
  "POST /v1/orgs/:id/pokes",
  "POST /v1/orgs/:id/shared-workspaces",
  "GET /v1/orgs/:id/shared-workspaces",
  "GET /v1/shared-workspaces/:id",
  "PATCH /v1/shared-workspaces/:id",
  "DELETE /v1/shared-workspaces/:id",
  "PUT /v1/shared-workspaces/:id/snapshot",
  "GET /v1/shared-workspaces/:id/snapshot",
  "POST /v1/shared-workspaces/:id/activity",
  "PUT /v1/shared-workspaces/:id/watch",
  "DELETE /v1/shared-workspaces/:id/watch",
  "GET /v1/shared-workspaces/:id/comments",
  "POST /v1/shared-workspaces/:id/comments",
  "GET /v1/notifications",
  "POST /v1/notifications/read",
  // End M4 team
  // M4 cloud: org admin and published artifacts (cloud/test/{org-admin,artifacts}.test.ts cover them)
  ...Object.keys(M4_ROUTES).filter((k) => /^\S+ \/(v1\/orgs\/:id\/(settings|mcp-servers|snippets|templates)|v1\/artifacts|a\/)/.test(k)),
  // End M4 cloud
  // M4 shell (cloud/test/feedback.test.ts covers it)
  "POST /v1/feedback",
]);

const concrete = (path: string) => path.replace(/:[a-z]+/gi, "x1");

function call(key: string, token?: string): Promise<Response> {
  const [method, path] = key.split(" ") as [string, string];
  const init: RequestInit = { method };
  if (method !== "GET" && method !== "DELETE") {
    init.headers = { "Content-Type": "application/json" };
    init.body = "{}";
  }
  return api(concrete(path), token ? authed(token, init) : init);
}

const code = async (res: Response) => ((await res.json()) as any).error?.code;

describe("M4 route table", () => {
  it("declares every route with its access policy", () => {
    for (const [key, kind] of Object.entries(M4_ROUTES)) {
      const r = ROUTES.find((r) => `${r.method} ${r.path}` === key);
      expect(r, key).toBeDefined();
      expect(r!.access.kind, key).toBe(kind);
    }
  });

  it("answers 501 NOT_IMPLEMENTED for a signed-in caller, 401 without a token on device routes", async () => {
    const { a } = await twoUsers();
    for (const [key, kind] of Object.entries(M4_ROUTES)) {
      const anon = await call(key);
      if (kind === "device") {
        expect(anon.status, key).toBe(401);
      } else if (BUILT.has(key)) {
        // M4 cloud: a built public route answers for real (404 for an unknown id).
        expect(anon.status, key).not.toBe(501);
      } else {
        expect(anon.status, key).toBe(501);
        expect(await code(anon), key).toBe("NOT_IMPLEMENTED");
      }
      if (BUILT.has(key)) continue; // M4 cloudws
      const res = await call(key, a.accessToken);
      expect(res.status, key).toBe(501);
      expect(await code(res), key).toBe("NOT_IMPLEMENTED");
    }
  });

  it("refuses a bad bearer on optionalDevice routes", async () => {
    for (const key of Object.keys(M4_ROUTES).filter((k) => M4_ROUTES[k] === "optionalDevice")) {
      const res = await call(key, "not-a-token");
      expect(res.status, key).toBe(401);
    }
  });
});

describe("D1 migration 0003", () => {
  it("creates the M4 tables and cloud workspace columns", async () => {
    const tables = await env.DB.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").all<{ name: string }>();
    const names = new Set(tables.results.map((t) => t.name));
    for (const t of [
      "org_settings",
      "org_snippets",
      "org_mcp_servers",
      "org_templates",
      "shared_workspaces",
      "shared_workspace_users",
      "share_watchers",
      "share_comments",
      "notifications",
      "pokes",
      "artifacts",
      "artifact_versions",
      "artifact_comments",
      "feedback",
    ]) {
      expect(names.has(t), t).toBe(true);
    }
    const cols = await env.DB.prepare("PRAGMA table_info(cloud_workspaces)").all<{ name: string }>();
    const colNames = cols.results.map((c) => c.name);
    expect(colNames).toEqual(expect.arrayContaining(["title", "session_id", "updated_at"]));
  });
});

async function uplink(t: TokenResponse, deviceId: string): Promise<TestSocket> {
  const { res, socket } = await openSocket("/v1/uplink", t.accessToken);
  expect(res.status).toBe(101);
  socket!.send({ type: "hello", protocol: "mx-uplink-v1", token: t.accessToken, deviceId });
  await socket!.next(ofType("welcome"));
  socket!.send({ type: "subscribe", topics: ["team"] });
  expect(await socket!.next(ofType("subscribed"))).toMatchObject({ topics: ["team"] });
  return socket!;
}

describe("OrgHub", () => {
  it("fans a team event out to every member's uplink", async () => {
    const { a, b, gh } = await twoUsers();
    const org = await teamOrg(a, [b]);
    expect(org.kind).toBe("team");
    const members = await api(`/v1/orgs/${org.id}/members`, authed(b.accessToken));
    expect(((await members.json()) as any).members).toHaveLength(2);

    const sa = await uplink(a, "mac-a");
    const sb = await uplink(b, "mac-b");
    const data = { kind: "org.settings", orgId: org.id };
    const hub = env.ORG_HUB.get(env.ORG_HUB.idFromName(org.id));
    expect(await hub.publish(org.id, data)).toBe(2);
    for (const s of [sa, sb]) {
      expect(await s.next(ofType("event"))).toMatchObject({ type: "event", topic: "team", data });
    }
    // Excluding the author reaches only the others; a stranger is never reached.
    const stranger = (await twoUsers(gh)).a;
    const ss = await uplink(stranger, "mac-s");
    expect(await hub.publish(org.id, { type: "shared", orgId: org.id }, a.user.id)).toBe(1);
    expect(await sb.next(ofType("event"))).toMatchObject({ data: { type: "shared", orgId: org.id } });
    await expect(ss.next(ofType("event"), 300)).rejects.toThrow();
    await expect(sa.next(ofType("event"), 300)).rejects.toThrow();
    // Presence stubs answer empty until team builds them.
    expect(await hub.presence(org.id)).toEqual([]);
  });

  it("the uplink accepts the team topic", async () => {
    const { a } = await twoUsers();
    const { socket } = await openSocket("/v1/uplink", a.accessToken);
    socket!.send({ type: "hello", protocol: "mx-uplink-v1", token: a.accessToken, deviceId: "d" });
    await socket!.next(ofType("welcome"));
    socket!.send({ type: "subscribe", topics: ["sync", "relay", "team"] });
    expect(await socket!.next(ofType("subscribed"))).toMatchObject({ topics: ["sync", "relay", "team"] });
  });
});
