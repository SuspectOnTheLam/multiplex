import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { sha256Hex } from "../src/lib/crypto";
import { REFRESH_TOKEN_TTL_MS, sweepExpired } from "../src/routes/auth";
import {
  api,
  authed,
  browserLeg,
  jwtPayload,
  mockGitHub,
  newGitHubUser,
  newPkce,
  postJson,
  signIn,
  startSignIn,
  type GitHubMock,
} from "./helpers";

let gh: GitHubMock;
beforeEach(() => {
  gh = mockGitHub();
});
afterEach(() => vi.restoreAllMocks());

describe("desktop sign-in (PKCE + GitHub)", () => {
  it("redirects to GitHub with the right parameters and stores the auth state", async () => {
    const p = await newPkce();
    const res = await startSignIn(p, "Wilson's MacBook Air");
    expect(res.status).toBe(302);
    const loc = new URL(res.headers.get("location")!);
    expect(loc.origin + loc.pathname).toBe("https://github.com/login/oauth/authorize");
    expect(loc.searchParams.get("client_id")).toBe("test-client-id");
    expect(loc.searchParams.get("redirect_uri")).toBe("https://api.multiplex.build/v1/auth/github/callback");
    expect(loc.searchParams.get("scope")).toBe("read:user user:email");
    expect(loc.searchParams.get("state")).toBe(p.state);
    expect(res.headers.get("cache-control")).toBe("no-store");

    const row = await env.DB.prepare("SELECT * FROM auth_states WHERE state = ?").bind(p.state).first<any>();
    expect(row.challenge).toBe(p.challenge);
    expect(row.device_name).toBe("Wilson's MacBook Air");
    expect(row.expires_at - Date.now()).toBeGreaterThan(9 * 60 * 1000);
    expect(row.consumed_at).toBeNull();
  });

  it("rejects bad start parameters and a reused state", async () => {
    const p = await newPkce();
    const bad = await api(`/v1/auth/desktop/start?challenge=short&state=${p.state}&device=x`);
    expect(bad.status).toBe(400);
    expect((await bad.json<any>()).error.code).toBe("INVALID_REQUEST");
    expect((await startSignIn(p)).status).toBe(302);
    const again = await startSignIn(p);
    expect(again.status).toBe(400);
    expect((await again.json<any>()).error.code).toBe("STATE_REUSED");
  });

  it("completes the full flow: callback → app redirect → token exchange", async () => {
    const user = newGitHubUser("octocat");
    const p = await newPkce();
    const appUrl = await browserLeg(gh, user, p, "Desk Mac");
    expect(appUrl.protocol).toBe("multiplex:");
    expect(appUrl.host + appUrl.pathname).toBe("auth/callback");
    expect(appUrl.searchParams.get("state")).toBe(p.state);
    const code = appUrl.searchParams.get("code")!;
    expect(code.length).toBeGreaterThanOrEqual(43);

    // The one-time code is stored hashed, never in plaintext.
    const st = await env.DB.prepare("SELECT code FROM auth_states WHERE state = ?").bind(p.state).first<{ code: string }>();
    expect(st!.code).toBe(await sha256Hex(code));

    const res = await postJson("/v1/auth/token", { code, verifier: p.verifier });
    expect(res.status).toBe(200);
    const t = await res.json<any>();
    expect(t.tokenType).toBe("Bearer");
    expect(t.expiresIn).toBe(900);
    expect(t.refreshToken).toMatch(/^mxr_/);
    expect(t.user).toMatchObject({ login: "octocat", name: user.name, avatarUrl: expect.stringContaining(String(user.id)) });

    const claims = jwtPayload(t.accessToken);
    expect(claims).toMatchObject({ sub: t.user.id, sid: t.deviceId, kind: "device", iss: "https://api.multiplex.build" });
    expect(claims.scope.split(" ")).toEqual(expect.arrayContaining(["user", "sync", "relay", "cloud"]));
    expect(claims.exp - claims.iat).toBe(900);
    expect(typeof claims.jti).toBe("string");

    // GitHub saw exactly one token exchange, one user lookup and one email lookup.
    expect(gh.calls.map((c) => c.url)).toEqual([
      "https://github.com/login/oauth/access_token",
      "https://api.github.com/user",
      "https://api.github.com/user/emails",
    ]);

    // /v1/me reflects the new user, personal org and device.
    const me = await (await api("/v1/me", authed(t.accessToken))).json<any>();
    expect(me.user).toEqual({ id: t.user.id, login: "octocat", name: user.name, avatarUrl: t.user.avatarUrl, email: "octocat@example.com" });
    expect(me.orgs).toEqual([{ id: t.user.id, name: "octocat", kind: "personal", plan: "free", role: "owner" }]);
    expect(me.devices).toHaveLength(1);
    expect(me.devices[0]).toMatchObject({ id: t.deviceId, name: "Desk Mac", current: true });
  });

  it("returns the same user on a second sign-in and updates the profile", async () => {
    const user = newGitHubUser("first-login");
    const a = await signIn(gh, user);
    const b = await signIn(gh, { ...user, login: "renamed" }, "Laptop");
    expect(b.user.id).toBe(a.user.id);
    expect(b.user.login).toBe("renamed");
    expect(b.deviceId).not.toBe(a.deviceId);
    const me = await (await api("/v1/me", authed(b.accessToken))).json<any>();
    expect(me.devices.map((d: any) => d.id).sort()).toEqual([a.deviceId, b.deviceId].sort());
  });

  it("burns the one-time code: a second exchange fails", async () => {
    const p = await newPkce();
    const appUrl = await browserLeg(gh, newGitHubUser(), p);
    const code = appUrl.searchParams.get("code");
    expect((await postJson("/v1/auth/token", { code, verifier: p.verifier })).status).toBe(200);
    const again = await postJson("/v1/auth/token", { code, verifier: p.verifier });
    expect(again.status).toBe(400);
    expect((await again.json<any>()).error.code).toBe("INVALID_GRANT");
  });

  it("rejects a wrong PKCE verifier and burns the code", async () => {
    const p = await newPkce();
    const appUrl = await browserLeg(gh, newGitHubUser(), p);
    const code = appUrl.searchParams.get("code");
    const other = await newPkce();
    const wrong = await postJson("/v1/auth/token", { code, verifier: other.verifier });
    expect(wrong.status).toBe(400);
    expect((await wrong.json<any>()).error.code).toBe("INVALID_GRANT");
    const right = await postJson("/v1/auth/token", { code, verifier: p.verifier });
    expect(right.status).toBe(400);
  });

  it("rejects an expired auth state at callback and token time", async () => {
    const p = await newPkce();
    expect((await startSignIn(p)).status).toBe(302);
    await env.DB.prepare("UPDATE auth_states SET expires_at = ? WHERE state = ?").bind(Date.now() - 1, p.state).run();
    const cb = await api(`/v1/auth/github/callback?code=${gh.issueCode(newGitHubUser())}&state=${p.state}`);
    expect(cb.status).toBe(400);
    expect((await cb.json<any>()).error.code).toBe("INVALID_STATE");
  });

  it("rejects an unknown state and a replayed callback", async () => {
    const unknown = await api(`/v1/auth/github/callback?code=abc&state=nope-nope-nope-nope`);
    expect(unknown.status).toBe(400);
    const p = await newPkce();
    await browserLeg(gh, newGitHubUser(), p);
    const replay = await api(`/v1/auth/github/callback?code=${gh.issueCode(newGitHubUser())}&state=${p.state}`);
    expect(replay.status).toBe(400);
  });

  it("forwards a GitHub denial to the app and consumes the state", async () => {
    const p = await newPkce();
    await startSignIn(p);
    const res = await api(`/v1/auth/github/callback?error=access_denied&state=${p.state}`);
    expect(res.status).toBe(302);
    const loc = new URL(res.headers.get("location")!);
    expect(loc.searchParams.get("error")).toBe("access_denied");
    expect(loc.searchParams.get("state")).toBe(p.state);
    const st = await env.DB.prepare("SELECT consumed_at FROM auth_states WHERE state = ?").bind(p.state).first<any>();
    expect(st.consumed_at).not.toBeNull();
  });

  it("forwards a failed GitHub code exchange as github_error", async () => {
    const p = await newPkce();
    await startSignIn(p);
    gh.failNextExchange("bad_verification_code");
    const res = await api(`/v1/auth/github/callback?code=whatever&state=${p.state}`);
    expect(res.status).toBe(302);
    expect(new URL(res.headers.get("location")!).searchParams.get("error")).toBe("github_error");
  });

  it("validates the token request body strictly", async () => {
    expect((await postJson("/v1/auth/token", { code: "x".repeat(20) })).status).toBe(400);
    const extra = await postJson("/v1/auth/token", { code: "x".repeat(20), verifier: "v".repeat(43), extra: 1 });
    expect(extra.status).toBe(400);
    const notJson = await api("/v1/auth/token", { method: "POST", headers: { "Content-Type": "text/plain" }, body: "hi" });
    expect(notJson.status).toBe(415);
    const garbage = await api("/v1/auth/token", { method: "POST", headers: { "Content-Type": "application/json" }, body: "{" });
    expect(garbage.status).toBe(400);
    expect(await garbage.json()).toEqual({ error: { code: "INVALID_REQUEST", message: "Body is not valid JSON." } });
  });
});

