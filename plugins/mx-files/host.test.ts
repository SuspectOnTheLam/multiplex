import { experimental_createHostEntryHarness } from "@get-bb/plugin-sdk/testing/host";
import type { ExperimentalHostWatchListener } from "@get-bb/plugin-sdk/host";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { createFilesHostEntry, type FilesHostDependencies } from "./host.js";

function deps(
  overrides: Partial<FilesHostDependencies> = {},
): FilesHostDependencies {
  return {
    hasTool: () => false,
    runLines: async () => ({ code: 0, stderr: "", stopped: false }),
    capture: async () => ({
      code: 0,
      stdout: "",
      stderr: "",
      truncated: false,
    }),
    now: () => 0,
    ...overrides,
  };
}

describe("files host entry", () => {
  it("refuses a relative workspace path", async () => {
    const harness = experimental_createHostEntryHarness(
      createFilesHostEntry(deps()),
    );
    await expect(
      harness.experimental_call("listDirectory", {
        root: "relative",
        path: "",
      }),
    ).rejects.toThrow(/absolute/);
  });

  it("lists files through git when it is installed", async () => {
    const harness = experimental_createHostEntryHarness(
      createFilesHostEntry(
        deps({
          hasTool: (command) => command === "git",
          capture: async () => ({
            code: 0,
            stdout: "H a.ts\0? b.ts\0",
            stderr: "",
            truncated: false,
          }),
        }),
      ),
    );
    await expect(
      harness.experimental_call("listFiles", {
        root: "/w",
        includeIgnored: false,
      }),
    ).resolves.toEqual({
      git: true,
      files: ["a.ts", "b.ts"],
      changes: { "b.ts": "untracked" },
      ignored: [],
      truncated: false,
    });
  });

  it("watches a workspace and signals changes", async () => {
    const root = path.resolve("/w");
    const listeners: ExperimentalHostWatchListener[] = [];
    const harness = experimental_createHostEntryHarness(
      createFilesHostEntry(deps()),
      {
        experimental_watch: (options, listener) => {
          expect(options).toMatchObject({
            rootPath: root,
            ignoredPaths: [".git", "node_modules"],
          });
          listeners.push(listener);
          return { dispose: async () => undefined };
        },
      },
    );
    await expect(harness.experimental_call("watch", { root })).resolves.toEqual(
      {
        watching: true,
        message: null,
      },
    );
    await listeners[0]?.({
      kind: "changed",
      changes: [{ path: path.join(root, "a.ts"), type: "create" }],
    });
    await expect
      .poll(() => harness.experimental_getSignals())
      .toEqual([{ signal: "changed", payload: { root, rescan: false } }]);
    await harness.experimental_dispose();
  });
});
