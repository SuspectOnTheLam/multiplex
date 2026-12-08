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
import { useCheckpointList } from "./data.js";
import { actionTurn, CHECKPOINTS_TAB } from "./model.js";

export type ActionData = readonly CheckpointView[];
type ItemInput = ExperimentalMessageActionItemInput<ActionData>;

export function useActionData({
  threadId,
}: ExperimentalMessageActionDataInput): ActionData {
  return useCheckpointList(threadId).checkpoints;
}

function turnOf(input: ItemInput): CheckpointView | null {
  if (input.message.role !== "assistant" || !input.message.experimental_settled)
    return null;
  return actionTurn(input.data, input.message.experimental_messageSeq);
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
  const checkpoint = turnOf(input);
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
  const checkpoint = turnOf(input);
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
