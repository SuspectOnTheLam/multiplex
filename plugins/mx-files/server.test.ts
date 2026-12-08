import { createFakePluginHost } from "@get-bb/plugin-sdk/testing";
import { describe, expect, it } from "vitest";
import plugin from "./server.js";

function environment(phase = "active", path: string | null = "/w/env-a") {
  return {
    id: "env-a",
    hostId: "host-1",
    path,
    lifecycle: { phase, retireAt: null, teardown: null },
  };
}

const searchResult = {
  engine: "git-grep",
  files: [],
  matchCount: 0,
  truncated: false,
  error: null,
  durationMs: 1,
};

const searchInput = {
  environmentId: "env-a",
  query: "hello",
  caseSensitive: false,
  wholeWord: false,
  regex: false,
  include: [],
  exclude: [],
  includeIgnored: false,
};

describe("files server", () => {
  it("defines the tab settings", () => {
    const host = createFakePluginHost({});
    plugin(host.bb);
    expect(host.harness.registrations.settingsDescriptors).toMatchObject({
      showArtifactsTab: { type: "boolean", default: true },
      showFilesTab: { type: "boolean", default: true },
    });
  });

  it("runs a search on the workspace's machine in its folder", async () => {
    const host = createFakePluginHost({
      sdk: { environments: { get: async () => environment() } },
      experimental_callHostRpc: () => searchResult,
    });
    plugin(host.bb);
    await expect(host.harness.callRpc("search", searchInput)).resolves.toEqual(
      searchResult,
    );
    expect(host.harness.experimental_hostRpcCalls).toMatchObject([
      {
        method: "search",
        hostId: "host-1",
        input: { root: "/w/env-a", query: "hello" },
      },
    ]);
  });

  it("refuses archived workspaces with a readable message", async () => {
    const host = createFakePluginHost({
      sdk: { environments: { get: async () => environment("destroyed") } },
      experimental_callHostRpc: () => searchResult,
    });
    plugin(host.bb);
    await expect(host.harness.callRpc("search", searchInput)).rejects.toThrow(
      /archived/,
    );
    expect(host.harness.experimental_hostRpcCalls).toEqual([]);
  });

  it("publishes host change signals to the app", async () => {
    const host = createFakePluginHost({});
    plugin(host.bb);
    await host.harness.experimental_emitHostSignal("host-1", "changed", {
      root: "/w/env-a",
      rescan: false,
    });
    expect(host.harness.realtimeSignals).toMatchObject([
      {
        channel: "files-changed",
        payload: { hostId: "host-1", root: "/w/env-a", rescan: false },
      },
    ]);
  });
});
