/**
 * bb-compatible public endpoints: telemetry ingest (bb wire format v1 → Analytics Engine), the
 * multiplex-official plugin catalog, and the desktop update feed.
 */
import { env } from "cloudflare:workers";
import { createExecutionContext } from "cloudflare:test";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { app } from "../src/index";
import { desktopR2Key, noUpdateVersionFeed } from "../src/routes/desktop";
import { MULTIPLEX_MARKETPLACE_R2_KEY } from "../src/routes/marketplace";
import {
  TELEMETRY_BATCHES_PER_MINUTE,
  TELEMETRY_MAX_DATA_POINTS,
  resetTelemetryFallbackLimiter,
  type TelemetryDataPoint,
} from "../src/routes/telemetry";
import { ORIGIN, api } from "./helpers";

const INSTALL_ID = "0123456789abcdef0123456789abcdef";

function uuid(n: number): string {
  return `00000000-0000-4000-8000-${n.toString(16).padStart(12, "0")}`;
}

function event(n: number, name = "app_started", properties: Record<string, unknown> = {}) {
  return { id: uuid(n), name, timestamp: new Date().toISOString(), properties };
}

function batch(events: unknown[], installId = INSTALL_ID) {
  return {
    v: 1,
    install_id: installId,
    common: { app_version: "0.1.0", platform: "darwin", arch: "arm64" },
    events,
  };
}

interface Harness {
  points: TelemetryDataPoint[];
  limiterKeys: string[];
  post(body: unknown, init?: { raw?: string; cf?: Record<string, unknown>; limited?: boolean }): Promise<Response>;
}

function harness(): Harness {
  const points: TelemetryDataPoint[] = [];
  const limiterKeys: string[] = [];
  return {
    points,
    limiterKeys,
    async post(body, init = {}) {
      const request = new Request(`${ORIGIN}/api/telemetry/v1/batch`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "CF-Connecting-IP": "203.0.113.9" },
        body: init.raw ?? JSON.stringify(body),
      });
      if (init.cf) Object.defineProperty(request, "cf", { value: init.cf });
      const testEnv = {
        ...env,
        TELEMETRY: { writeDataPoint: (p: TelemetryDataPoint) => points.push(p) },
        TELEMETRY_RATE_LIMITER: {
          limit: async ({ key }: { key: string }) => {
            limiterKeys.push(key);
            return { success: !init.limited };
          },
        },
      } as unknown as typeof env;
      return app.fetch(request, testEnv, createExecutionContext());
    },
  };
}

describe("POST /api/telemetry/v1/batch", () => {
  beforeEach(() => resetTelemetryFallbackLimiter());

  it("accepts a bb v1 batch with 202 and writes one data point per distinct event", async () => {
    const h = harness();
    const res = await h.post(
      batch([
        event(1, "app_started", { app_surface: "desktop" }),
        event(2, "plugin_use", { plugin_id: "bb-ai", app_surface: "desktop" }),
        event(3, "plugin_use", { plugin_id: "bb-ai", app_surface: "desktop" }),
        event(4, "plugin_use", { plugin_id: "connect", app_surface: "desktop" }),
      ]),
      { cf: { country: "NZ", city: "Wellington" } },
    );
    expect(res.status).toBe(202);
    expect(await res.text()).toBe("");
    expect(h.limiterKeys).toEqual([`telemetry:${INSTALL_ID}`]);
    expect(h.points).toHaveLength(3);
    const pluginUse = h.points.find((p) => p.blobs[0] === "plugin_use" && p.blobs[5].includes("bb-ai"));
    expect(pluginUse).toBeDefined();
    expect(pluginUse!.doubles[0]).toBe(2);
    expect(pluginUse!.blobs.slice(0, 5)).toEqual(["plugin_use", "0.1.0", "darwin", "desktop", "NZ"]);
    expect(JSON.parse(pluginUse!.blobs[5])).toEqual({ plugin_id: "bb-ai" });
    expect(JSON.parse(pluginUse!.blobs[6])).toEqual({ app_version: "0.1.0", arch: "arm64", platform: "darwin" });
  });

  it("stores no IP, city, or raw install id", async () => {
    const h = harness();
    await h.post(batch([event(1)]), { cf: { country: "NZ", city: "Wellington" } });
    const stored = JSON.stringify(h.points);
    expect(stored).not.toContain("203.0.113.9");
    expect(stored).not.toContain("Wellington");
    expect(stored).not.toContain(INSTALL_ID);
    expect(h.points[0]!.indexes[0]).toMatch(/^[0-9a-f]{32}$/);
  });

  it("maps unknown and Tor countries to an empty country", async () => {
    const h = harness();
    await h.post(batch([event(1)]), { cf: { country: "T1" } });
    expect(h.points[0]!.blobs[4]).toBe("");
  });

  it("rejects malformed envelopes and drops only the bad events", async () => {
    const h = harness();
    expect((await h.post(null, { raw: "{not json" })).status).toBe(400);
    expect((await h.post({ ...batch([]), v: 2 })).status).toBe(400);
    expect((await h.post(batch([], "not-hex"))).status).toBe(400);
    expect((await h.post({ ...batch([]), common: { $set: "x" } })).status).toBe(400);
    expect((await h.post(batch(Array.from({ length: 501 }, (_, i) => event(i))))).status).toBe(400);
    expect(h.points).toEqual([]);

    const res = await h.post(
      batch([
        event(1),
        { ...event(2), name: "$identify" },
        { ...event(3), timestamp: "2001-01-01T00:00:00Z" },
        { ...event(4), properties: { nested: { a: 1 } } },
      ]),
    );
    expect(res.status).toBe(202);
    expect(h.points).toHaveLength(1);
  });

  it("refuses oversized bodies", async () => {
    const h = harness();
    const res = await h.post(null, { raw: JSON.stringify({ pad: "x".repeat(512 * 1024) }) });
    expect(res.status).toBe(413);
  });

  it("rate-limits per install id", async () => {
    const h = harness();
    const res = await h.post(batch([event(1)]), { limited: true });
    expect(res.status).toBe(429);
    expect(res.headers.get("Retry-After")).toBe("60");
    expect(h.points).toEqual([]);
  });

  it("rate-limits per install id without the binding (local fallback)", async () => {
    const send = (installId: string) =>
      api("/api/telemetry/v1/batch", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(batch([event(1)], installId)),
      });
    for (let i = 0; i < TELEMETRY_BATCHES_PER_MINUTE; i++) {
      expect((await send(INSTALL_ID)).status).toBe(202);
    }
    expect((await send(INSTALL_ID)).status).toBe(429);
    expect((await send("ffffffffffffffffffffffffffffffff")).status).toBe(202);
  });

  it("keeps a full 500-event batch inside the data point budget", async () => {
    const h = harness();
    const events = Array.from({ length: 500 }, (_, i) => event(i, "plugin_use", { plugin_id: `p${i}` }));
    expect((await h.post(batch(events))).status).toBe(202);
    expect(h.points).toHaveLength(TELEMETRY_MAX_DATA_POINTS);
  });
});

