import { execFileSync } from "node:child_process";
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { experimental_createHostEntryHarness } from "@get-bb/plugin-sdk/testing/host";
import type { ExperimentalHostWatchListener } from "@get-bb/plugin-sdk";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { createCheckpointsHostEntry } from "./host.js";

let scratch = "";
let repo = "";

function sh(cwd: string, ...args: string[]): string {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Test",
      GIT_AUTHOR_EMAIL: "test@example.invalid",
      GIT_COMMITTER_NAME: "Test",
      GIT_COMMITTER_EMAIL: "test@example.invalid",
    },
  });
}

beforeEach(() => {
  scratch = realpathSync(
    mkdtempSync(path.join(tmpdir(), "mx-checkpoints-host-")),
  );
  mkdirSync(path.join(scratch, ".tmp"));
  repo = path.join(scratch, "repo");
  mkdirSync(repo);
  sh(repo, "init", "-q", "-b", "main");
  writeFileSync(path.join(repo, "a.txt"), "a\n");
  sh(repo, "add", "-A");
  sh(repo, "commit", "-q", "-m", "init");
});

afterEach(() => {
  rmSync(scratch, { recursive: true, force: true });
});

describe("host entry", () => {
  const paths = () => ({
    dataDir: path.join(scratch, ".data"),
    tempDir: path.join(scratch, ".tmp"),
  });

  it("snapshots from a folder inside the repository and rejects refs outside its namespace", async () => {
    mkdirSync(path.join(repo, "sub"));
    const harness = experimental_createHostEntryHarness(
      createCheckpointsHostEntry(),
      { experimental_paths: paths() },
    );
    const result = await harness.experimental_call("snapshot", {
      root: path.join(repo, "sub"),
      ref: "refs/multiplex/checkpoints/t/1/start",
      message: "m",
    });
    expect(result.commit).toMatch(/^[0-9a-f]{40}$/u);
    await expect(
      harness.experimental_call("snapshot", {
        root: repo,
        ref: "refs/heads/main",
        message: "m",
      }),
    ).rejects.toThrow();
    await harness.experimental_dispose();
  });

  it("refuses to restore a commit the repository does not have", async () => {
    const harness = experimental_createHostEntryHarness(
      createCheckpointsHostEntry(),
      { experimental_paths: paths() },
    );
    const current = await harness.experimental_call("snapshot", {
      root: repo,
      ref: "refs/multiplex/checkpoints/t/1/end",
      message: "m",
    });
    await expect(
      harness.experimental_call("restore", {
        root: repo,
        target: "0".repeat(40),
        current: current.commit,
        deletions: "all",
      }),
    ).rejects.toThrow(/not in the workspace's repository/u);
    await harness.experimental_dispose();
  });

  it("watches the workspace while spotlight runs and signals each sync", async () => {
    const workspace = path.join(scratch, "ws");
    sh(repo, "worktree", "add", "-q", "-b", "feature", workspace, "main");
    const root = realpathSync(workspace);
    const listeners: ExperimentalHostWatchListener[] = [];
    let disposed = 0;
    const harness = experimental_createHostEntryHarness(
      createCheckpointsHostEntry(),
      {
        experimental_paths: paths(),
        experimental_watch: (_options, listener) => {
          listeners.push(listener);
          return {
            async dispose() {
              disposed += 1;
            },
          };
        },
      },
    );
    await harness.experimental_call("spotlightStart", { workspaceRoot: root });
    expect(listeners).toHaveLength(1);
    writeFileSync(path.join(root, "a.txt"), "changed\n");
    await listeners[0]?.({
      kind: "changed",
      changes: [{ path: path.join(root, "a.txt"), type: "update" }],
    });
    await expect
      .poll(
        () =>
          readFileSync(path.join(repo, "a.txt"), "utf8").replace(
            /\r\n/gu,
            "\n",
          ),
        { timeout: 15_000 },
      )
      .toBe("changed\n");
    await expect
      .poll(() => harness.experimental_getSignals().length, {
        timeout: 15_000,
      })
      .toBeGreaterThanOrEqual(2);
    expect(harness.experimental_getSignals()[0]).toEqual({
      signal: "spotlightChanged",
      payload: { workspaceRoot: root },
    });
    await harness.experimental_call("spotlightStop", { workspaceRoot: root });
    expect(disposed).toBe(1);
    await harness.experimental_dispose();
  });
});
