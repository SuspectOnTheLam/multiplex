import { experimental_BbHttpError, type BbPluginApi } from "@get-bb/plugin-sdk";
import {
  FILES_CHANGED_CHANNEL,
  filesHostContract,
  filesHostSignals,
  filesRpcContract,
} from "./contract.js";
import { SHOW_ARTIFACTS_SETTING, SHOW_FILES_SETTING } from "./settings.js";

const SEARCH_TIMEOUT_MS = 30_000;
const LIST_TIMEOUT_MS = 20_000;
const SMALL_TIMEOUT_MS = 10_000;

export interface WorkspaceLocation {
  hostId: string;
  root: string;
}

export default function filesPlugin(bb: BbPluginApi): void {
  bb.settings.define({
    [SHOW_FILES_SETTING]: {
      type: "boolean",
      label: "Show the All files tab",
      description:
        "Add an All files tab to the side panel of every chat with a workspace: every file in the worktree, with changed and untracked files marked.",
      default: true,
    },
    [SHOW_ARTIFACTS_SETTING]: {
      type: "boolean",
      label: "Show the Artifacts tab",
      description:
        "Add an Artifacts tab to the side panel: files the workspace's chats saved, plus anything in .multiplex/artifacts.",
      default: true,
    },
  });

  const host = bb.hosts.experimental_client({
    contract: filesHostContract,
    experimental_signals: filesHostSignals,
  });

  host.experimental_onSignal("changed", (event) => {
    bb.realtime.publish(FILES_CHANGED_CHANNEL, {
      hostId: event.hostId,
      root: event.payload.root,
      rescan: event.payload.rescan,
    });
  });

  async function locate(environmentId: string): Promise<WorkspaceLocation> {
    let environment;
    try {
      environment = await bb.sdk.environments.get({ environmentId });
    } catch (error) {
      if (error instanceof experimental_BbHttpError && error.status === 404) {
        throw new Error("This workspace no longer exists.");
      }
      throw error;
    }
    if (environment.lifecycle.phase !== "active") {
      throw new Error(
        "This workspace is archived, so its files are no longer on disk.",
      );
    }
    const root = environment.path;
    if (root === null || root.length === 0) {
      throw new Error("This workspace has no folder yet.");
    }
    return { hostId: environment.hostId, root };
  }

  bb.rpc.register(filesRpcContract, {
    async search({ environmentId, ...options }, context) {
      const { hostId, root } = await locate(environmentId);
      return host.call(
        "search",
        { ...options, root },
        {
          hostId,
          timeoutMs: SEARCH_TIMEOUT_MS,
          signal: context.experimental_signal,
        },
      );
    },
    async listFiles({ environmentId, includeIgnored }, context) {
      const { hostId, root } = await locate(environmentId);
      return host.call(
        "listFiles",
        { root, includeIgnored },
        {
          hostId,
          timeoutMs: LIST_TIMEOUT_MS,
          signal: context.experimental_signal,
        },
      );
    },
    async listDirectory({ environmentId, path }, context) {
      const { hostId, root } = await locate(environmentId);
      return host.call(
        "listDirectory",
        { root, path },
        {
          hostId,
          timeoutMs: SMALL_TIMEOUT_MS,
          signal: context.experimental_signal,
        },
      );
    },
    async watch({ environmentId }) {
      const { hostId, root } = await locate(environmentId);
      return host.call(
        "watch",
        { root },
        { hostId, timeoutMs: SMALL_TIMEOUT_MS },
      );
    },
  });
}
