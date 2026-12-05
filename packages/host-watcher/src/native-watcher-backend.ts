import { createRequire } from "node:module";
import path from "node:path";
import {
  loadNativeModule,
  type MxBbNativeAddon,
  type WatcherIgnoreSegment,
  type WatcherSubscription,
} from "@multiplex/native";
import type {
  ParcelAsyncSubscription,
  ParcelWatcherBackend,
} from "./parcel-watcher-backend.js";

interface GlobTools {
  isGlob: (value: string) => boolean;
  makeRe: (glob: string, options: { dot: boolean; windows: boolean }) => RegExp;
}

export interface NativeIgnorePlan {
  ignorePaths: string[];
  ignoreSegments: WatcherIgnoreSegment[];
  globs: RegExp[];
}

export interface NativeWatcherBackend extends ParcelWatcherBackend {
  dispose(): void;
}

const SEGMENT_NAME = "[^/*?{}[\\]()!+@,\\\\|]+";
const SEGMENT_GLOB = new RegExp(
  `^(\\*/)?\\*\\*/(?:(${SEGMENT_NAME})|\\{(${SEGMENT_NAME}(?:,${SEGMENT_NAME})+)\\})/\\*\\*$`,
);

let globTools: GlobTools | null | undefined;

function loadGlobTools(): GlobTools | null {
  if (globTools !== undefined) return globTools;
  try {
    const requireHere = createRequire(import.meta.url);
    const requireFromParcel = createRequire(
      requireHere.resolve("@parcel/watcher"),
    );
    const picomatch = requireFromParcel("picomatch") as {
      makeRe: GlobTools["makeRe"];
    };
    const isGlob = requireFromParcel("is-glob") as GlobTools["isGlob"];
    globTools = {
      isGlob,
      makeRe: (glob, options) => picomatch.makeRe(glob, options),
    };
  } catch {
    globTools = null;
  }
  return globTools;
}

function segmentRules(glob: string): WatcherIgnoreSegment[] | null {
  const match = SEGMENT_GLOB.exec(glob);
  if (match === null) return null;
  const names = match[2] !== undefined ? [match[2]] : match[3]!.split(",");
  if (names.some((name) => name === "." || name === "..")) return null;
  const minIndex = match[1] === undefined ? 0 : 1;
  return names.map((name) => ({ name, minIndex }));
}

export function planNativeIgnore(
  dir: string,
  ignore: readonly (string | RegExp)[] | undefined,
): NativeIgnorePlan | null {
  const plan: NativeIgnorePlan = {
    ignorePaths: [],
    ignoreSegments: [],
    globs: [],
  };
  if (ignore === undefined) return plan;
  const tools = loadGlobTools();
  if (tools === null) return null;
  for (const value of ignore) {
    if (typeof value !== "string") return null;
    if (!tools.isGlob(value)) {
      plan.ignorePaths.push(path.resolve(dir, value));
      continue;
    }
    const segments = segmentRules(value);
    if (segments !== null) {
      plan.ignoreSegments.push(...segments);
      continue;
    }
    plan.globs.push(
      new RegExp(
        tools.makeRe(value, {
          dot: true,
          windows: process.platform === "win32",
        }).source,
      ),
    );
  }
  return plan;
}

export function isNativeWatcherSupported(): boolean {
  return process.platform === "darwin" && loadNativeModule("watcher") !== null;
}

export function createNativeWatcherBackend(options: {
  native: Pick<MxBbNativeAddon, "watcherSubscribe">;
  fallback: () => ParcelWatcherBackend;
}): NativeWatcherBackend {
  const active = new Set<WatcherSubscription>();
  let fallback: ParcelWatcherBackend | undefined;
  return {
    async subscribe(dir, callback, opts, signal) {
      if (signal?.aborted) {
        throw new Error("Parcel watcher subscription was cancelled");
      }
      const root = path.resolve(dir);
      const plan =
        opts?.backend === undefined
          ? planNativeIgnore(root, opts?.ignore)
          : null;
      if (plan === null) {
        fallback ??= options.fallback();
        return fallback.subscribe(dir, callback, opts, signal);
      }
      const base = root.endsWith(path.sep) ? root : `${root}${path.sep}`;
      const isGlobIgnored = (eventPath: string) =>
        eventPath.startsWith(base) &&
        plan.globs.some((glob) => glob.test(eventPath.slice(base.length)));
      let stopped = false;
      const subscription = options.native.watcherSubscribe(
        root,
        {
          ignorePaths: plan.ignorePaths,
          ignoreSegments: plan.ignoreSegments,
        },
        (batch) => {
          if (stopped) return;
          if (typeof batch.error === "string") {
            callback(new Error(batch.error), []);
            return;
          }
          const events =
            plan.globs.length === 0
              ? batch.events
              : batch.events.filter((event) => !isGlobIgnored(event.path));
          if (events.length > 0) callback(null, events);
        },
      );
      active.add(subscription);
      const unsubscribe = () => {
        stopped = true;
        active.delete(subscription);
        subscription.unsubscribe();
      };
      if (signal?.aborted) {
        unsubscribe();
        throw new Error("Parcel watcher subscription was cancelled");
      }
      const result: ParcelAsyncSubscription = {
        unsubscribe: async () => unsubscribe(),
      };
      return result;
    },
    dispose() {
      for (const subscription of active) subscription.unsubscribe();
      active.clear();
      if (
        fallback !== undefined &&
        "dispose" in fallback &&
        typeof fallback.dispose === "function"
      ) {
        (fallback as { dispose: () => void }).dispose();
      }
      fallback = undefined;
    },
  };
}
