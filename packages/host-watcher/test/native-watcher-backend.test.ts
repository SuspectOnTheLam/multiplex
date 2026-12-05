import { execFile } from "node:child_process";
import { createRequire } from "node:module";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { initRepo, makeTempDir } from "@bb/test-helpers";
import {
  getNativeState,
  type MxBbNativeAddon,
  type WatcherBatch,
} from "@multiplex/native";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  createNativeWatcherBackend,
  isNativeWatcherSupported,
  planNativeIgnore,
} from "../src/native-watcher-backend.js";
import { createParcelHostWatcher } from "../src/parcel-host-watcher.js";
import {
  disposeParcelWatcherBackend,
  getParcelWatcherBackend,
  setParcelWatcherBackend,
  type ParcelWatcherBackend,
  type ParcelWatcherEventBatch,
} from "../src/parcel-watcher-backend.js";
import {
  EVENTS_DROPPED_MESSAGE,
  RESCAN_REQUIRED_MESSAGE,
} from "../src/watch-recovery.js";
import { watchWorkspaceStatus } from "../src/watch-status.js";
import type { WorkspaceStatusChangeEvent } from "../src/watch-status-types.js";

const execFileAsync = promisify(execFile);
const state = getNativeState();
const nativeAvailable = isNativeWatcherSupported();

const requireFromParcel = createRequire(
  createRequire(import.meta.url).resolve("@parcel/watcher"),
);
const picomatch = requireFromParcel("picomatch") as {
  makeRe: (glob: string, options: { dot: boolean }) => RegExp;
};

const BB_GLOBS = [
  "*/**/.git/**",
  "**/node_modules/**",
  "**/.cache/**",
  "**/__pycache__/**",
  "**/{node_modules,.pnpm-store,.venv,venv,.turbo,.next,.cache,__pycache__}/**",
  "**/.git/**",
];

const RELATIVE_PATHS = [
  "node_modules",
  "node_modules/x",
  "a/node_modules",
  "a/node_modules/x/y",
  "a/b/c/node_modules",
  "node_modules_x/y",
  "x/my-node_modules/y",
  ".git",
  ".git/HEAD",
  "a/.git",
  "a/.git/HEAD",
  "a/b/.git/objects/x",
  "a/.gitignore",
  ".cache",
  "a/.cache/x",
  "a/b/__pycache__/x.pyc",
  "x/.pnpm-store",
  ".venv/bin/python",
  "venv",
  "a/venv/lib",
  "src/main.ts",
  "a/.next/build",
  "a/.turbo",
  "deep/a/b/c/d/e/.git/refs/heads/main",
];

function segmentRuleMatches(
  plan: NonNullable<ReturnType<typeof planNativeIgnore>>,
  relative: string,
): boolean {
  const segments = relative.split("/");
  return segments.some((segment, index) =>
    plan.ignoreSegments.some(
      (rule) => index >= rule.minIndex && segment === rule.name,
    ),
  );
}

