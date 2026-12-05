import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { performance } from "node:perf_hooks";
import {
  createConnection,
  getLatestThreadSequence,
  getThread,
  insertEvents,
  noopNotifier,
  type DbConnection,
} from "@bb/db";
import {
  defaultFeatureFlags,
  turnScope,
  type Thread,
  type ThreadEventItemType,
  type ThreadEventType,
} from "@bb/domain";
import { isThreadTimelineDelta } from "@bb/server-contract";
import {
  createThreadTimelineWindows,
  type ThreadTimelineWindowRequest,
} from "../../../src/services/threads/thread-timeline-windows.js";
import { clearTimelineOrderingContextCache } from "../../../src/services/threads/timeline-context-order.js";
import { clearTimelineProjectionFolds } from "../../../src/services/threads/timeline-projection-fold.js";
import { clearTimelineSelectionMemo } from "../../../src/services/threads/timeline-selection-memo.js";
import { clearStoredEventDecodeCache } from "../../../src/services/threads/stored-event-decode-cache.js";

interface Args {
  db: string;
  rounds: number;
  ticks: number;
}

function parseArgs(argv: readonly string[]): Args {
  const value = (flag: string): string | undefined => {
    const index = argv.indexOf(flag);
    return index === -1 ? undefined : argv[index + 1];
  };
  const db = value("--db") ?? process.env.BB_TIMELINE_BENCH_DB;
  if (db === undefined) {
    throw new Error("set BB_TIMELINE_BENCH_DB or pass --db");
  }
  return {
    db,
    rounds: Number(value("--rounds") ?? 3),
    ticks: Number(value("--ticks") ?? 200),
  };
}

const REQUEST: ThreadTimelineWindowRequest = {
  deferContent: true,
  includeNestedRows: false,
  page: { kind: "latest", segmentLimit: 20 },
};

interface TickEvent {
  data: Record<string, unknown>;
  itemId: string | null;
  itemKind: ThreadEventItemType | null;
  type: ThreadEventType;
}

function streamingTurn(round: number, ticks: number): TickEvent[] {
  const events: TickEvent[] = [];
  const prefix = `bench-${round}`;
  let index = 0;
  while (events.length < ticks) {
    const block = index % 3;
    index += 1;
    if (block === 0) {
      const id = `${prefix}-reasoning-${index}`;
      for (let i = 0; i < 6; i += 1) {
        events.push({
          type: "item/reasoning/textDelta",
          itemId: id,
          itemKind: null,
          data: { itemId: id, delta: `thinking about step ${i}. ` },
        });
      }
      events.push({
        type: "item/completed",
        itemId: id,
        itemKind: "reasoning",
        data: {
          item: {
            type: "reasoning",
            id,
            summary: ["thinking about the steps."],
            content: [],
          },
        },
      });
    } else if (block === 1) {
      const id = `${prefix}-command-${index}`;
      events.push({
        type: "item/started",
        itemId: id,
        itemKind: "commandExecution",
        data: {
          item: {
            type: "commandExecution",
            id,
            command: "pnpm test",
            cwd: "",
            status: "pending",
            approvalStatus: null,
            aggregatedOutput: "",
          },
        },
      });
      for (let i = 0; i < 8; i += 1) {
        events.push({
          type: "item/commandExecution/outputDelta",
          itemId: id,
          itemKind: null,
          data: { itemId: id, delta: `test ${i} passed\n` },
        });
      }
      events.push({
        type: "item/completed",
        itemId: id,
        itemKind: "commandExecution",
        data: {
          item: {
            type: "commandExecution",
            id,
            command: "pnpm test",
            cwd: "",
            status: "completed",
            approvalStatus: null,
            aggregatedOutput: "all passed\n",
          },
        },
      });
    } else {
      const id = `${prefix}-message-${index}`;
      events.push({
        type: "item/started",
        itemId: id,
        itemKind: "agentMessage",
        data: { item: { type: "agentMessage", id, text: "" } },
      });
      let text = "";
      for (let i = 0; i < 20; i += 1) {
        const delta = `Line ${i} of the streamed answer.\n`;
        text += delta;
        events.push({
          type: "item/agentMessage/delta",
          itemId: id,
          itemKind: null,
          data: { itemId: id, delta },
        });
      }
      events.push({
        type: "item/completed",
        itemId: id,
        itemKind: "agentMessage",
        data: { item: { type: "agentMessage", id, text } },
      });
    }
  }
  return events.slice(0, ticks);
}