describe("GET /marketplace/v2/multiplex-official.json", () => {
  afterEach(async () => {
    await env.BLOBS.delete(MULTIPLEX_MARKETPLACE_R2_KEY);
  });

  it("serves the repo snapshot with an ETag and honors If-None-Match", async () => {
    const res = await api("/marketplace/v2/multiplex-official.json");
    expect(res.status).toBe(200);
    expect(res.headers.get("Content-Type")).toContain("application/json");
    expect(await res.json()).toEqual({
      schemaVersion: 2,
      name: "multiplex-official",
      displayName: "Multiplex Official",
      description: "Plugins published by the Multiplex team.",
      plugins: expect.arrayContaining([
        expect.objectContaining({
          id: "mx-theme",
          source: {
            git: {
              url: "https://github.com/SuspectOnTheLam/multiplex.git",
              subdir: "plugins/mx-theme",
              ref: "plugins-dist",
            },
          },
        }),
      ]),
    });
    const etag = res.headers.get("ETag")!;
    expect(etag).toMatch(/^"[0-9a-f]{32}"$/);
    const again = await api("/marketplace/v2/multiplex-official.json", { headers: { "If-None-Match": etag } });
    expect(again.status).toBe(304);
  });

  it("serves the published catalog from R2 when there is one", async () => {
    const published = {
      schemaVersion: 2,
      name: "multiplex-official",
      displayName: "Multiplex Official",
      plugins: [{ id: "mx-notes" }],
    };
    await env.BLOBS.put(MULTIPLEX_MARKETPLACE_R2_KEY, JSON.stringify(published));
    const res = await api("/marketplace/v2/multiplex-official.json");
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual(published);
  });
});

describe("GET /api/desktop/v1 update feed", () => {
  const base = "/api/desktop/v1/releases/download";

  afterEach(async () => {
    await env.BLOBS.delete(desktopR2Key("desktop-latest", "desktop-version.json"));
  });

  it("answers a valid no-update version feed per platform and channel", async () => {
    for (const [file, platform] of [
      ["desktop-version.json", "macos"],
      ["desktop-version-linux.json", "linux"],
      ["desktop-version-windows.json", "windows"],
    ] as const) {
      const res = await api(`${base}/desktop-latest/${file}`);
      expect(res.status).toBe(200);
      const feed = (await res.json()) as Record<string, unknown>;
      expect(feed).toEqual(noUpdateVersionFeed("latest", platform));
      expect(feed.version).toBe("0.0.0");
      expect(feed.files).toHaveLength(1);
    }
    const nightly = (await (await api(`${base}/desktop-nightly/desktop-version.json`)).json()) as { channel: string };
    expect(nightly.channel).toBe("nightly");
  });

  it("answers a no-update electron-updater channel file", async () => {
    const res = await api(`${base}/desktop-latest/latest-mac.yml`);
    expect(res.status).toBe(200);
    expect(res.headers.get("Content-Type")).toContain("yaml");
    const yml = await res.text();
    expect(yml).toMatch(/^version: 0\.0\.0$/m);
    expect(yml).toMatch(/^path: /m);
    expect((await api(`${base}/desktop-nightly/nightly-mac.yml`)).status).toBe(200);
    expect((await api(`${base}/desktop-latest/nightly-mac.yml`)).status).toBe(404);
  });

  it("404s unknown tags and unpublished artifacts", async () => {
    expect((await api(`${base}/desktop-beta/desktop-version.json`)).status).toBe(404);
    expect((await api(`${base}/desktop-latest/Multiplex-1.0.0-arm64.zip`)).status).toBe(404);
  });

  it("serves a published feed from R2", async () => {
    const feed = { ...noUpdateVersionFeed("latest", "macos"), version: "1.2.3" };
    await env.BLOBS.put(desktopR2Key("desktop-latest", "desktop-version.json"), JSON.stringify(feed), {
      httpMetadata: { contentType: "application/json" },
    });
    const res = await api(`${base}/desktop-latest/desktop-version.json`);
    expect(res.status).toBe(200);
    expect(((await res.json()) as { version: string }).version).toBe("1.2.3");
  });
});
