import { describe, expect, it } from "vitest";
import {
  SERVER_LAUNCH_ID_ENV,
  takeServerLaunchIdFromEnv,
  waitForServerLaunch,
} from "./server-launch-wait.js";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    headers: { "content-type": "application/json" },
    status,
  });
}

describe("takeServerLaunchIdFromEnv", () => {
  it("returns the launch id and removes it so children never inherit it", () => {
    const env: NodeJS.ProcessEnv = { [SERVER_LAUNCH_ID_ENV]: " launch-1 " };
    expect(takeServerLaunchIdFromEnv(env)).toBe("launch-1");
    expect(env[SERVER_LAUNCH_ID_ENV]).toBeUndefined();
  });

  it("treats a missing or blank value as no launch to wait for", () => {
    expect(takeServerLaunchIdFromEnv({})).toBeNull();
    const env: NodeJS.ProcessEnv = { [SERVER_LAUNCH_ID_ENV]: "  " };
    expect(takeServerLaunchIdFromEnv(env)).toBeNull();
    expect(env[SERVER_LAUNCH_ID_ENV]).toBeUndefined();
  });
});

describe("waitForServerLaunch", () => {
  it("waits through refused connections and foreign servers until its own launch answers", async () => {
    const responses: (() => Response)[] = [
      () => {
        throw new TypeError("fetch failed");
      },
      () => jsonResponse({ ok: true, launchId: "someone-else" }),
      () => jsonResponse({ ok: false }, 503),
      () => jsonResponse({ ok: true }),
      () => jsonResponse({ ok: true, launchId: "launch-1" }),
    ];
    const urls: string[] = [];
    const result = await waitForServerLaunch({
      serverUrl: "http://127.0.0.1:39886/",
      launchId: "launch-1",
      pollIntervalMs: 0,
      fetchImpl: async (url) => {
        urls.push(url);
        const next = responses.shift();
        if (next === undefined) throw new Error("polled too often");
        return next();
      },
    });
    expect(result).toBe("ready");
    expect(urls).toHaveLength(5);
    expect(new Set(urls)).toEqual(new Set(["http://127.0.0.1:39886/health"]));
  });

  it("gives up after the timeout so the normal reconnect path takes over", async () => {
    let now = 0;
    const result = await waitForServerLaunch({
      serverUrl: "http://127.0.0.1:39886",
      launchId: "launch-1",
      pollIntervalMs: 0,
      timeoutMs: 50,
      now: () => now,
      fetchImpl: async () => {
        now += 20;
        return jsonResponse({ ok: true, launchId: "other" });
      },
    });
    expect(result).toBe("timed-out");
  });
});
