import type {
  ExperimentalHostWatchEvent,
  ExperimentalHostWatchSubscription,
} from "@get-bb/plugin-sdk/host";
import { describe, expect, it, vi } from "vitest";
import { WATCH_MAX_ROOTS, WatchRegistry } from "./watches.js";

function manualTimers() {
  const pending = new Map<number, () => void>();
  let next = 1;
  return {
    timers: {
      set(callback: () => void) {
        const id = next++;
        pending.set(id, callback);
        return id;
      },
      clear(handle: unknown) {
        pending.delete(handle as number);
      },
    },
    fireAll() {
      const callbacks = [...pending.values()];
      pending.clear();
      for (const callback of callbacks) callback();
    },
    get count() {
      return pending.size;
    },
  };
}

function watcher() {
  const listeners = new Map<
    string,
    (event: ExperimentalHostWatchEvent) => void
  >();
  const disposed: string[] = [];
  const start = vi.fn(
    async (
      root: string,
      listener: (event: ExperimentalHostWatchEvent) => void,
    ): Promise<ExperimentalHostWatchSubscription> => {
      listeners.set(root, listener);
      return {
        async dispose() {
          disposed.push(root);
        },
      };
    },
  );
  return { start, listeners, disposed };
}

describe("WatchRegistry", () => {
  it("starts one watch per folder and forwards changes", async () => {
    const notify = vi.fn();
    const clock = manualTimers();
    const registry = new WatchRegistry(notify, clock.timers);
    const { start, listeners } = watcher();
    await expect(registry.touch("/w", start)).resolves.toEqual({
      watching: true,
      message: null,
    });
    await registry.touch("/w", start);
    expect(start).toHaveBeenCalledTimes(1);
    listeners.get("/w")?.({
      kind: "changed",
      changes: [{ path: "/w/a", type: "update" }],
    });
    listeners.get("/w")?.({ kind: "rescan-required" });
    listeners.get("/w")?.({ kind: "watch-error", message: "x" });
    expect(notify.mock.calls).toEqual([
      ["/w", false],
      ["/w", true],
    ]);
  });

  it("stops a watch nobody renewed", async () => {
    const clock = manualTimers();
    const registry = new WatchRegistry(vi.fn(), clock.timers);
    const { start, disposed } = watcher();
    await registry.touch("/w", start);
    clock.fireAll();
    await vi.waitFor(() => expect(disposed).toEqual(["/w"]));
    expect(registry.size).toBe(0);
  });

  it("reports a watch that cannot start and retries on the next call", async () => {
    const registry = new WatchRegistry(vi.fn(), manualTimers().timers);
    const failing = vi.fn(async () => {
      throw new Error("watch service unavailable");
    });
    await expect(registry.touch("/w", failing)).resolves.toEqual({
      watching: false,
      message: "watch service unavailable",
    });
    await registry.touch("/w", failing);
    expect(failing).toHaveBeenCalledTimes(2);
  });

  it("drops the least recently used folder past the limit", async () => {
    let time = 0;
    const registry = new WatchRegistry(
      vi.fn(),
      manualTimers().timers,
      1_000,
      () => time++,
    );
    const { start, disposed } = watcher();
    for (let index = 0; index <= WATCH_MAX_ROOTS; index += 1) {
      await registry.touch(`/w/${index}`, start);
    }
    await vi.waitFor(() => expect(disposed).toEqual(["/w/0"]));
    expect(registry.size).toBe(WATCH_MAX_ROOTS);
    await registry.disposeAll();
    expect(registry.size).toBe(0);
  });
});