async function git(cwd: string, ...args: string[]): Promise<string> {
  const { stdout } = await execFileAsync("git", args, {
    cwd,
    encoding: "utf8",
  });
  return stdout;
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

afterEach(() => {
  disposeParcelWatcherBackend();
  vi.restoreAllMocks();
});

describe.skipIf(process.platform === "win32")(
  "native watcher ignore plan",
  () => {
    it("turns bb's ignore globs into segment rules that match exactly what picomatch matches", () => {
      for (const glob of BB_GLOBS) {
        const plan = planNativeIgnore("/root", [glob]);
        expect(plan).not.toBeNull();
        expect(plan!.globs).toEqual([]);
        expect(plan!.ignoreSegments.length).toBeGreaterThan(0);
        const regex = new RegExp(picomatch.makeRe(glob, { dot: true }).source);
        for (const relative of RELATIVE_PATHS) {
          expect({
            glob,
            relative,
            ignored: segmentRuleMatches(plan!, relative),
          }).toEqual({ glob, relative, ignored: regex.test(relative) });
        }
      }
    });

    it("keeps plain entries as resolved paths and other globs as picomatch regexes", () => {
      const plan = planNativeIgnore("/root", [
        ".git",
        "dist",
        "packages/app/build",
        "**/*.log",
        "src/**/generated/*.ts",
        "**/{only}/**",
      ]);
      expect(plan?.ignorePaths).toEqual([
        "/root/.git",
        "/root/dist",
        "/root/packages/app/build",
      ]);
      expect(plan?.ignoreSegments).toEqual([]);
      expect(plan?.globs.map((glob) => glob.test("a/b/c.log"))).toEqual([
        true,
        false,
        false,
      ]);
      expect(planNativeIgnore("/root", [/node_modules/])).toBeNull();
    });
  },
);

function fakeNative() {
  const callbacks: ((batch: WatcherBatch) => void)[] = [];
  const unsubscribed: number[] = [];
  const native: Pick<MxBbNativeAddon, "watcherSubscribe"> = {
    watcherSubscribe: (_dir, _options, callback) => {
      const id = callbacks.length;
      callbacks.push(callback);
      return { unsubscribe: () => unsubscribed.push(id) };
    },
  };
  return { native, callbacks, unsubscribed };
}

describe.skipIf(process.platform === "win32")(
  "native watcher backend recovery semantics",
  () => {
    it("rescans and resubscribes after FSEvents drops, rescans without resubscribing on overflow", async () => {
      const root = await makeTempDir("mx-native-watch-recovery-");
      const fake = fakeNative();
      setParcelWatcherBackend(
        createNativeWatcherBackend({
          native: fake.native,
          fallback: () => {
            throw new Error("fallback must not be used");
          },
        }),
      );
      const onRescanRequired = vi.fn();
      const onChange = vi.fn();
      const onReady = vi.fn();
      const stop = createParcelHostWatcher().watchPathRoot!({
        rootPath: root,
        ignoredPaths: ["**/node_modules/**"],
        onChange,
        onReady,
        onRescanRequired,
        onWatchError: () => undefined,
      });
      try {
        await vi.waitFor(() => expect(onReady).toHaveBeenCalledTimes(1));
        fake.callbacks[0]!({
          events: [{ path: path.join(root, "a.ts"), type: "create" }],
        });
        expect(onChange).toHaveBeenCalledWith([
          { path: path.join(root, "a.ts"), type: "create" },
        ]);
        fake.callbacks[0]!({ events: [], error: EVENTS_DROPPED_MESSAGE });
        expect(onRescanRequired).toHaveBeenCalledTimes(1);
        expect(fake.callbacks).toHaveLength(1);
        fake.callbacks[0]!({
          events: [],
          error: `Events were dropped by the kernel. ${RESCAN_REQUIRED_MESSAGE}.`,
        });
        await vi.waitFor(() => expect(fake.callbacks).toHaveLength(2), {
          timeout: 5_000,
        });
        expect(fake.unsubscribed).toEqual([0]);
        await vi.waitFor(() =>
          expect(onRescanRequired).toHaveBeenCalledTimes(3),
        );
      } finally {
        await stop();
      }
      expect(fake.unsubscribed).toEqual([0, 1]);
    });

    it("hands subscriptions it cannot serve to the fallback backend", async () => {
      const fake = fakeNative();
      const fallbackSubscribe = vi.fn<ParcelWatcherBackend["subscribe"]>(
        async () => ({ unsubscribe: async () => undefined }),
      );
      const backend = createNativeWatcherBackend({
        native: fake.native,
        fallback: () => ({ subscribe: fallbackSubscribe }),
      });
      await backend.subscribe("/tmp", () => undefined, {
        ignore: [/node_modules/],
      });
      expect(fallbackSubscribe).toHaveBeenCalledTimes(1);
      expect(fake.callbacks).toHaveLength(0);
      await backend.subscribe("/tmp", () => undefined, {
        ignore: ["**/node_modules/**", "**/*.log"],
      });
      expect(fake.callbacks).toHaveLength(1);
      backend.dispose();
      expect(fake.unsubscribed).toEqual([0]);
    });

    it("drops events matched by JS-side globs and forwards errors as Error objects", async () => {
      const fake = fakeNative();
      const backend = createNativeWatcherBackend({
        native: fake.native,
        fallback: () => {
          throw new Error("unused");
        },
      });
      const received: [Error | null, ParcelWatcherEventBatch][] = [];
      await backend.subscribe(
        "/root",
        (error, events) => {
          received.push([error, events]);
        },
        { ignore: ["**/*.log"] },
      );
      fake.callbacks[0]!({
        events: [
          { path: "/root/a.log", type: "create" },
          { path: "/root/sub/b.log", type: "update" },
          { path: "/root/c.ts", type: "delete" },
        ],
      });
      fake.callbacks[0]!({ events: [{ path: "/root/x.log", type: "create" }] });
      fake.callbacks[0]!({ events: [], error: "boom" });
      expect(received[0]).toEqual([
        null,
        [{ path: "/root/c.ts", type: "delete" }],
      ]);
      expect(received).toHaveLength(2);
      expect(received[1]![0]).toBeInstanceOf(Error);
      expect(received[1]![0]!.message).toBe("boom");
      backend.dispose();
    });
  },
);

describe.skipIf(!nativeAvailable)(
  "native watcher on the real file system",
  () => {
    function installNativeBackend() {
      setParcelWatcherBackend(
        createNativeWatcherBackend({
          native: state.addon!,
          fallback: () => {
            throw new Error("fallback must not be used");
          },
        }),
      );
      return getParcelWatcherBackend();
    }

    it("reports create, update and delete, skipping ignored trees", async () => {
      const root = await fs.realpath(await makeTempDir("mx-native-watch-raw-"));
      await fs.writeFile(path.join(root, "existing.txt"), "a");
      await fs.writeFile(path.join(root, "doomed.txt"), "a");
      const backend = installNativeBackend();
      const events: ParcelWatcherEventBatch = [];
      const subscription = await backend.subscribe(
        root,
        (error, batch) => {
          expect(error).toBeNull();
          events.push(...batch);
        },
        { ignore: ["**/node_modules/**", "ignored", "**/*.log"] },
      );
      try {
        await sleep(100);
        await fs.writeFile(path.join(root, "new.txt"), "a");
        await fs.appendFile(path.join(root, "existing.txt"), "b");
        await fs.rm(path.join(root, "doomed.txt"));
        await fs.mkdir(path.join(root, "node_modules/pkg"), {
          recursive: true,
        });
        await fs.writeFile(path.join(root, "node_modules/pkg/index.js"), "x");
        await fs.mkdir(path.join(root, "ignored"));
        await fs.writeFile(path.join(root, "ignored/file.txt"), "x");
        await fs.writeFile(path.join(root, "debug.log"), "x");
        await vi.waitFor(
          () => {
            const byPath = new Map(events.map((e) => [e.path, e.type]));
            expect(byPath.get(path.join(root, "new.txt"))).toBe("create");
            expect(["create", "update"]).toContain(
              byPath.get(path.join(root, "existing.txt")),
            );
            expect(byPath.get(path.join(root, "doomed.txt"))).toBe("delete");
          },
          { timeout: 4_000 },
        );
        await sleep(200);
        expect(
          events.filter(
            (e) =>
              e.path.includes("node_modules") ||
              e.path.includes(`${path.sep}ignored`) ||
              e.path.endsWith(".log"),
          ),
        ).toEqual([]);
        const count = events.length;
        await subscription.unsubscribe();
        await fs.writeFile(path.join(root, "after.txt"), "a");
        await sleep(300);
        expect(events).toHaveLength(count);
      } finally {
        await subscription.unsubscribe();
      }
    });

    it("reports events under the requested root when it is reached through a symlink", async () => {
      const real = await fs.realpath(
        await makeTempDir("mx-native-watch-real-"),
      );
      const link = path.join(
        await fs.realpath(os.tmpdir()),
        `mx-native-watch-link-${process.pid}`,
      );
      await fs.rm(link, { force: true });
      await fs.symlink(real, link);
      const backend = installNativeBackend();
      const events: ParcelWatcherEventBatch = [];
      const subscription = await backend.subscribe(link, (_error, batch) => {
        events.push(...batch);
      });
      try {
        await sleep(100);
        await fs.writeFile(path.join(real, "file.txt"), "a");
        await vi.waitFor(
          () =>
            expect(events.map((e) => e.path)).toContain(
              path.join(link, "file.txt"),
            ),
          { timeout: 5_000 },
        );
      } finally {
        await subscription.unsubscribe();
        await fs.rm(link, { force: true });
      }
    });

    it("drives the workspace status watcher: content, ignored output and branch changes", async () => {
      const repoPath = await initRepo(
        await fs.realpath(await makeTempDir("mx-native-watch-repo-")),
      );
      await fs.writeFile(path.join(repoPath, ".gitignore"), "dist/\n");
      await git(repoPath, "add", ".gitignore");
      await git(repoPath, "commit", "-m", "ignore dist");
      await fs.mkdir(path.join(repoPath, "dist"));
      installNativeBackend();
      const changes: WorkspaceStatusChangeEvent[] = [];
      const onReady = vi.fn();
      const stop = watchWorkspaceStatus(repoPath, {
        onChange: (change) => changes.push(change),
        onReady,
        onWatchError: () => undefined,
      });
      try {
        await vi.waitFor(() => expect(onReady).toHaveBeenCalled(), {
          timeout: 10_000,
        });
        await sleep(200);
        await fs.writeFile(path.join(repoPath, "dist", "bundle.js"), "x");
        await fs.mkdir(path.join(repoPath, "node_modules", "pkg"), {
          recursive: true,
        });
        await fs.writeFile(
          path.join(repoPath, "node_modules", "pkg", "a.js"),
          "x",
        );
        await sleep(700);
        expect(changes).toEqual([]);
        const readme = path.join(repoPath, "README.md");
        await fs.appendFile(readme, "edit\n");
        await vi.waitFor(
          () =>
            expect(changes).toContainEqual({
              changedPaths: [readme],
              changeKinds: ["workspace-content-changed"],
            }),
          { timeout: 5_000 },
        );
        const before = changes.length;
        await git(repoPath, "checkout", "-b", "feature");
        await vi.waitFor(
          () =>
            expect(
              changes
                .slice(before)
                .some((change) =>
                  change.changeKinds.includes("workspace-git-changed"),
                ),
            ).toBe(true),
          { timeout: 5_000 },
        );
      } finally {
        await stop();
      }
    });

    it("watches plugin path roots with plain and glob ignores", async () => {
      const root = await fs.realpath(
        await makeTempDir("mx-native-watch-root-"),
      );
      installNativeBackend();
      const changes: { path: string; type: string }[] = [];
      const onReady = vi.fn();
      const stop = createParcelHostWatcher().watchPathRoot!({
        rootPath: root,
        ignoredPaths: ["skip", "**/*.tmp"],
        onChange: (batch) => changes.push(...batch),
        onReady,
        onRescanRequired: () => undefined,
        onWatchError: () => undefined,
      });
      try {
        await vi.waitFor(() => expect(onReady).toHaveBeenCalled());
        await sleep(100);
        await fs.mkdir(path.join(root, "skip"));
        await fs.writeFile(path.join(root, "skip", "a.txt"), "x");
        await fs.writeFile(path.join(root, "scratch.tmp"), "x");
        await fs.writeFile(path.join(root, "kept.txt"), "x");
        await vi.waitFor(
          () =>
            expect(changes).toContainEqual({
              path: path.join(root, "kept.txt"),
              type: "create",
            }),
          { timeout: 5_000 },
        );
        await sleep(200);
        expect(
          changes.filter(
            (change) =>
              change.path.endsWith(".tmp") ||
              change.path.includes(`${path.sep}skip`),
          ),
        ).toEqual([]);
      } finally {
        await stop();
      }
    });
  },
);
