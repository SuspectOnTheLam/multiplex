import type { CheckpointView, FileChange } from "../contract.js";

export interface TurnTarget {
  turn: number;
}

export function isTurnTarget(value: unknown): value is TurnTarget {
  return (
    typeof value === "object" &&
    value !== null &&
    !Array.isArray(value) &&
    Number.isInteger(Reflect.get(value, "turn")) &&
    Number(Reflect.get(value, "turn")) > 0
  );
}

export const CHECKPOINTS_TAB = {
  id: "checkpoints",
  context: { kind: "thread" },
  availability: "fixed",
  experimental_target: {
    validate(value: unknown): value is { turn: number } {
      return isTurnTarget(value);
    },
  },
} as const;

export function turnForSeq(
  checkpoints: readonly CheckpointView[],
  seq: number,
): CheckpointView | null {
  let found: CheckpointView | null = null;
  for (const checkpoint of checkpoints) {
    if (checkpoint.startSeq === null || checkpoint.startSeq >= seq) continue;
    if (checkpoint.endSeq !== null && seq > checkpoint.endSeq) continue;
    if (found === null || checkpoint.turn > found.turn) found = checkpoint;
  }
  return found;
}

export function footerTurn(
  checkpoints: readonly CheckpointView[],
  messageSeq: number,
): CheckpointView | null {
  const checkpoint = turnForSeq(checkpoints, messageSeq);
  if (checkpoint === null || checkpoint.status === "running") return null;
  return checkpoint.footerSeq === messageSeq ? checkpoint : null;
}

export function actionTurn(
  checkpoints: readonly CheckpointView[],
  messageSeq: number,
): CheckpointView | null {
  const checkpoint = turnForSeq(checkpoints, messageSeq);
  if (checkpoint === null || !checkpoint.hasEnd) return null;
  if (checkpoint.footerSeq !== null && checkpoint.footerSeq !== messageSeq) {
    return null;
  }
  return checkpoint;
}

export interface ForkSupport {
  fork: boolean;
  rewind: boolean;
}

export function canForkTurn(
  checkpoints: readonly CheckpointView[],
  turn: number,
  support: ForkSupport,
): boolean {
  if (!support.fork) return false;
  if (support.rewind) return true;
  return checkpoints.at(-1)?.turn === turn;
}

export function totals(files: readonly FileChange[]): {
  additions: number;
  deletions: number;
} {
  let additions = 0;
  let deletions = 0;
  for (const file of files) {
    additions += file.additions ?? 0;
    deletions += file.deletions ?? 0;
  }
  return { additions, deletions };
}

export function filesLabel(count: number): string {
  return count === 1 ? "1 file" : `${count} files`;
}

export function compactCount(value: number): string {
  if (value < 1000) return String(value);
  const thousands = value / 1000;
  return `${thousands >= 10 ? Math.round(thousands) : thousands.toFixed(1)}k`;
}

export function changeSummary(files: readonly FileChange[]): string {
  const { additions, deletions } = totals(files);
  return `${filesLabel(files.length)} changed, ${additions} added, ${deletions} removed`;
}

const STATUS_WORD: Record<FileChange["status"], string> = {
  added: "added",
  modified: "changed",
  deleted: "deleted",
  type: "changed type",
};

export function statusWord(status: FileChange["status"]): string {
  return STATUS_WORD[status];
}

export function relativeTime(at: number, now: number): string {
  const seconds = Math.max(0, Math.round((now - at) / 1000));
  if (seconds < 60) return "just now";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} h ago`;
  return `${Math.round(hours / 24)} d ago`;
}
