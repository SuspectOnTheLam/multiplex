import type {
  ExperimentalHostWatchEvent,
  ExperimentalHostWatchSubscription,
} from "@get-bb/plugin-sdk/host";
import type { WatchResult } from "../contract.js";

export const WATCH_IDLE_MS = 3 * 60_000;
export const WATCH_MAX_ROOTS = 32;
export const WATCH_IGNORED_PATHS = [".git", "node_modules"];

export type StartWatch = (
  root: string,
  listener: (event: ExperimentalHostWatchEvent) => void,
) => Promise<ExperimentalHostWatchSubscription>;

export interface WatchTimers {
  set(callback: () => void, ms: number): unknown;
  clear(handle: unknown): void;
}

interface WatchState {
  subscription: Promise<ExperimentalHostWatchSubscription>;
  timer: unknown;
  lastUsed: number;
}

export class WatchRegistry {
  private readonly watches = new Map<string, WatchState>();

  constructor(
    private readonly notify: (root: string, rescan: boolean) => void,
    private readonly timers: WatchTimers = {
      set: (callback, ms) => setTimeout(callback, ms),
      clear: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
    },
    private readonly idleMs = WATCH_IDLE_MS,
    private readonly now: () => number = Date.now,
  ) {}

  get size(): number {
    return this.watches.size;
  }

  async touch(root: string, start: StartWatch): Promise<WatchResult> {
    const existing = this.watches.get(root);
    if (existing !== undefined) {
      this.schedule(root, existing);
      return this.settle(root, existing);
    }
    if (this.watches.size >= WATCH_MAX_ROOTS) this.evictOldest();
    const state: WatchState = {
      subscription: start(root, (event) => {
        if (event.kind === "watch-error") return;
        this.notify(root, event.kind === "rescan-required");
      }),
      timer: null,
      lastUsed: this.now(),
    };
    this.watches.set(root, state);
    this.schedule(root, state);
    return this.settle(root, state);
  }

  async disposeAll(): Promise<void> {
    const states = [...this.watches.values()];
    this.watches.clear();
    await Promise.all(
      states.map(async (state) => {
        this.timers.clear(state.timer);
        await state.subscription
          .then((subscription) => subscription.dispose())
          .catch(() => undefined);
      }),
    );
  }

  private async settle(root: string, state: WatchState): Promise<WatchResult> {
    try {
      await state.subscription;
      return { watching: true, message: null };
    } catch (error) {
      if (this.watches.get(root) === state) {
        this.timers.clear(state.timer);
        this.watches.delete(root);
      }
      return {
        watching: false,
        message:
          error instanceof Error
            ? error.message
            : "The folder could not be watched.",
      };
    }
  }

  private schedule(root: string, state: WatchState): void {
    state.lastUsed = this.now();
    this.timers.clear(state.timer);
    state.timer = this.timers.set(
      () => void this.release(root, state),
      this.idleMs,
    );
  }

  private evictOldest(): void {
    let oldest: [string, WatchState] | null = null;
    for (const entry of this.watches) {
      if (oldest === null || entry[1].lastUsed < oldest[1].lastUsed)
        oldest = entry;
    }
    if (oldest !== null) void this.release(oldest[0], oldest[1]);
  }

  private async release(root: string, state: WatchState): Promise<void> {
    if (this.watches.get(root) !== state) return;
    this.watches.delete(root);
    this.timers.clear(state.timer);
    await state.subscription
      .then((subscription) => subscription.dispose())
      .catch(() => undefined);
  }
}
