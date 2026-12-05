import type { BbPluginApi } from "@get-bb/plugin-sdk";
import { workspaceHostContract, workspaceRpcContract } from "./contract.js";

const PORTS_TIMEOUT_MS = 10_000;

export default function workspacePlugin(bb: BbPluginApi): void {
  const host = bb.hosts.experimental_client({
    contract: workspaceHostContract,
  });
  bb.rpc.register(workspaceRpcContract, {
    async listeningPorts({ hostId, paths }) {
      return host.call(
        "listeningPorts",
        { paths },
        { hostId, timeoutMs: PORTS_TIMEOUT_MS },
      );
    },
  });
}