function insertTickEvent(
  db: DbConnection,
  thread: Thread,
  turnId: string,
  providerThreadId: string,
  event: TickEvent | { type: ThreadEventType; data: Record<string, unknown> },
): void {
  const itemId = "itemId" in event ? event.itemId : null;
  const itemKind = "itemKind" in event ? event.itemKind : null;
  insertEvents(db, noopNotifier, [
    {
      data: JSON.stringify({ providerThreadId, ...event.data }),
      itemId,
      itemKind,
      parentToolCallId: null,
      providerThreadId,
      scope: turnScope(turnId),
      sequence: getLatestThreadSequence(db, { threadId: thread.id }) + 1,
      threadId: thread.id,
      type: event.type,
    },
  ]);
}

function percentile(values: readonly number[], p: number): number {
  if (values.length === 0) return Number.NaN;
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.min(sorted.length - 1, Math.floor(p * sorted.length))]!;
}

function largestThread(db: DbConnection): string {
  const row = db.$client
    .prepare<[], { threadId: string }>(
      "SELECT thread_id AS threadId FROM events GROUP BY thread_id ORDER BY count(*) DESC LIMIT 1",
    )
    .get();
  if (row === undefined) throw new Error("no events in the bench DB");
  return row.threadId;
}

function providerThreadIdOf(db: DbConnection, threadId: string): string {
  const row = db.$client
    .prepare<[string], { id: string | null }>(
      "SELECT provider_thread_id AS id FROM events WHERE thread_id = ? AND provider_thread_id IS NOT NULL ORDER BY sequence DESC LIMIT 1",
    )
    .get(threadId);
  return row?.id ?? "bench-provider-thread";
}

function noop(): void {}

function createDeps(db: DbConnection) {
  const logger = {
    debug: noop,
    error: noop,
    info: noop,
    trace: noop,
    warn: noop,
    child: () => logger,
  };
  return {
    config: { featureFlags: defaultFeatureFlags },
    db,
    hub: {
      listThreadTimelineTags: () => new Set<string>(),
      onChangedMessage: noop,
      onThreadTimelineTag: noop,
    },
    logger,
    providerRegistry: { get: () => undefined },
  } as unknown as Parameters<typeof createThreadTimelineWindows>[0];
}

const headStateMemo =
  await import("../../../src/services/threads/timeline-head-state-memo.js").catch(
    () => null,
  );

function clearCaches(db: DbConnection): void {
  clearStoredEventDecodeCache(db);
  clearTimelineSelectionMemo(db);
  clearTimelineProjectionFolds(db);
  headStateMemo?.clearTimelineHeadStates(db);
  clearTimelineOrderingContextCache(db);
}

type Windows = ReturnType<typeof createThreadTimelineWindows>;

function openWindow(windows: Windows, thread: Thread) {
  return windows.read(thread, REQUEST, undefined);
}

function pushWindow(windows: Windows, thread: Thread, tag: string) {
  return windows.read(thread, REQUEST, tag);
}

