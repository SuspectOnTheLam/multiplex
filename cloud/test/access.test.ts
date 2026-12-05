import { env } from "cloudflare:workers";
import { Hono } from "hono";
import { afterEach, describe, expect, it, vi } from "vitest";
import { app } from "../src/index";
import { assertAccessTable, buildApp, validateAccess, type RouteDef } from "../src/app";
import { signAccessToken } from "../src/lib/jwt";
import { MODEL_CATALOG } from "../src/routes/misc";
import { ROUTES } from "../src/routes";
import { api, authed, mockGitHub, postJson, signIn } from "./helpers";

afterEach(() => vi.restoreAllMocks());

const ok = () => new Response("ok");

describe("access table", () => {
  it("declares a valid policy for every registered route", () => {
    expect(() => assertAccessTable(app, ROUTES)).not.toThrow();
    for (const r of ROUTES) expect(validateAccess(r.access), `${r.method} ${r.path}`).toBe(true);
    const registered = new Set(app.routes.filter((r) => r.method !== "ALL").map((r) => `${r.method} ${r.path}`));
    expect(registered).toEqual(new Set(ROUTES.map((r) => `${r.method} ${r.path}`)));
  });

  it("covers the protocol's routes with the intended policies", () => {
    const policy = Object.fromEntries(ROUTES.map((r) => [`${r.method} ${r.path}`, r.access]));
    expect(policy["GET /v1/health"]).toEqual({ kind: "public" });
    expect(policy["GET /.well-known/jwks.json"]).toEqual({ kind: "public" });
    expect(policy["POST /v1/auth/token"]).toEqual({ kind: "public" });
    expect(policy["POST /v1/auth/signout"]).toEqual({ kind: "device", scope: "user" });
    expect(policy["GET /v1/me"]).toEqual({ kind: "device", scope: "user" });
    expect(policy["POST /v1/sync/push"]).toEqual({ kind: "device", scope: "sync" });
    expect(policy["GET /v1/sync/pull"]).toEqual({ kind: "device", scope: "sync" });
    expect(policy["GET /v1/uplink"]).toEqual({ kind: "device", scope: "sync" });
    expect(policy["GET /v1/relay/host"]).toEqual({ kind: "device", scope: "relay" });
    expect(policy["GET /v1/relay/connect"]).toEqual({ kind: "device", scope: "relay" });
    expect(policy["POST /v1/cloud/workspaces"]).toEqual({ kind: "device", scope: "cloud" });
  });

  it("fails startup when a route is registered without a policy", () => {
    const rogue = new Hono();
    rogue.get("/v1/health", ok);
    rogue.get("/v1/secret", ok);
    expect(() =>
      assertAccessTable(rogue, [{ method: "GET", path: "/v1/health", access: { kind: "public" }, handler: ok, summary: "" }]),
    ).toThrow(/GET \/v1\/secret is registered without an access policy/);
  });

  it("fails startup on invalid, duplicate or unregistered policies", () => {
    const bad = [{ method: "GET", path: "/x", access: { kind: "anyone" }, handler: ok, summary: "" }] as unknown as RouteDef[];
    expect(() => buildApp(bad)).toThrow(/no valid access policy/);
    const badScope = [{ method: "GET", path: "/x", access: { kind: "device", scope: "admin" }, handler: ok, summary: "" }] as unknown as RouteDef[];
    expect(() => buildApp(badScope)).toThrow(/no valid access policy/);
    const dup: RouteDef[] = [
      { method: "GET", path: "/x", access: { kind: "public" }, handler: ok, summary: "" },
      { method: "GET", path: "/x", access: { kind: "public" }, handler: ok, summary: "" },
    ];
    expect(() => buildApp(dup)).toThrow(/duplicate route GET \/x/);
    const empty = new Hono();
    expect(() =>
      assertAccessTable(empty, [{ method: "GET", path: "/y", access: { kind: "public" }, handler: ok, summary: "" }]),
    ).toThrow(/declared but not registered/);
  });

  it("enforces token scopes per route", async () => {
    const gh = mockGitHub();
    const t = await signIn(gh);
    const { token } = await signAccessToken(env, { sub: t.user.id, sid: t.deviceId, scopes: ["user"] });
    expect((await api("/v1/me", authed(token))).status).toBe(200);
    const push = await postJson("/v1/sync/push", { deviceId: "d", changes: [] }, token);
    expect(push.status).toBe(403);
    expect((await push.json<any>()).error.code).toBe("INSUFFICIENT_SCOPE");
  });

  it("requires a token on every device route", async () => {
    for (const r of ROUTES.filter((r) => r.access.kind === "device")) {
      const res = await api(r.path.replace(":id", "0190d1f0-0000-7000-8000-000000000000"), { method: r.method });
      expect(res.status, `${r.method} ${r.path}`).toBe(401);
      expect((await res.json<any>()).error.code).toBe("UNAUTHENTICATED");
    }
  });
});

describe("public routes and error shape", () => {
  it("serves health", async () => {
    const res = await api("/v1/health");
    expect(res.status).toBe(200);
    expect(await res.json()).toMatchObject({ ok: true, service: "multiplex-api" });
    expect(res.headers.get("cache-control")).toBe("no-store");
    expect(res.headers.get("x-content-type-options")).toBe("nosniff");
    expect(res.headers.get("access-control-allow-origin")).toBeNull();
  });

  it("serves the model catalog with cache headers and ETag revalidation", async () => {
    const res = await api("/v1/models");
    expect(res.status).toBe(200);
    expect(res.headers.get("cache-control")).toMatch(/public, max-age=\d+/);
    const etag = res.headers.get("etag")!;
    expect(etag).toMatch(/^"[0-9a-f]{32}"$/);
    const body = await res.json<any>();
    expect(body).toEqual(MODEL_CATALOG);
    expect(body.schemaVersion).toBe(1);
    for (const m of body.models) {
      expect(m).toEqual(expect.objectContaining({ id: expect.any(String), label: expect.any(String), contextWindow: expect.any(Number), status: expect.any(String) }));
    }
    const again = await api("/v1/models", { headers: { "If-None-Match": etag } });
    expect(again.status).toBe(304);
  });

  it("returns typed JSON errors for unknown routes", async () => {
    const res = await api("/v1/nope");
    expect(res.status).toBe(404);
    expect(await res.json()).toEqual({ error: { code: "NOT_FOUND", message: "No such route." } });
  });

  it("requires a WebSocket upgrade on socket routes", async () => {
    const gh = mockGitHub();
    const t = await signIn(gh);
    const res = await api("/v1/uplink", authed(t.accessToken));
    expect(res.status).toBe(426);
    expect((await res.json<any>()).error.code).toBe("UPGRADE_REQUIRED");
  });
});
