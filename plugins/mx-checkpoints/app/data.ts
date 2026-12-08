import {
  experimental_useProviders as useProviders,
  experimental_useRpcQuery as useRpcQuery,
  experimental_useThread as useThread,
} from "@get-bb/plugin-sdk/app";
import { checkpointsRpcContract, type CheckpointView } from "../contract.js";
import type { ForkSupport } from "./model.js";

const EMPTY: readonly CheckpointView[] = [];
const NO_FORK: ForkSupport = { fork: false, rewind: false };

export function useCheckpointList(threadId: string, enabled = true) {
  const query = useRpcQuery({
    contract: checkpointsRpcContract,
    method: "list",
    input: { threadId },
    enabled,
  });
  return {
    checkpoints: query.data?.checkpoints ?? EMPTY,
    restores: query.data?.restores ?? [],
    isLoading: query.isLoading,
    error: query.error,
  };
}

export function useForkSupport(threadId: string): ForkSupport {
  const { thread } = useThread(threadId);
  const { providers } = useProviders();
  if (thread === null || thread.archivedAt !== null) return NO_FORK;
  const provider = providers.find((entry) => entry.id === thread.providerId);
  if (provider === undefined) return NO_FORK;
  return {
    fork: provider.capabilities.supportsFork,
    rewind: provider.capabilities.supportsSessionRewind,
  };
}
