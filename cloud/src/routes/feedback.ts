/**
 * Feedback (protocols.md §6.9; owner: shell): `POST /v1/feedback {kind, body, meta, email?}`.
 *
 * Public with an optional bearer: a signed-in caller's feedback records the user id, an anonymous
 * one records nothing about the sender but a salted IP hash. The hash is
 * `sha256(ip | day | daily salt)` where the salt is derived from the Worker's signing secret, so
 * it rotates every UTC day and can't be reversed into an address. It exists only to rate-limit:
 * at most 10 messages per IP hash per rolling hour (429 RATE_LIMITED). Bodies over 10,000
 * characters answer 413 PAYLOAD_TOO_LARGE. Without the signing secret (the salt's source) the route
 * answers 503 NOT_CONFIGURED rather than store a reversible hash.
 */
import { z } from "zod";
import { json, optionalAuth, type AppContext } from "../app";
import { ApiError } from "../lib/errors";
import { sha256Hex } from "../lib/crypto";
import { uuidv7 } from "../lib/ids";
import { readJson } from "../lib/validate";

/** Max characters in `body` (the app enforces the same limit). */
export const FEEDBACK_MAX_CHARS = 10_000;
/** Messages per IP hash per rolling hour. */
export const FEEDBACK_PER_HOUR = 10;
/** Max serialized size of `meta` in bytes. */
export const FEEDBACK_MAX_META_BYTES = 8 * 1024;
const HOUR_MS = 60 * 60 * 1000;
const DAY_MS = 24 * HOUR_MS;
/** Request byte cap: 10,000 chars of 4-byte UTF-8 plus meta and framing. */
const MAX_REQUEST_BYTES = FEEDBACK_MAX_CHARS * 4 + FEEDBACK_MAX_META_BYTES + 2048;

const MetaValue: z.ZodType<unknown> = z.lazy(() =>
  z.union([z.string().max(2000), z.number(), z.boolean(), z.null(), z.array(MetaValue).max(50), z.record(z.string().max(64), MetaValue)]),
);

const FeedbackBody = z.object({
  kind: z.enum(["feedback", "prompt"]),
  // Length is checked after parsing so an oversized body answers 413, not 400.
  body: z.string(),
  meta: z.record(z.string().max(64), MetaValue).optional().default({}),
  email: z.email().max(254).optional(),
});

/** The salted hash of `ip` for the UTC day that contains `at`. */
export async function ipHash(secret: string, ip: string, at: number): Promise<string> {
  const day = Math.floor(at / DAY_MS);
  const salt = await sha256Hex(`multiplex-feedback-salt|${day}|${secret}`);
  return sha256Hex(`${ip}|${day}|${salt}`);
}

/** POST /v1/feedback */
export async function sendFeedback(c: AppContext): Promise<Response> {
  const input = await readJson(c, FeedbackBody, MAX_REQUEST_BYTES);
  const body = input.body.trim();
  if (!body) throw new ApiError(400, "INVALID_REQUEST", "body: must not be empty");
  if ([...input.body].length > FEEDBACK_MAX_CHARS) {
    throw new ApiError(413, "PAYLOAD_TOO_LARGE", `Feedback is limited to ${FEEDBACK_MAX_CHARS.toLocaleString("en-US")} characters.`);
  }
  const meta: Record<string, unknown> = { ...input.meta };
  if (input.email) meta.email = input.email;
  const metaText = JSON.stringify(meta);
  if (new TextEncoder().encode(metaText).byteLength > FEEDBACK_MAX_META_BYTES) {
    throw new ApiError(413, "PAYLOAD_TOO_LARGE", "Diagnostics are too large.");
  }

  // Without the signing secret the daily salt would be public and every IPv4 hash reversible.
  const secret = c.env.JWT_PRIVATE_JWK;
  if (!secret) throw new ApiError(503, "NOT_CONFIGURED", "Feedback is not configured on this server.");
  const now = Date.now();
  const ip = c.req.header("cf-connecting-ip") ?? "unknown";
  const hash = await ipHash(secret, ip, now);
  // The salt rotates at UTC midnight: within the first hour of a day also count yesterday's hash.
  const since = now - HOUR_MS;
  const previous = Math.floor(since / DAY_MS) !== Math.floor(now / DAY_MS) ? await ipHash(secret, ip, since) : hash;

  const id = uuidv7(now);
  const userId = optionalAuth(c)?.sub ?? null;
  // Insert only while under the limit, in one statement, so parallel posts can't overshoot.
  const res = await c.env.DB.prepare(
    `INSERT INTO feedback (id, user_id, kind, body, meta, ip_hash, created_at)
       SELECT ?, ?, ?, ?, ?, ?, ?
       WHERE (SELECT COUNT(*) FROM feedback WHERE ip_hash IN (?, ?) AND created_at > ?) < ?`,
  )
    .bind(id, userId, input.kind, input.body, metaText, hash, now, hash, previous, since, FEEDBACK_PER_HOUR)
    .run();
  if (res.meta.changes !== 1) {
    const oldest = await c.env.DB.prepare(
      "SELECT MIN(created_at) AS at FROM (SELECT created_at FROM feedback WHERE ip_hash IN (?, ?) AND created_at > ? ORDER BY created_at DESC LIMIT ?)",
    )
      .bind(hash, previous, since, FEEDBACK_PER_HOUR)
      .first<{ at: number | null }>();
    const wait = Math.max(1, Math.ceil(((oldest?.at ?? now) + HOUR_MS - now) / 1000));
    throw new ApiError(429, "RATE_LIMITED", "Too much feedback from this network. Try again later.", { "Retry-After": String(wait) });
  }
  return json({ id }, 201);
}
