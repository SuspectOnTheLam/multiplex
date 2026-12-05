/**
 * Feedback (protocols.md §6.9; owner: shell): `POST /v1/feedback` works anonymously and signed
 * in, stores only a salted IP hash, rate-limits per IP hash and caps the body.
 */
import { env } from "cloudflare:workers";
import { createExecutionContext } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { z } from "zod";
import { app } from "../src/index";
import { FEEDBACK_MAX_CHARS, FEEDBACK_PER_HOUR, ipHash } from "../src/routes/feedback";
import { ORIGIN, api, authed, mockGitHub, signIn } from "./helpers";

afterEach(() => vi.restoreAllMocks());

let nextIp = 1;
const freshIp = () => `203.0.113.${nextIp++}`;

function post(body: unknown, opts: { ip?: string; token?: string; raw?: string } = {}): Promise<Response> {
  const headers: Record<string, string> = { "Content-Type": "application/json" };
  if (opts.ip) headers["CF-Connecting-IP"] = opts.ip;
  const init: RequestInit = { method: "POST", headers, body: opts.raw ?? JSON.stringify(body) };
  return api("/v1/feedback", opts.token ? authed(opts.token, init) : init);
}

async function row(id: string) {
  return env.DB.prepare("SELECT * FROM feedback WHERE id = ?").bind(id).first<{
    id: string;
    user_id: string | null;
    kind: string;
    body: string;
    meta: string;
    ip_hash: string | null;
  }>();
}

const errorCode = async (res: Response) => ((await res.json()) as { error: { code: string } }).error.code;

