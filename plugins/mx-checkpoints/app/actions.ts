import type {
  ExperimentalMessageAction,
  ExperimentalMessageActionDataInput,
  ExperimentalMessageActionItemInput,
} from "@get-bb/plugin-sdk/app";
import type { CheckpointView } from "../contract.js";
import {
  forkRequest,
  requestConfirm,
  restoreRequest,
  rollbackRequest,
} from "./confirm.js";
import { useCheckpointList, useForkSupport } from "./data.js";
import {
  actionTurn,
  canForkTurn,
  CHECKPOINTS_TAB,
  type ForkSupport,
} from "./model.js";

export interface ActionData {
  checkpoints: readonly CheckpointView[];
  fork: ForkSupport;
}
type ItemInput = ExperimentalMessageActionItemInput<ActionData>;

export function useActionData({
  threadId,
}: ExperimentalMessageActionDataInput): ActionData {
  const { checkpoints } = useCheckpointList(threadId);
  const fork = useForkSupport(threadId);
  return { checkpoints, fork };
}

function turnOf(input: ItemInput): CheckpointView | null {
  if (input.message.role !== "assistant" || !input.message.experimental_settled)
    return null;
  return actionTurn(
    input.data.checkpoints,
    input.message.experimental_messageSeq,
  );
}

function forkableTurnOf(input: ItemInput): CheckpointView | null {
  const checkpoint = turnOf(input);
  if (checkpoint === null) return null;
  return canForkTurn(input.data.checkpoints, checkpoint.turn, input.data.fork)
    ? checkpoint
    : null;
}

export function showChangesItem(
  input: ItemInput,
): ExperimentalMessageAction | null {
  const checkpoint = turnOf(input);
  if (checkpoint === null) return null;
  return {
    label: `Show turn ${checkpoint.turn} changes`,
    run() {
      input.panel.openTab({
        tab: CHECKPOINTS_TAB,
        target: { turn: checkpoint.turn },
      });
    },
  };
}

export function restoreItem(
  input: ItemInput,
): ExperimentalMessageAction | null {
  const checkpoint = turnOf(input);
  if (checkpoint === null) return null;
  return {
    label: "Restore files to this turn",
    run() {
      requestConfirm(
        restoreRequest({
          threadId: input.message.threadId,
          turn: checkpoint.turn,
          point: "end",
        }),
      );
    },
  };
}

export function rollbackItem(
  input: ItemInput,
): ExperimentalMessageAction | null {
  const checkpoint = forkableTurnOf(input);
  if (checkpoint === null) return null;
  return {
    label: "Roll back chat and files to here",
    run() {
      requestConfirm(
        rollbackRequest({
          threadId: input.message.threadId,
          turn: checkpoint.turn,
          sourceSeqEnd: input.message.sourceSeqEnd,
        }),
      );
    },
  };
}

export function forkItem(input: ItemInput): ExperimentalMessageAction | null {
  const checkpoint = forkableTurnOf(input);
  if (checkpoint === null) return null;
  return {
    label: "Fork to new workspace at this turn",
    run() {
      requestConfirm(
        forkRequest({
          threadId: input.message.threadId,
          turn: checkpoint.turn,
          sourceSeqEnd: input.message.sourceSeqEnd,
        }),
      );
    },
  };
}
