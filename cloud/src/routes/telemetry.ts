/**
 * Anonymous telemetry ingest: `POST /api/telemetry/v1/batch` in bb's v1 wire format
 * (src/lib/telemetry-batch.ts). Multiplex servers post here instead of getbb.app / PostHog.
 *
 * Privacy: nothing about the sender is stored but the coarse country Cloudflare derives from the
 * connection (never the IP, never a hash of it). The random install id is hashed before it is
 * written, and only bb's allowlisted, length-capped event properties are kept.
 *
 * Storage: Workers Analytics Engine, dataset `multiplex_telemetry` (binding `TELEMETRY`). Identical
 * events in one batch (same name and properties) become one data point with a count, so a full
 * 500-event batch stays inside the per-invocation write limit. Data point layout:
 *
 *   index1   sha256(install_id)[0..32]
 *   blob1    event name            blob5  country (ISO code, "" when unknown)
 *   blob2    app_version           blob6  event properties, JSON with sorted keys
 *   blob3    platform              blob7  common properties, JSON with sorted keys
 *   blob4    app_surface
 *   double1  count   double2  first event time (ms)   double3  last event time (ms)
 *
 * Answers 202 (accepted), 400 (malformed), 413 (too large), 429 (rate limited per install id).
 */
import type { AppContext } from "../app";
import { sha256Hex } from "../lib/crypto";
import {
  TELEMETRY_MAX_BODY_BYTES,
  parseTelemetryBatch,
  type Properties,
  type PropertyValue,
  type TelemetryBatch,
} from "../lib/telemetry-batch";

export const TELEMETRY_BATCH_PATH = "/api/telemetry/v1/batch";
/** Batches per install id per minute (bb's ingest uses the same budget). */
export const TELEMETRY_BATCHES_PER_MINUTE = 30;
/** Data points written per request; Analytics Engine allows 250 per invocation. */
export const TELEMETRY_MAX_DATA_POINTS = 200;
const MAX_PROPERTIES_JSON = 4096;
const MAX_COMMON_JSON = 2048;
const WINDOW_MS = 60_000;
const FALLBACK_LIMITER_MAX_KEYS = 10_000;

function text(status: number, body: string): Response {
  return new Response(body, { status, headers: { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" } });
}

/**
 * Per-isolate fixed-window limiter, used only when the `TELEMETRY_RATE_LIMITER` binding is absent
 * (local dev, tests). The binding is the real, cross-isolate limit in production.
 */
const fallbackWindows = new Map<string, { start: number; count: number }>();

function fallbackLimit(key: string, now: number): boolean {
  const current = fallbackWindows.get(key);
  if (current === undefined || now - current.start >= WINDOW_MS) {
    if (fallbackWindows.size >= FALLBACK_LIMITER_MAX_KEYS) {
      for (const [k, w] of fallbackWindows) if (now - w.start >= WINDOW_MS) fallbackWindows.delete(k);
      if (fallbackWindows.size >= FALLBACK_LIMITER_MAX_KEYS) fallbackWindows.clear();
    }
    fallbackWindows.set(key, { start: now, count: 1 });
    return true;
  }
  current.count += 1;
  return current.count <= TELEMETRY_BATCHES_PER_MINUTE;
}

/** Test hook: forget fallback limiter state. */
export function resetTelemetryFallbackLimiter(): void {
  fallbackWindows.clear();
}

function sortedJson(properties: Properties, omit: readonly string[] = []): string {
  const keys = Object.keys(properties)
    .filter((k) => !omit.includes(k))
    .sort();
  const out: Record<string, PropertyValue> = {};
  for (const k of keys) out[k] = properties[k] ?? null;
  return JSON.stringify(out);
}

function capped(value: string, max: number): string {
  return value.length <= max ? value : value.slice(0, max);
}

function stringProp(value: PropertyValue | undefined): string {
  return value === undefined || value === null ? "" : String(value);
}

function countryOf(request: Request): string {
  const country = (request as { cf?: { country?: unknown } }).cf?.country;
  // XX is unknown and T1 is Tor in Cloudflare's country codes.
  return typeof country === "string" && country !== "XX" && country !== "T1" ? country : "";
}

export interface TelemetryDataPoint {
  indexes: [string];
  blobs: [string, string, string, string, string, string, string];
  doubles: [number, number, number];
}

/** Groups identical events and lays them out as data points (exported for tests). */
export async function telemetryDataPoints(
  batch: TelemetryBatch,
  country: string,
): Promise<{ points: TelemetryDataPoint[]; overflow: number }> {
  const installHash = (await sha256Hex(`multiplex-telemetry|${batch.installId}`)).slice(0, 32);
  const commonJson = capped(sortedJson(batch.common), MAX_COMMON_JSON);
  const groups = new Map<string, TelemetryDataPoint>();
  for (const event of batch.events) {
    const propertiesJson = capped(sortedJson(event.properties, ["app_surface"]), MAX_PROPERTIES_JSON);
    const key = `${event.name}\u0000${stringProp(event.properties.app_surface)}\u0000${propertiesJson}`;
    const at = Date.parse(event.timestamp);
    const existing = groups.get(key);
    if (existing) {
      existing.doubles[0] += 1;
      existing.doubles[1] = Math.min(existing.doubles[1], at);
      existing.doubles[2] = Math.max(existing.doubles[2], at);
      continue;
    }
    groups.set(key, {
      indexes: [installHash],
      blobs: [
        event.name,
        stringProp(event.properties.app_version ?? batch.common.app_version),
        stringProp(event.properties.platform ?? batch.common.platform),
        stringProp(event.properties.app_surface),
        country,
        propertiesJson,
        commonJson,
      ],
      doubles: [1, at, at],
    });
  }
  const all = [...groups.values()];
  return { points: all.slice(0, TELEMETRY_MAX_DATA_POINTS), overflow: Math.max(0, all.length - TELEMETRY_MAX_DATA_POINTS) };
}

/** POST /api/telemetry/v1/batch */
export async function ingestTelemetry(c: AppContext): Promise<Response> {
  const declared = Number(c.req.header("content-length") ?? "0");
  if (declared > TELEMETRY_MAX_BODY_BYTES) return text(413, "batch too large");
  const body = await c.req.text();
  if (new TextEncoder().encode(body).byteLength > TELEMETRY_MAX_BODY_BYTES) return text(413, "batch too large");

  let json: unknown;
  try {
    json = JSON.parse(body);
  } catch {
    return text(400, "invalid json");
  }
  const parsed = parseTelemetryBatch(json, Date.now());
  if (parsed === null) return text(400, "invalid batch");
  const { batch, dropped } = parsed;

  const limiter = c.env.TELEMETRY_RATE_LIMITER;
  const allowed = limiter
    ? (await limiter.limit({ key: `telemetry:${batch.installId}` })).success
    : fallbackLimit(batch.installId, Date.now());
  if (!allowed) return new Response("slow down", { status: 429, headers: { "Retry-After": "60", "Cache-Control": "no-store" } });

  const dataset = c.env.TELEMETRY;
  if (dataset && batch.events.length > 0) {
    const { points, overflow } = await telemetryDataPoints(batch, countryOf(c.req.raw));
    for (const point of points) dataset.writeDataPoint(point);
    if (overflow > 0) console.warn("telemetry: batch exceeded the data point budget", { overflow });
  }
  if (dropped > 0) console.warn("telemetry: dropped invalid events", { dropped });
  return new Response(null, { status: 202, headers: { "Cache-Control": "no-store" } });
}
