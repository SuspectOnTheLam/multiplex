import { experimental_useRpcQuery as useRpcQuery } from "@get-bb/plugin-sdk/app";
import { checkpointsRpcContract, type CheckpointView } from "../contract.js";

const EMPTY: readonly CheckpointView[] = [];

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
