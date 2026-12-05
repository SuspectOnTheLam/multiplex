import { execFileSync, spawn } from "node:child_process";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import {
  NATIVE_API_VERSION,
  NATIVE_MODULE_EXPORTS,
  NATIVE_MODULE_NAMES,
  getNativeState,
  loadNativeModule,
  type MxBbNativeAddon,
} from "../src/index.js";

const state = getNativeState({ fresh: true });
const requireAddon = process.env.MX_NATIVE_REQUIRE === "1";
const addon = state.addon as MxBbNativeAddon;

const KNOWN_EXPORTS = new Set<string>([
  "nativeInfo",
  "nativeCapabilities",
  "gitToplevel",
  ...Object.values(NATIVE_MODULE_EXPORTS).flat(),
]);

let scratch = "";

beforeAll(async () => {
  scratch = await realpath(await mkdtemp(join(tmpdir(), "mx-native-addon-")));
});

afterAll(async () => {
  await rm(scratch, { force: true, recursive: true });
});

it("finds the addon when MX_NATIVE_REQUIRE=1", () => {
  if (requireAddon) {
    expect(state.error).toBeNull();
    expect(state.addon).not.toBeNull();
  }
});

describe.skipIf(state.addon === null)("native addon", () => {
  it("reports info and capabilities", () => {
    const info = addon.nativeInfo();
    expect(info.apiVersion).toBe(NATIVE_API_VERSION);
    expect(info.version).toMatch(/^\d+\.\d+\.\d+/);
    const reported = addon.nativeCapabilities();
    for (const name of NATIVE_MODULE_NAMES) {
      expect(typeof reported[name]).toBe("boolean");
      expect(state.capabilities[name]).toBe(reported[name]);
    }
    if (process.platform === "darwin" || process.platform === "linux") {
      expect(Object.values(state.capabilities).every(Boolean)).toBe(true);
    }
  });

  it("exports only what the TypeScript types describe", () => {
    expect(Object.keys(addon).filter((key) => !KNOWN_EXPORTS.has(key))).toEqual(
      [],
    );
  });

  it("MX_NATIVE_DISABLE turns one module off", () => {
    const env = { MX_NATIVE_DISABLE: "files" };
    expect(loadNativeModule("files", { env, fresh: true })).toBeNull();
    expect(loadNativeModule("db", { env, fresh: true })).not.toBeNull();
  });

  it.skipIf(!state.capabilities.cwd)("cwd: scans process cwds", async () => {
    const own = addon
      .cwdListProcesses()
      .find((entry) => entry.pid === process.pid);
    expect(own?.cwd).toBe(await realpath(process.cwd()));
    const dir = join(scratch, "cwd");
    await mkdir(dir);
    const child = spawn(
      process.execPath,
      ["-e", "setTimeout(() => {}, 10000)"],
      {
        cwd: dir,
        stdio: "ignore",
      },
    );
    try {
      await new Promise((resolve) => child.once("spawn", resolve));
      const found = await addon.cwdProcessesUnder([dir]);
      expect(found.map((entry) => entry.pid)).toContain(child.pid);
      expect(await addon.cwdProcessesUnder([join(scratch, "nobody")])).toEqual(
        [],
      );
      const inspected = await addon.cwdInspectProcesses(
        [child.pid!, process.pid],
        dir,
      );
      if (addon.cwdInspectSupported()) {
        expect(inspected).toEqual([
          { pid: child.pid, inspected: true, matched: true },
          { pid: process.pid, inspected: true, matched: false },
        ]);
      } else {
        expect(inspected.every((entry) => !entry.inspected)).toBe(true);
      }
    } finally {
      child.kill("SIGKILL");
    }
  });

  it("watcher: backend and gitignore matcher", async () => {
    expect(addon.watcherBackend()).toMatch(/Watcher$/);
    const root = join(scratch, "watch");
    await mkdir(root);
    await writeFile(join(root, ".gitignore"), "*.log\nbuild/\n");
    const matcher = new addon.WatcherIgnoreMatcher(root);
    expect(
      matcher.isIgnored([
        "a.log",
        "src/a.ts",
        "build/",
        "build/x.js",
        ".git/HEAD",
      ]),
    ).toEqual([true, false, true, true, true]);
    await writeFile(join(root, ".gitignore"), "");
    matcher.invalidate();
    expect(matcher.isIgnored(["a.log"])).toEqual([false]);

    const batches: unknown[] = [];
    const subscription = addon.watcherSubscribe(
      root,
      { ignorePaths: [join(root, "skip")], ignoreSegments: [] },
      (batch) => batches.push(batch),
    );
    try {
      await new Promise((resolve) => setTimeout(resolve, 100));
      await writeFile(join(root, "seen.txt"), "x");
      await vi.waitFor(
        () =>
          expect(batches).toContainEqual({
            events: expect.arrayContaining([
              { path: join(root, "seen.txt"), type: "create" },
            ]),
          }),
        { timeout: 5_000 },
      );
    } finally {
      subscription.unsubscribe();
    }
    expect(() =>
      addon.watcherSubscribe(
        join(scratch, "missing-watch-root"),
        { ignorePaths: [], ignoreSegments: [] },
        () => undefined,
      ),
    ).toThrow();
  });

  it("files: list, fuzzy match, content search", async () => {
    const root = join(scratch, "files");
    await mkdir(join(root, "src", "components"), { recursive: true });
    await mkdir(join(root, "node_modules", "dep"), { recursive: true });
    await writeFile(join(root, ".gitignore"), "node_modules/\n");
    await writeFile(
      join(root, "src", "main.ts"),
      "const x = 1;\nexport const hello = x;\n",
    );
    await writeFile(join(root, "src", "components", "Button.tsx"), "hello\n");
    await writeFile(join(root, "node_modules", "dep", "index.js"), "hello\n");

    expect(addon.filesListPaths(root).sort()).toEqual([
      "src/components/Button.tsx",
      "src/main.ts",
    ]);
    expect(addon.filesListPaths(root, { limit: 1 })).toHaveLength(1);

    const candidates = [
      "src/main.ts",
      "src/components/Button.tsx",
      "README.md",
    ];
    const hits = addon.filesFuzzyMatch("btn", candidates, 10);
    expect(hits.map((hit) => hit.index)).toEqual([1]);
    expect(hits[0]?.positions).toHaveLength(3);
    expect(
      addon.filesFuzzyMatch("", candidates, 2).map((h) => h.index),
    ).toEqual([0, 1]);

    const matches = await addon.filesSearchContent(root, "hello");
    expect(matches.map((m) => `${m.path}:${m.lineNumber}`).sort()).toEqual([
      "src/components/Button.tsx:1",
      "src/main.ts:2",
    ]);
    await expect(addon.filesSearchContent(root, "(")).rejects.toThrow();

    const list = await addon.filesWalkPaths(root, {
      includeHidden: false,
      includeFiles: true,
      includeDirectories: true,
      excludeNames: ["node_modules"],
      ignoredPaths: [],
    });
    expect(list.slice(0, list.length)).toEqual([
      { kind: "directory", path: "src", name: "src" },
      { kind: "directory", path: "src/components", name: "components" },
      { kind: "file", path: "src/components/Button.tsx", name: "Button.tsx" },
      { kind: "file", path: "src/main.ts", name: "main.ts" },
    ]);
    expect(list.watching).toBe(false);
    expect(list.stale).toBe(false);
    expect(await list.candidates("btn", 5)).toEqual([2]);
    expect(list.pick([3, 0])).toEqual([
      { kind: "file", path: "src/main.ts", name: "main.ts" },
      { kind: "directory", path: "src", name: "src" },
    ]);
    expect(
      (await list.searchContent("HELLO", { caseInsensitive: true })).map(
        (m) => `${m.path}:${m.lineNumber}:${m.line}`,
      ),
    ).toEqual([
      "src/components/Button.tsx:1:hello",
      "src/main.ts:2:export const hello = x;",
    ]);
    list.close();
    expect(list.stale).toBe(true);
    expect(await addon.filesPathCandidates(candidates, "main", 5)).toEqual([0]);
    await expect(
      addon.filesWalkPaths(join(scratch, "missing"), {
        includeHidden: false,
        includeFiles: true,
        includeDirectories: false,
        excludeNames: [],
        ignoredPaths: [],
      }),
    ).rejects.toThrow(/^ENOENT: /);
  });

  it.skipIf(!state.capabilities.pty)("pty: vt100 mirror", () => {
    const Mirror = addon.TerminalMirror;
    expect(Mirror).toBeDefined();
    if (Mirror === undefined) return;
    const mirror = new Mirror(20, 4, 100);
    mirror.process(Buffer.from("\u001b]0;job\u0007hello\r\nworld"));
    expect(mirror.screenText()).toBe("hello\nworld");
    expect(mirror.tailText(1)).toBe("world");
    expect(mirror.title).toBe("job");
    const replay = new Mirror(20, 4);
    replay.process(mirror.snapshot(10));
    expect(replay.screenText()).toBe("hello\nworld");
  });

  it("git: HEAD and rev-parse in-process", async () => {
    const root = join(scratch, "repo");
    await mkdir(join(root, "sub"), { recursive: true });
    const git = (...args: string[]) =>
      execFileSync("git", args, {
        cwd: root,
        encoding: "utf8",
        env: {
          ...process.env,
          GIT_CONFIG_GLOBAL: "/dev/null",
          GIT_CONFIG_NOSYSTEM: "1",
          GIT_AUTHOR_NAME: "t",
          GIT_AUTHOR_EMAIL: "t@example.com",
          GIT_COMMITTER_NAME: "t",
          GIT_COMMITTER_EMAIL: "t@example.com",
        },
      }).trim();
    git("init", "-q", "-b", "main");
    expect(addon.gitHeadInfo(root)).toMatchObject({
      branch: "main",
      detached: false,
    });
    expect(addon.gitHeadInfo(root).headOid).toBeUndefined();
    await writeFile(join(root, "a.txt"), "a\n");
    git("add", "a.txt");
    git("commit", "-q", "-m", "one");
    const head = git("rev-parse", "HEAD");
    const info = addon.gitHeadInfo(join(root, "sub"));
    expect(info).toMatchObject({
      headOid: head,
      branch: "main",
      detached: false,
    });
    expect(addon.gitRevParse(root, "main")).toBe(head);
    expect(addon.gitRevParse(root, "missing-branch")).toBeNull();
    if (addon.gitToplevel !== undefined) {
      expect(await realpath(addon.gitToplevel(join(root, "sub")))).toBe(root);
    }
    expect(() => addon.gitHeadInfo(join(scratch, "not-a-repo-dir"))).toThrow();
  });

  it("db: writer plus reader pool", () => {
    const db = addon.NativeDb.open(join(scratch, "t.db"), { readers: 2 });
    expect(addon.dbSqliteVersion()).toMatch(/^3\./);
    expect(db.readerCount).toBe(2);
    db.executeBatch(
      "PRAGMA journal_mode=WAL; CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, ok INTEGER)",
    );
    expect(db.run("INSERT INTO t (name, ok) VALUES (?, ?)", ["a", true])).toBe(
      1,
    );
    expect(db.run("INSERT INTO t (name, ok) VALUES (?, ?)", ["b", null])).toBe(
      1,
    );
    expect(JSON.parse(db.queryJson("SELECT * FROM t ORDER BY id"))).toEqual([
      { id: 1, name: "a", ok: 1 },
      { id: 2, name: "b", ok: null },
    ]);
    expect(() => db.queryJson("SELECT nope FROM t")).toThrow();
    db.close();
    expect(db.readerCount).toBe(0);
    expect(() => db.queryJson("SELECT 1")).toThrow(/closed/);
  });

  it("timeline: incremental fold", () => {
    const fold = new addon.TimelineFold();
    expect(
      fold.apply(
        JSON.stringify([
          { id: "a", t: 1 },
          { id: "b", t: 1 },
        ]),
      ),
    ).toEqual({
      upsertIds: ["a", "b"],
      changedIds: [],
      removedIds: [],
      orderChanged: false,
    });
    expect(
      fold.apply(
        JSON.stringify([{ id: "b", t: 2 }, { id: "a", t: 1 }, { id: "c" }]),
      ),
    ).toEqual({
      upsertIds: ["c"],
      changedIds: ["b"],
      removedIds: [],
      orderChanged: true,
    });
    expect(fold.rowCount).toBe(3);
    expect(() => fold.apply("[{}]")).toThrow();
    fold.reset();
    expect(fold.rowCount).toBe(0);
  });
});