describe("POST /v1/feedback", () => {
  it("accepts anonymous feedback and stores no address, only the salted hash", async () => {
    const ip = freshIp();
    const res = await post(
      { kind: "feedback", body: "The sidebar is great", meta: { app: "1.0", os: "15.2" }, email: "me@example.com" },
      { ip },
    );
    expect(res.status).toBe(201);
    const { id } = await res.json<{ id: string }>();
    const r = await row(id);
    expect(r).toMatchObject({ kind: "feedback", body: "The sidebar is great", user_id: null });
    expect(JSON.parse(r!.meta)).toEqual({ app: "1.0", os: "15.2", email: "me@example.com" });
    expect(r!.ip_hash).toMatch(/^[0-9a-f]{64}$/);
    expect(r!.ip_hash).toBe(await ipHash(env.JWT_PRIVATE_JWK, ip, Date.now()));
    // Nothing in the row contains the address itself.
    expect(JSON.stringify(r)).not.toContain(ip);
  });

  it("records the user when signed in", async () => {
    const gh = mockGitHub();
    const me = await signIn(gh);
    const res = await post({ kind: "prompt", body: "Add a dark theme for terminals" }, { ip: freshIp(), token: me.accessToken });
    expect(res.status).toBe(201);
    const r = await row((await res.json<{ id: string }>()).id);
    expect(r!.user_id).toBe(me.user.id);
    expect(r!.kind).toBe("prompt");
    expect(JSON.parse(r!.meta)).toEqual({});
  });

  it("refuses a bad bearer instead of treating the caller as anonymous", async () => {
    const res = await post({ kind: "feedback", body: "hi" }, { ip: freshIp(), token: "not-a-token" });
    expect(res.status).toBe(401);
  });

  it("validates the body", async () => {
    const ip = freshIp();
    expect((await post({ kind: "feedback", body: "   " }, { ip })).status).toBe(400);
    expect((await post({ kind: "bug", body: "x" }, { ip })).status).toBe(400);
    expect((await post({ kind: "feedback", body: "x", email: "not-an-email" }, { ip })).status).toBe(400);
    expect((await post({ kind: "feedback" }, { ip })).status).toBe(400);
    expect((await post(null, { ip, raw: "{not json" })).status).toBe(400);
    const wrongType = await api("/v1/feedback", { method: "POST", headers: { "Content-Type": "text/plain" }, body: "hi" });
    expect(wrongType.status).toBe(415);
  });

  it("answers 413 above 10,000 characters and accepts exactly 10,000", async () => {
    const ip = freshIp();
    const max = await post({ kind: "feedback", body: "é".repeat(FEEDBACK_MAX_CHARS) }, { ip });
    expect(max.status).toBe(201);
    const over = await post({ kind: "feedback", body: "a".repeat(FEEDBACK_MAX_CHARS + 1) }, { ip });
    expect(over.status).toBe(413);
    expect(await errorCode(over)).toBe("PAYLOAD_TOO_LARGE");
    const hugeMeta = await post({ kind: "feedback", body: "x", meta: { log: Array(20).fill("y".repeat(1000)) } }, { ip });
    expect(hugeMeta.status).toBe(413);
  });

  it(`allows ${FEEDBACK_PER_HOUR} per IP hash per hour, then 429 with Retry-After`, async () => {
    const ip = freshIp();
    for (let i = 0; i < FEEDBACK_PER_HOUR; i++) {
      const ok = await post({ kind: "feedback", body: `note ${i}` }, { ip });
      expect(ok.status, `message ${i}`).toBe(201);
    }
    const limited = await post({ kind: "feedback", body: "one more" }, { ip });
    expect(limited.status).toBe(429);
    expect(await errorCode(limited)).toBe("RATE_LIMITED");
    expect(Number(limited.headers.get("Retry-After"))).toBeGreaterThan(0);
    // Another address is unaffected.
    expect((await post({ kind: "feedback", body: "other network" }, { ip: freshIp() })).status).toBe(201);
    // Messages older than an hour no longer count.
    await env.DB.prepare("UPDATE feedback SET created_at = created_at - ? WHERE ip_hash = ?")
      .bind(2 * 60 * 60 * 1000, await ipHash(env.JWT_PRIVATE_JWK, ip, Date.now()))
      .run();
    expect((await post({ kind: "feedback", body: "later" }, { ip })).status).toBe(201);
  });

  it("answers 503 NOT_CONFIGURED without the signing secret instead of storing a reversible hash", async () => {
    const before = await env.DB.prepare("SELECT COUNT(*) AS n FROM feedback").first<{ n: number }>();
    const req = new Request(`${ORIGIN}/v1/feedback`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "CF-Connecting-IP": freshIp() },
      body: JSON.stringify({ kind: "feedback", body: "hello" }),
    });
    const res = await app.fetch(req, { ...env, JWT_PRIVATE_JWK: undefined } as unknown as typeof env, createExecutionContext());
    expect(res.status).toBe(503);
    expect(await errorCode(res)).toBe("NOT_CONFIGURED");
    const after = await env.DB.prepare("SELECT COUNT(*) AS n FROM feedback").first<{ n: number }>();
    expect(after!.n).toBe(before!.n);
  });

  // The same vectors as multiplexd's `email_matches_the_workers_rule` and the app's
  // FeedbackValidationTests: the daemon and the app refuse exactly what this route refuses.
  it("shares its e-mail rule with the daemon and the app", () => {
    const ok = ["me@example.com", "first.last+tag@sub.example.co", "o'neil@example.com", "a_b-c@x-y.io", "1@2a.io"];
    const bad = [
      "me", "me@", "@x.com", "me@x", "me @x.com", "a@b@c.com", "me@-x.com", '"quoted"@example.com', ".me@example.com",
      "me.@example.com", "me..you@example.com", "me'@example.com", "me@example.c", "me@example.123", "me!@example.com",
      "me@exa_mple.com", "jörg@example.com", "me@exämple.com", "me@.example.com", "me@example..com", "me@example.com.",
    ];
    for (const e of ok) expect(z.email().safeParse(e).success, e).toBe(true);
    for (const e of bad) expect(z.email().safeParse(e).success, e).toBe(false);
  });

  it("hashes the same address differently on different days", async () => {
    const day = 24 * 60 * 60 * 1000;
    const a = await ipHash("secret", "198.51.100.7", 10 * day + 5);
    const b = await ipHash("secret", "198.51.100.7", 10 * day + 999);
    const c = await ipHash("secret", "198.51.100.7", 11 * day + 5);
    expect(a).toBe(b);
    expect(a).not.toBe(c);
    expect(await ipHash("other", "198.51.100.7", 10 * day + 5)).not.toBe(a);
  });
});
