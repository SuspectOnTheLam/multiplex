import { execFileSync, spawnSync } from "node:child_process";
import { mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import {
  getNativeState,
  nativeGitReadEligible,
  nativeGitReadStats,
  readGitNative,
} from "../src/index.js";

const state = getNativeState({ fresh: true });
const GIT_ENV = {
  ...process.env,
  GIT_CONFIG_GLOBAL: "/dev/null",
  GIT_CONFIG_NOSYSTEM: "1",
  GIT_AUTHOR_NAME: "t",
  GIT_AUTHOR_EMAIL: "t@example.com",
  GIT_COMMITTER_NAME: "t",
  GIT_COMMITTER_EMAIL: "t@example.com",
};
let root = "";

function git(...args: string[]): string {
  return execFileSync("git", args, {
    cwd: root,
    env: GIT_ENV,
    encoding: "utf8",
  });
}

beforeAll(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "mx-native-git-")));
  git("init", "-q", "-b", "main");
  await writeFile(join(root, "a.txt"), "a\n");
  git("add", "a.txt");
  git("commit", "-q", "-m", "one");
  git("branch", "feature");
  git("update-ref", "refs/remotes/origin/main", "HEAD");
  git("symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main");
});

afterAll(async () => {
  await rm(root, { force: true, recursive: true });
});

describe("nativeGitReadEligible", () => {
  const cwd = "/repo";
  it("accepts the read-only subcommands with a neutral environment", () => {
    expect(
      nativeGitReadEligible(["rev-parse", "HEAD"], { cwd, processEnv: {} }),
    ).toBe(true);
    expect(
      nativeGitReadEligible(["merge-base", "a", "b"], {
        cwd,
        processEnv: { GIT_OPTIONAL_LOCKS: "0" },
        env: {
          GIT_CONFIG_COUNT: "1",
          GIT_CONFIG_KEY_0: "color.ui",
          GIT_CONFIG_VALUE_0: "never",
        },
      }),
    ).toBe(true);
  });

  it("refuses other subcommands, relative paths and repository overrides", () => {
    expect(nativeGitReadEligible(["status"], { cwd, processEnv: {} })).toBe(
      false,
    );
    expect(
      nativeGitReadEligible(["diff", "HEAD"], { cwd, processEnv: {} }),
    ).toBe(false);
    expect(
      nativeGitReadEligible(["rev-parse", "HEAD"], {
        cwd: "repo",
        processEnv: {},
      }),
    ).toBe(false);
    expect(
      nativeGitReadEligible(["rev-parse", "HEAD"], {
        cwd: undefined,
        processEnv: {},
      }),
    ).toBe(false);
    for (const key of [
      "GIT_DIR",
      "GIT_WORK_TREE",
      "GIT_INDEX_FILE",
      "GIT_COMMON_DIR",
      "GIT_OBJECT_DIRECTORY",
      "GIT_CEILING_DIRECTORIES",
      "GIT_NAMESPACE",
      "GIT_CONFIG_PARAMETERS",
      "GIT_CONFIG_GLOBAL",
    ]) {
      expect(
        nativeGitReadEligible(["rev-parse", "HEAD"], {
          cwd,
          processEnv: { [key]: "x" },
        }),
      ).toBe(false);
      expect(
        nativeGitReadEligible(["rev-parse", "HEAD"], {
          cwd,
          processEnv: {},
          env: { [key]: "x" },
        }),
      ).toBe(false);
    }
    expect(
      nativeGitReadEligible(["rev-parse", "--show-toplevel"], {
        cwd,
        processEnv: {},
        env: {
          GIT_CONFIG_COUNT: "1",
          GIT_CONFIG_KEY_0: "core.worktree",
          GIT_CONFIG_VALUE_0: "/x",
        },
      }),
    ).toBe(false);
  });

  it("answers hash-object only for the empty tree on empty input", () => {
    const args = ["hash-object", "-t", "tree", "--stdin"];
    expect(
      nativeGitReadEligible(args, { cwd, processEnv: {}, input: "" }),
    ).toBe(true);
    expect(
      nativeGitReadEligible(args, { cwd, processEnv: {}, input: "x" }),
    ).toBe(false);
    expect(nativeGitReadEligible(args, { cwd, processEnv: {} })).toBe(false);
  });
});

describe("readGitNative", () => {
  it("returns null with MX_NATIVE=0 semantics when the addon is unavailable", async () => {
    if (state.addon !== null) return;
    expect(
      await readGitNative(["rev-parse", "HEAD"], { cwd: root }),
    ).toBeNull();
  });

  it.skipIf(state.addon === null || !state.capabilities.git)(
    "matches the git CLI byte for byte",
    async () => {
      const before = nativeGitReadStats();
      const head = git("rev-parse", "HEAD").trim();
      const argvs = [
        [
          "rev-parse",
          "--is-inside-work-tree",
          "--is-bare-repository",
          "--git-dir",
          "--absolute-git-dir",
          "--git-common-dir",
        ],
        ["rev-parse", "--verify", "HEAD"],
        [
          "rev-parse",
          "--verify",
          "--end-of-options",
          "refs/remotes/origin/main^{commit}",
        ],
        ["symbolic-ref", "--quiet", "--short", "HEAD"],
        ["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
        ["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        [
          "for-each-ref",
          "--format=%(refname:short)%09%(symref)",
          "refs/remotes",
        ],
        ["show-ref", "--verify", "--quiet", "refs/heads/feature"],
        ["show-ref", "--verify", "--quiet", "refs/heads/missing"],
        ["merge-base", head, git("rev-parse", "feature").trim()],
        ["hash-object", "-t", "tree", "--stdin"],
      ];
      for (const args of argvs) {
        const input = args[0] === "hash-object" ? "" : undefined;
        const native = await readGitNative(args, {
          cwd: root,
          processEnv: {},
          ...(input === undefined ? {} : { input }),
        });
        const cli = spawnSync("git", args, {
          cwd: root,
          env: GIT_ENV,
          encoding: "utf8",
          input: input ?? "",
        });
        expect(native, args.join(" ")).toEqual({
          stdout: cli.stdout,
          exitCode: cli.status,
        });
      }
      expect(nativeGitReadStats().answered - before.answered).toBe(
        argvs.length,
      );
      expect(
        await readGitNative(["rev-parse", "--verify", "main^{commit}"], {
          cwd: root,
          processEnv: {},
        }),
      ).toBeNull();
    },
  );
});
