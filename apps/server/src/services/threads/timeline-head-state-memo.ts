import {
  getDatabaseDataVersion,
  getLatestThreadSequence,
  getThreadEventRewriteGeneration,
  listAppendedEventRows,
  type DbConnection,
} from "@bb/db";
import type { ThreadEventType } from "@bb/domain";
import type { ThreadHeadStateResponse } from "@bb/server-contract";
import {
  readThreadHeadState,
  type ThreadHeadStateOptions,
} from "./thread-head-state.js";

const HEAD_STATE_INERT_EVENT_TYPES: ReadonlySet<ThreadEventType> = new Set([
  "item/agentMessage/delta",
  "item/commandExecution/outputDelta",
  "item/fileChange/outputDelta",
  "item/reasoning/summaryTextDelta",
  "item/reasoning/textDelta",
  "item/started",
]);

const HEAD_STATE_MEMO_MAX_ENTRIES = 32;
const HEAD_STATE_APPENDED_ROW_LIMIT = 256;

interface KeptHeadState {
  dataVersion: number;
  generation: number;
  maxSeq: number;
  threadId: string;
  value: ThreadHeadStateResponse;
}

type HeadStateThread = Parameters<typeof readThreadHeadState>[1];

const keptHeadStates = new WeakMap<DbConnection, Map<string, KeptHeadState>>();

export function clearTimelineHeadStates(db: DbConnection): void {
  keptHeadStates.delete(db);
}

export function forgetTimelineHeadStates(
  db: DbConnection,
  threadId: string,
): void {
  const kept = keptHeadStates.get(db);
  if (kept === undefined) return;
  for (const [key, entry] of kept) {
    if (entry.threadId === threadId) kept.delete(key);
  }
}

function onlyInertEventsAfter(
  db: DbConnection,
  threadId: string,
  afterSequence: number,
): boolean {
  const appended = listAppendedEventRows(db, {
    afterSequence,
    limit: HEAD_STATE_APPENDED_ROW_LIMIT + 1,
    maxInlineOutputChars: null,
    threadId,
    throughSequence: Number.MAX_SAFE_INTEGER,
  });
  return (
    appended.length <= HEAD_STATE_APPENDED_ROW_LIMIT &&
    appended.every((row) => HEAD_STATE_INERT_EVENT_TYPES.has(row.type))
  );
}

export function readLatestTimelineHeadState(
  db: DbConnection,
  thread: HeadStateThread,
  options: ThreadHeadStateOptions,
  maxSeq: number,
): ThreadHeadStateResponse {
  let kept = keptHeadStates.get(db);
  if (kept === undefined) {
    kept = new Map();
    keptHeadStates.set(db, kept);
  }
  const key = JSON.stringify([
    thread.id,
    thread.providerId,
    thread.status,
    options.compactionOfferEnabled,
    options.extensionStateKinds,
    options.planCommand,
  ]);
  const generation = getThreadEventRewriteGeneration(thread.id);
  const dataVersion = getDatabaseDataVersion(db);
  const entry = kept.get(key);
  const entryIsCurrent =
    entry !== undefined &&
    entry.generation === generation &&
    entry.dataVersion === dataVersion;
  if (
    entryIsCurrent &&
    entry.maxSeq <= maxSeq &&
    onlyInertEventsAfter(db, thread.id, entry.maxSeq)
  ) {
    entry.maxSeq = maxSeq;
    kept.delete(key);
    kept.set(key, entry);
    return entry.value;
  }
  const value = readThreadHeadState(db, thread, options, maxSeq);
  if (getLatestThreadSequence(db, { threadId: thread.id }) !== maxSeq) {
    if (!entryIsCurrent) kept.delete(key);
    return value;
  }
  kept.delete(key);
  kept.set(key, {
    dataVersion,
    generation,
    maxSeq,
    threadId: thread.id,
    value,
  });
  while (kept.size > HEAD_STATE_MEMO_MAX_ENTRIES) {
    kept.delete(kept.keys().next().value!);
  }
  return value;
}
