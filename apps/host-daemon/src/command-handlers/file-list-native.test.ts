import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fuzzyMatchPaths } from "@bb/fuzzy-match";
import { initRepo } from "@bb/test-helpers";
import {
  getNativeState,
  walkNativePaths,
  type MxBbNativeAddon,
} from "@multiplex/native";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { listWorkspacePaths } from "./file-list.js";
import { listHostPaths } from "./host-files.js";

const state = getNativeState();
const native = state.capabilities.files
  ? (state.addon as MxBbNativeAddon)
  : null;

const EXCLUDE_NAMES = [
  "node_modules",
  ".pnpm-store",
  ".claude/worktrees",
  ".venv",
  "__pycache__",
  ".DS_Store",
];

let scratch = "";

beforeAll(async () => {
  scratch = await fs.realpath(
    await fs.mkdtemp(path.join(os.tmpdir(), "mx-file-list-native-")),
  );
});

afterAll(async () => {
  await fs.rm(scratch, { recursive: true, force: true });
});

async function write(root: string, file: string, content = "x") {
  await fs.mkdir(path.dirname(path.join(root, file)), { recursive: true });
  await fs.writeFile(path.join(root, file), content);
}

function mulberry32(seed: number): () => number {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const WORDS = [
  "src",
  "vs",
  "base",
  "common",
  "browser",
  "editor",
  "contrib",
  "chat",
  "agentHost",
  "workbench",
  "test",
  "node",
  "electron-main",
  "uriIdentity",
  "strings",
  "PromptBox",
  "README",
  "index",
  "mainThreadNotebook",
  "terminal",
  "Session",
  "util",
  "i18n",
  "v2",
  "a",
  "x_y",
  "lib",
  "extensions",
  "git",
  "worktree",
];
const EXTENSIONS = [".ts", ".tsx", ".md", ".json", ".test.ts", "", ".d.ts"];

function corpus(seed: number, count: number): string[] {
  const random = mulberry32(seed);
  const pick = <T>(values: readonly T[]) =>
    values[Math.floor(random() * values.length)]!;
  const paths = new Set<string>();
  while (paths.size < count) {
    const depth = 1 + Math.floor(random() * 6);
    const segments = Array.from({ length: depth }, () => {
      const word = pick(WORDS);
      return random() < 0.2 ? `${word}${pick(WORDS)}` : word;
    });
    const leaf = `${pick(WORDS)}${random() < 0.3 ? pick(WORDS) : ""}${pick(EXTENSIONS)}`;
    paths.add([...segments, leaf].join("/"));
  }
  const list = [...paths];
  list.push("src/vs/base/common/naïve.ts", "docs/Ünïcödé/readme.md");
  list.push("src\\windows\\style\\path.ts", "src/vs/base/common/strings.ts");
  list.push("src/vs/base/common/strings.ts");
  return list;
}

function queriesFor(paths: readonly string[], seed: number): string[] {
  const random = mulberry32(seed);
  const queries = new Set<string>([
    "src/",
    "src/vs/",
    "SRC/vs",
    "vs/base/common/",
    "base/common/strings",
    "Base/Common",
    "/",
    "//",
    "a",
    "A",
    "ts",
    ".ts",
    "test.ts",
    "README",
    "readme",
    "PromptBox",
    "promptbox",
    "agentH",
    "chat/agentHost",
    "x/y/z",
    "a/b/c/d/e/f/g/h/i",
    "a/b/c/d/e/f/g/h/i/j",
    "src\\vs",
    "uriIde",
    "naive",
    "zzz",
    "i18n",
    "v2",
  ]);
  while (queries.size < 120) {
    const source = paths[Math.floor(random() * paths.length)]!;
    const start = Math.floor(random() * source.length);
    const length = 1 + Math.floor(random() * 12);
    const slice = source.slice(start, start + length);
    const roll = random();
    if (roll < 0.3) {
      queries.add(slice);
    } else if (roll < 0.6) {
      queries.add(
        [...slice].filter(() => random() < 0.6).join("") || slice.slice(0, 1),
      );
    } else if (roll < 0.8) {
      queries.add(slice.toUpperCase());
    } else {
      const segments = source.split("/");
      queries.add(
        segments
          .slice(Math.floor(random() * segments.length))
          .map((segment) => segment.slice(0, 1 + Math.floor(random() * 4)))
          .join("/"),
      );
    }
  }
  return [...queries].filter((query) => query.length > 0);
}

it("loads the native file index when MX_NATIVE_REQUIRE=1", () => {
  if (process.env.MX_NATIVE_REQUIRE === "1") {
    expect(state.error).toBeNull();
    expect(native).not.toBeNull();
  }
});

describe.skipIf(native === null || process.platform === "win32")(
  "native file index",
  () => {
    const addon = native!;

    it("walks the same entries in the same order as the JS walk", async () => {
      const root = path.join(scratch, "walk");
      await fs.mkdir(root, { recursive: true });
      await initRepo(root, { commit: false });
      for (const file of [
        "b.txt",
        "B.txt",
        "a/z.ts",
        "a/A.ts",
        "a/_.ts",
        "Zeta/one.md",
        "_under/x",
        ".hidden/inner.txt",
        ".env",
        "node_modules/pkg/index.js",
        "sub/node_modules/pkg/index.js",
        ".claude/worktrees/w1/file.ts",
        ".claude/settings.json",
        "ignored-dir/deep/file.js",
        "keep/ignored.log",
        "keep/kept.txt",
        "ünïcödé/naïve.ts",
        "space name/file with space.txt",
        "deep/a/b/c/d/e/f.txt",
      ]) {
        await write(root, file);
      }
      await write(root, ".gitignore", "ignored-dir/\n*.log\n");
      await fs.symlink(path.join(root, "a"), path.join(root, "link-dir"));
      await fs.symlink(path.join(root, "b.txt"), path.join(root, "link-file"));
      for (const includeHidden of [true, false]) {
        for (const respectGitIgnore of [true, false]) {
          for (const [includeFiles, includeDirectories] of [
            [true, false],
            [false, true],
            [true, true],
          ] as const) {
            const args = {
              root,
              includeHidden,
              respectGitIgnore,
              includeFiles,
              includeDirectories,
              excludeNames: EXCLUDE_NAMES,
            };
            const expected = await listWorkspacePaths(args);
            const ignoredPaths = respectGitIgnore
              ? ["ignored-dir", "keep/ignored.log"]
              : [];
            const list = await walkNativePaths(addon, root, {
              includeHidden,
              includeFiles,
              includeDirectories,
              excludeNames: EXCLUDE_NAMES,
              ignoredPaths,
            });
            expect(list.slice(0, list.length)).toEqual(expected);
            for (const maxPaths of [0, 1, 3, 7]) {
              const limited = await walkNativePaths(addon, root, {
                includeHidden,
                includeFiles,
                includeDirectories,
                excludeNames: EXCLUDE_NAMES,
                ignoredPaths,
                maxPaths,
              });
              expect(limited.slice(0, limited.length)).toEqual(
                expected.slice(0, maxPaths),
              );
            }
          }
        }
      }
    });

    it("rejects a missing root with a Node-style ENOENT error", async () => {
      await expect(
        walkNativePaths(addon, path.join(scratch, "missing"), {
          includeHidden: true,
          includeFiles: true,
          includeDirectories: false,
          excludeNames: [],
          ignoredPaths: [],
        }),
      ).rejects.toMatchObject({ code: "ENOENT" });
    });

    it("keeps exactly the fuzzyMatchPaths results on a generated corpus", async () => {
      const paths = corpus(7, 3_000);
      const queries = queriesFor(paths, 11);
      let compared = 0;
      for (const query of queries) {
        for (const limit of [1, 51]) {
          const expected = fuzzyMatchPaths({
            items: paths,
            query,
            getPath: (item) => item,
            limit,
          });
          const candidates = await addon.filesPathCandidates(
            paths,
            query,
            limit,
          );
          if (candidates === null) continue;
          const actual = fuzzyMatchPaths({
            items: candidates.map((index) => paths[index]!),
            query,
            getPath: (item) => item,
            limit,
          });
          expect({ query, limit, results: actual }).toEqual({
            query,
            limit,
            results: expected,
          });
          compared += 1;
        }
      }
      expect(compared).toBeGreaterThan(200);
    }, 120_000);

    it("returns null for queries only the JS ranking handles", async () => {
      expect(
        await addon.filesPathCandidates(["naïve.ts"], "naï", 5),
      ).toBeNull();
      expect(await addon.filesPathCandidates(["a.ts"], "", 5)).toBeNull();
      expect(await addon.filesPathCandidates(["a.ts"], "a", 0)).toEqual([]);
    });

    it.skipIf(process.platform !== "darwin")(
      "marks a watched walk stale only for changes that can change it",
      async () => {
        const root = path.join(scratch, "watched");
        await write(root, "src/a.ts");
        await new Promise((resolve) => setTimeout(resolve, 500));
        const list = await walkNativePaths(addon, root, {
          includeHidden: false,
          includeFiles: true,
          includeDirectories: false,
          excludeNames: EXCLUDE_NAMES,
          ignoredPaths: ["build"],
          watch: true,
        });
        try {
          expect(list.watching).toBe(true);
          await new Promise((resolve) => setTimeout(resolve, 200));
          await write(root, "node_modules/pkg/index.js");
          await write(root, ".hidden/file.txt");
          await write(root, "build/out.js");
          await new Promise((resolve) => setTimeout(resolve, 500));
          expect(list.stale).toBe(false);
          await write(root, "src/b.ts");
          await vi.waitFor(() => expect(list.stale).toBe(true), {
            timeout: 5_000,
          });
        } finally {
          list.close();
        }
      },
    );

    it.skipIf(process.platform !== "darwin")(
      "serves repeated searches from the watched index and sees new files",
      async () => {
        const root = path.join(scratch, "served");
        await fs.mkdir(root, { recursive: true });
        await initRepo(root, { commit: false });
        await write(root, "src/alpha.ts");
        const search = async (query: string) =>
          (
            await listHostPaths(
              {
                type: "host.list_paths",
                rootPaths: [root],
                followRootSymlink: false,
                limit: 10,
                includeFiles: true,
                includeDirectories: false,
                includeHidden: true,
                respectGitIgnore: true,
                excludeNames: EXCLUDE_NAMES,
                query,
              },
              new AbortController().signal,
            )
          ).paths.map((entry) => entry.path);
        expect(await search("alpha")).toEqual(["src/alpha.ts"]);
        expect(await search("beta")).toEqual([]);
        await write(root, "src/beta.ts");
        await vi.waitFor(
          async () => expect(await search("beta")).toEqual(["src/beta.ts"]),
          { timeout: 5_000 },
        );
      },
    );
  },
);