function main(): void {
  const args = parseArgs(process.argv.slice(2));
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "bb-timeline-bench-"));
  const file = path.join(dir, "bb.db");
  try {
    fs.copyFileSync(args.db, file, fs.constants.COPYFILE_FICLONE);
    const db = createConnection(file);
    const threadId = largestThread(db);
    const providerThreadId = providerThreadIdOf(db, threadId);
    const summary = {
      openColdMs: [] as number[],
      openWarmMs: [] as number[],
      tickMs: [] as number[],
      tickBytes: [] as number[],
      tickCpuMs: [] as number[],
      fullWindows: 0,
    };
    for (let round = 0; round < args.rounds; round += 1) {
      const stored = getThread(db, threadId);
      if (stored === null) throw new Error(`missing thread ${threadId}`);
      const thread: Thread = { ...stored, status: "active" };
      clearCaches(db);
      const windows = createThreadTimelineWindows(createDeps(db));
      const openStart = performance.now();
      const opened = openWindow(windows, thread);
      const openCold = performance.now() - openStart;
      const warmStart = performance.now();
      openWindow(windows, thread);
      const openWarm = performance.now() - warmStart;
      if (isThreadTimelineDelta(opened)) throw new Error("expected full");
      let tag = opened.tag;
      const turnId = `bench-turn-${process.pid}-${round}`;
      insertTickEvent(db, thread, turnId, providerThreadId, {
        type: "turn/started",
        data: {},
      });
      const tickMs: number[] = [];
      const tickBytes: number[] = [];
      const tickCpuMs: number[] = [];
      for (const event of streamingTurn(round, args.ticks)) {
        insertTickEvent(db, thread, turnId, providerThreadId, event);
        const cpuStart = process.cpuUsage();
        const start = performance.now();
        const response = pushWindow(windows, thread, tag);
        const elapsed = performance.now() - start;
        const cpu = process.cpuUsage(cpuStart);
        tickCpuMs.push((cpu.user + cpu.system) / 1_000);
        tickMs.push(elapsed);
        tickBytes.push(JSON.stringify(response).length);
        if (!isThreadTimelineDelta(response)) summary.fullWindows += 1;
        tag = response.tag;
      }
      insertTickEvent(db, thread, turnId, providerThreadId, {
        type: "turn/completed",
        data: { status: "completed" },
      });
      summary.openColdMs.push(openCold);
      summary.openWarmMs.push(openWarm);
      summary.tickMs.push(...tickMs);
      summary.tickBytes.push(...tickBytes);
      summary.tickCpuMs.push(...tickCpuMs);
      process.stdout.write(
        `${JSON.stringify({
          round,
          openColdMs: Number(openCold.toFixed(2)),
          openWarmMs: Number(openWarm.toFixed(2)),
          rows: opened.rows.length,
          tickP50Ms: Number(percentile(tickMs, 0.5).toFixed(3)),
          tickP95Ms: Number(percentile(tickMs, 0.95).toFixed(3)),
          tickMeanMs: Number(
            (tickMs.reduce((a, b) => a + b, 0) / tickMs.length).toFixed(3),
          ),
          tickBytesP50: percentile(tickBytes, 0.5),
        })}\n`,
      );
    }
    db.$client.close();
    const load = os.loadavg();
    process.stdout.write(
      `${JSON.stringify({
        summary: true,
        mxNative: process.env.MX_NATIVE ?? null,
        threadId,
        rounds: args.rounds,
        ticks: args.ticks,
        openColdP50Ms: Number(percentile(summary.openColdMs, 0.5).toFixed(2)),
        openWarmP50Ms: Number(percentile(summary.openWarmMs, 0.5).toFixed(2)),
        tickP50Ms: Number(percentile(summary.tickMs, 0.5).toFixed(3)),
        tickP95Ms: Number(percentile(summary.tickMs, 0.95).toFixed(3)),
        tickMeanMs: Number(
          (
            summary.tickMs.reduce((a, b) => a + b, 0) / summary.tickMs.length
          ).toFixed(3),
        ),
        tickCpuMeanMs: Number(
          (
            summary.tickCpuMs.reduce((a, b) => a + b, 0) /
            summary.tickCpuMs.length
          ).toFixed(3),
        ),
        tickCpuP50Ms: Number(percentile(summary.tickCpuMs, 0.5).toFixed(3)),
        tickBytesP50: percentile(summary.tickBytes, 0.5),
        fullWindows: summary.fullWindows,
        load1: Number(load[0]!.toFixed(2)),
      })}\n`,
    );
  } finally {
    fs.rmSync(dir, { force: true, recursive: true });
  }
}

main();