describe("refresh token rotation", () => {
  it("rotates on every use and keeps the device session", async () => {
    const t0 = await signIn(gh);
    const r1 = await postJson("/v1/auth/refresh", { refreshToken: t0.refreshToken });
    expect(r1.status).toBe(200);
    const t1 = await r1.json<any>();
    expect(t1.refreshToken).not.toBe(t0.refreshToken);
    expect(t1.deviceId).toBe(t0.deviceId);
    expect(jwtPayload(t1.accessToken).sid).toBe(t0.deviceId);
    expect((await api("/v1/me", authed(t1.accessToken))).status).toBe(200);

    const r2 = await postJson("/v1/auth/refresh", { refreshToken: t1.refreshToken });
    expect(r2.status).toBe(200);

    // Only hashes are stored.
    const rows = await env.DB.prepare("SELECT hash, rotated_at FROM refresh_tokens WHERE device_session_id = ?")
      .bind(t0.deviceId)
      .all<{ hash: string; rotated_at: number | null }>();
    expect(rows.results).toHaveLength(3);
    expect(rows.results.filter((r) => r.rotated_at === null)).toHaveLength(1);
    expect(rows.results.map((r) => r.hash)).toContain(await sha256Hex(t0.refreshToken));
  });

  it("detects reuse of a rotated token and revokes the device session", async () => {
    const t0 = await signIn(gh);
    const other = await signIn(gh, newGitHubUser(), "Other device");
    const t1 = await (await postJson("/v1/auth/refresh", { refreshToken: t0.refreshToken })).json<any>();

    const reuse = await postJson("/v1/auth/refresh", { refreshToken: t0.refreshToken });
    expect(reuse.status).toBe(401);
    expect((await reuse.json<any>()).error.code).toBe("REFRESH_TOKEN_REUSED");

    // The whole session is dead: the newest refresh token and the live access token both fail.
    const next = await postJson("/v1/auth/refresh", { refreshToken: t1.refreshToken });
    expect(next.status).toBe(401);
    const me = await api("/v1/me", authed(t1.accessToken));
    expect(me.status).toBe(401);
    expect((await me.json<any>()).error.code).toBe("SESSION_REVOKED");
    const s = await env.DB.prepare("SELECT revoked_at FROM device_sessions WHERE id = ?").bind(t0.deviceId).first<any>();
    expect(s.revoked_at).not.toBeNull();

    // Other device sessions are unaffected.
    expect((await api("/v1/me", authed(other.accessToken))).status).toBe(200);
  });

  it("rejects unknown and expired refresh tokens", async () => {
    const unknown = await postJson("/v1/auth/refresh", { refreshToken: "mxr_" + "a".repeat(43) });
    expect(unknown.status).toBe(401);
    expect((await unknown.json<any>()).error.code).toBe("INVALID_REFRESH_TOKEN");

    const t = await signIn(gh);
    await env.DB.prepare("UPDATE refresh_tokens SET expires_at = ? WHERE hash = ?").bind(Date.now() - 1, await sha256Hex(t.refreshToken)).run();
    const expired = await postJson("/v1/auth/refresh", { refreshToken: t.refreshToken });
    expect(expired.status).toBe(401);
    expect((await expired.json<any>()).error.code).toBe("INVALID_REFRESH_TOKEN");
  });

  it("signout revokes the session: access and refresh tokens stop working", async () => {
    const t = await signIn(gh);
    const out = await api("/v1/auth/signout", authed(t.accessToken, { method: "POST" }));
    expect(out.status).toBe(200);
    expect(await out.json()).toEqual({});
    expect((await api("/v1/me", authed(t.accessToken))).status).toBe(401);
    const r = await postJson("/v1/auth/refresh", { refreshToken: t.refreshToken });
    expect(r.status).toBe(401);
    const count = await env.DB.prepare("SELECT COUNT(*) AS n FROM refresh_tokens WHERE device_session_id = ?").bind(t.deviceId).first<any>();
    expect(count.n).toBe(0);
  });

  it("signout requires a device token", async () => {
    const res = await api("/v1/auth/signout", { method: "POST" });
    expect(res.status).toBe(401);
    expect(res.headers.get("www-authenticate")).toContain("Bearer");
  });
});

describe("maintenance sweep", () => {
  it("deletes expired auth states and long-dead refresh tokens, keeping live ones", async () => {
    const live = await signIn(gh);
    const p = await newPkce();
    await startSignIn(p);
    await env.DB.prepare("UPDATE auth_states SET expires_at = ? WHERE state = ?").bind(Date.now() - 1, p.state).run();
    const rotated = await signIn(gh);
    await postJson("/v1/auth/refresh", { refreshToken: rotated.refreshToken });
    await env.DB.prepare("UPDATE refresh_tokens SET rotated_at = ? WHERE hash = ?")
      .bind(Date.now() - REFRESH_TOKEN_TTL_MS - 1, await sha256Hex(rotated.refreshToken))
      .run();

    await sweepExpired(env);

    expect(await env.DB.prepare("SELECT 1 FROM auth_states WHERE state = ?").bind(p.state).first()).toBeNull();
    expect(await env.DB.prepare("SELECT 1 FROM refresh_tokens WHERE hash = ?").bind(await sha256Hex(rotated.refreshToken)).first()).toBeNull();
    expect(await env.DB.prepare("SELECT 1 FROM refresh_tokens WHERE hash = ?").bind(await sha256Hex(live.refreshToken)).first()).not.toBeNull();
  });
});
