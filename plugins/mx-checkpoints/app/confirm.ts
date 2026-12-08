import { useSyncExternalStore } from "react";

export type ConfirmOperation =
  | {
      method: "restore";
      input: { threadId: string; turn: number; point: "start" | "end" };
    }
  | { method: "undoRestore"; input: { threadId: string; restoreId: string } }
  | {
      method: "rollbackChat";
      input: { threadId: string; turn: number; sourceSeqEnd: number };
    }
  | {
      method: "forkToWorkspace";
      input: { threadId: string; turn: number; sourceSeqEnd: number };
    }
  | { method: "spotlightStart"; input: { environmentId: string } }
  | { method: "spotlightStop"; input: { environmentId: string } };

export interface ConfirmRequest {
  title: string;
  description: string;
  confirmLabel: string;
  destructive: boolean;
  success: string;
  operation: ConfirmOperation;
}

let current: ConfirmRequest | null = null;
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of listeners) listener();
}

export function requestConfirm(request: ConfirmRequest): void {
  current = request;
  emit();
}

export function clearConfirm(): void {
  current = null;
  emit();
}

export function currentConfirm(): ConfirmRequest | null {
  return current;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useConfirmRequest(): ConfirmRequest | null {
  return useSyncExternalStore(subscribe, currentConfirm, currentConfirm);
}

export function restoreRequest(args: {
  threadId: string;
  turn: number;
  point: "start" | "end";
}): ConfirmRequest {
  const where =
    args.point === "end"
      ? `as they were after turn ${args.turn}`
      : `as they were before turn ${args.turn}`;
  return {
    title: `Restore files to turn ${args.turn}?`,
    description: `Every file in this workspace goes back ${where}. Changes made since then are saved in a safety checkpoint first, so you can undo this from the Checkpoints tab. The chat itself is not changed.`,
    confirmLabel: "Restore files",
    destructive: true,
    success: `Files restored to turn ${args.turn}.`,
    operation: { method: "restore", input: args },
  };
}

export function undoRequest(args: {
  threadId: string;
  restoreId: string;
  label: string;
}): ConfirmRequest {
  return {
    title: "Undo the last restore?",
    description: `The workspace's files go back to "${args.label}". The current files are saved in a safety checkpoint first.`,
    confirmLabel: "Undo restore",
    destructive: true,
    success: "Restore undone.",
    operation: {
      method: "undoRestore",
      input: { threadId: args.threadId, restoreId: args.restoreId },
    },
  };
}

export function rollbackRequest(args: {
  threadId: string;
  turn: number;
  sourceSeqEnd: number;
}): ConfirmRequest {
  return {
    title: `Roll back to turn ${args.turn}?`,
    description: `The workspace's files go back to how they were after turn ${args.turn}, and a new chat in this workspace continues the conversation from there. This chat stays as it is. Changes made since then are saved in a safety checkpoint first.`,
    confirmLabel: "Roll back",
    destructive: true,
    success: `Rolled back to turn ${args.turn}.`,
    operation: { method: "rollbackChat", input: args },
  };
}

export function forkRequest(args: {
  threadId: string;
  turn: number;
  sourceSeqEnd: number;
}): ConfirmRequest {
  return {
    title: `Fork a new workspace at turn ${args.turn}?`,
    description: `A new worktree is created with the files as they were after turn ${args.turn}, and a new chat there continues the conversation from that point. This workspace is not changed.`,
    confirmLabel: "Fork workspace",
    destructive: false,
    success: `Forked a new workspace at turn ${args.turn}.`,
    operation: { method: "forkToWorkspace", input: args },
  };
}

export function spotlightStartRequest(args: {
  environmentId: string;
  targetRoot: string;
}): ConfirmRequest {
  return {
    title: "Start spotlight?",
    description: `This workspace's changes are copied into the main checkout at ${args.targetRoot} and kept in sync while spotlight runs, so you can try them there. Stopping spotlight puts the main checkout back as it was. The main checkout must have no uncommitted changes.`,
    confirmLabel: "Start spotlight",
    destructive: false,
    success: "Spotlight started.",
    operation: {
      method: "spotlightStart",
      input: { environmentId: args.environmentId },
    },
  };
}
