import { createFakePluginHost } from "@get-bb/plugin-sdk/testing";
import { describe, expect, it } from "vitest";
import plugin from "./server.js";

describe("workspace server", () => {
  it("forwards listeningPorts to the workspace's machine", async () => {
    const host = createFakePluginHost({
      experimental_callHostRpc: () => ({
        supported: true,
        ports: [
          {
            port: 3000,
            address: "*",
            pid: 42,
            command: "node",
            path: "/w/env-a",
          },
        ],
      }),
    });
    plugin(host.bb);
    await expect(
      host.harness.callRpc("listeningPorts", {
        hostId: "host-1",
        paths: ["/w/env-a"],
      }),
    ).resolves.toEqual({
      supported: true,
      ports: [
        {
          port: 3000,
          address: "*",
          pid: 42,
          command: "node",
          path: "/w/env-a",
        },
      ],
    });
    expect(host.harness.experimental_hostRpcCalls).toMatchObject([
      {
        method: "listeningPorts",
        input: { paths: ["/w/env-a"] },
        hostId: "host-1",
      },
    ]);
  });

  it("rejects a request without paths", async () => {
    const host = createFakePluginHost({});
    plugin(host.bb);
    await expect(
      host.harness.callRpc("listeningPorts", { hostId: "host-1", paths: [] }),
    ).rejects.toThrow();
  });
});
