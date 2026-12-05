import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import Database from "better-sqlite3";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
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
  threadScope,
  turnScope,
  type Thread,
  type ThreadEventItemType,
  type ThreadEventType,
} from "@bb/domain";
import {
  applyThreadTimelineDelta,
  computeThreadTimelineDelta,
  isThreadTimelineDelta,
  type ThreadTimelineReadResponse,
  type ThreadTimelineResponse,
} from "@bb/server-contract";
import {
  createThreadTimelineWindows,
  type ThreadTimelineWindowRequest,
  type ThreadTimelineWindows,
} from "../../../src/services/threads/thread-timeline-windows.js";
import { seedThreadFixture } from "../../helpers/seed.js";
import {
  withTestHarness,
  type TestAppHarness,
} from "../../helpers/test-app.js";
import {
  createRng,
  createThreadLog,
  EXTENSION_STATE_EVENT_LOG,
  INTERLEAVED_EVENT_LOG,
  MIXED_EVENT_LOG,
  pick,
  registerGuardProvider,
  type EventLogShape,
  type Rng,
} from "./timeline-guard-harness.js";

const SURFACES: readonly {
  name: string;
  request: ThreadTimelineWindowRequest;
}[] = [
  {
    name: "app",
    request: {
      deferContent: true,
      includeNestedRows: false,
      page: { kind: "latest", segmentLimit: 20 },
    },
  },
  {
    name: "phone",
    request: {
      deferContent: true,
      includeNestedRows: false,
      page: { kind: "latest", segmentLimit: 3 },
    },
  },
  {
    name: "cli-log",
    request: {
      deferContent: false,
      includeNestedRows: false,
      page: { kind: "latest", segmentLimit: 8 },
    },
  },
  {
    name: "nested",
    request: {
      deferContent: false,
      includeNestedRows: true,
      page: { kind: "latest", segmentLimit: 4 },
    },
  },
];

const SMALL_WINDOWS = {
  featureFlags: { ...defaultFeatureFlags, timelineWindowEventBudget: 40 },
};

interface SurfaceState {
  live: ThreadTimelineResponse;
  reference: ThreadTimelineResponse;
}

function full(response: ThreadTimelineReadResponse): ThreadTimelineResponse {
  if (isThreadTimelineDelta(response)) {
    throw new Error("expected a full timeline window");
  }
  return response;
}

function requireThread(db: DbConnection, threadId: string): Thread {
  const thread = getThread(db, threadId);
  if (thread === null) throw new Error(`missing thread ${threadId}`);
  return thread;
}

function openReferenceConnection(db: DbConnection): DbConnection {
  const file = db.$client.name;
  return file === "" || file === ":memory:" || db.$client.memory
    ? createConnection(db.$client.serialize())
    : createConnection(file);
}

interface DifferentialChecker {
  check(label: string): void;
  checks(): number;
}

function createDifferentialChecker(
  harness: TestAppHarness,
  threadId: string,
  status: () => Thread["status"] | null = () => null,
): DifferentialChecker {
  const live: ThreadTimelineWindows = createThreadTimelineWindows(harness.deps);
  const states = new Map<string, SurfaceState>();
  let count = 0;
  const withStatus = (thread: Thread): Thread => {
    const override = status();
    return override === null ? thread : { ...thread, status: override };
  };
  return {
    checks: () => count,
    check(label) {
      const clone = openReferenceConnection(harness.db);
      try {
        const reference = createThreadTimelineWindows({
          ...harness.deps,
          db: clone,
        });
        const liveThread = withStatus(requireThread(harness.db, threadId));
        const cloneThread = withStatus(requireThread(clone, threadId));
        for (const surface of SURFACES) {
          const context = `${label} [${surface.name}]`;
          const previous = states.get(surface.name);
          const pushed = live.read(
            liveThread,
            surface.request,
            previous?.live.tag,
          );
          const liveWindow = full(
            live.read(liveThread, surface.request, undefined),
          );
          const referenceWindow = full(
            reference.read(cloneThread, surface.request, undefined),
          );
          expect(JSON.stringify(liveWindow), context).toBe(
            JSON.stringify(referenceWindow),
          );
          if (previous !== undefined) {
            const referenceDelta = computeThreadTimelineDelta(
              previous.reference,
              referenceWindow,
            );
            expect(JSON.stringify(pushed), context).toBe(
              JSON.stringify(
                isThreadTimelineDelta(pushed)
                  ? referenceDelta
                  : referenceWindow,
              ),
            );
            if (isThreadTimelineDelta(pushed)) {
              const applied = applyThreadTimelineDelta(previous.live, pushed);
              expect(
                JSON.parse(JSON.stringify(applied)),
                context,
              ).toStrictEqual(JSON.parse(JSON.stringify(liveWindow)));
            }
          }
          states.set(surface.name, {
            live: liveWindow,
            reference: referenceWindow,
          });
          count += 1;
        }
      } finally {
        clone.$client.close();
      }
    },
  };
}

interface StreamEvent {
  data: Record<string, unknown>;
  itemId?: string;
  itemKind?: ThreadEventItemType;
  turnId?: string;
  type: ThreadEventType;
}

function appendStreamEvents(
  db: DbConnection,
  threadId: string,
  events: readonly StreamEvent[],
): void {
  if (events.length === 0) return;
  const start = getLatestThreadSequence(db, { threadId });
  insertEvents(
    db,
    noopNotifier,
    events.map((event, index) => {
      const sequence = start + index + 1;
      const providerThreadId =
        event.type.startsWith("client/") || event.type.startsWith("system/")
          ? null
          : "provider-differential";
      return {
        createdAt: 1_800_000_000_000 + sequence * 1_000,
        data: JSON.stringify(
          providerThreadId === null
            ? event.data
            : { providerThreadId, ...event.data },
        ),
        itemId: event.itemId ?? null,
        itemKind: event.itemKind ?? null,
        parentToolCallId: null,
        providerThreadId,
        scope:
          event.turnId === undefined ? threadScope() : turnScope(event.turnId),
        sequence,
        threadId,
        type: event.type,
      };
    }),
  );
}

const SENTENCES = [
  "The build is green again.",
  "I updated the parser and its tests.",
  "Next I will check the migration.",
  "That file only re-exports the types.",
  "The flaky test waits on a timer.",
];

const REQUEST_ID_ALPHABET = "23456789abcdefghijkmnpqrstuvwxyz";

function requestIdFor(value: number): string {
  let suffix = "";
  let rest = value;
  for (let index = 0; index < 10; index += 1) {
    suffix = REQUEST_ID_ALPHABET[rest % REQUEST_ID_ALPHABET.length] + suffix;
    rest = Math.floor(rest / REQUEST_ID_ALPHABET.length);
  }
  return `creq_${suffix}`;
}

interface HugeThreadOptions {
  agentDeltas: number;
  linkedRequests: boolean;
  rng: Rng;
  turnIndex: number;
}

function hugeThreadTurn(options: HugeThreadOptions): StreamEvent[] {
  const { rng, turnIndex } = options;
  const turnId = `turn-differential-${turnIndex}`;
  const requestId = requestIdFor(turnIndex);
  const events: StreamEvent[] = [
    {
      type: "client/turn/requested",
      data: {
        direction: "outbound",
        source: turnIndex === 1 ? "spawn" : "tell",
        initiator: "user",
        request: {
          method: turnIndex === 1 ? "thread/start" : "turn/start",
          params: {},
        },
        requestId,
        senderThreadId: null,
        input: [{ type: "text", text: pick(rng, SENTENCES), mentions: [] }],
        target:
          turnIndex === 1 ? { kind: "thread-start" } : { kind: "new-turn" },
        execution: {
          model: "model-differential",
          permissionMode: "full",
          reasoningLevel: "medium",
          serviceTier: "default",
          source: "client/turn/requested",
        },
      },
    },
    { type: "turn/started", turnId, data: {} },
    {
      type: "turn/input/accepted",
      turnId,
      data: {
        clientRequestId: options.linkedRequests
          ? requestId
          : requestIdFor(1_000_000 + turnIndex),
      },
    },
  ];
  const items = 2 + Math.floor(rng() * 5);
  for (let item = 0; item < items; item += 1) {
    const id = `item-${turnIndex}-${item}`;
    if (rng() < 0.3) {
      const reasoningId = `${id}-reasoning`;
      for (let delta = 0; delta < 3; delta += 1) {
        events.push({
          type: "item/reasoning/textDelta",
          turnId,
          itemId: reasoningId,
          data: { itemId: reasoningId, delta: pick(rng, SENTENCES) },
        });
      }
      events.push({
        type: "item/completed",
        turnId,
        itemId: reasoningId,
        itemKind: "reasoning",
        data: {
          item: {
            type: "reasoning",
            id: reasoningId,
            summary: [pick(rng, SENTENCES)],
            content: [],
          },
        },
      });
    }
    const roll = rng();
    if (roll < 0.6) {
      const command = {
        type: "commandExecution",
        id,
        command: "$ pnpm test",
        cwd: "",
        approvalStatus: null,
      };
      events.push({
        type: "item/started",
        turnId,
        itemId: id,
        itemKind: "commandExecution",
        data: {
          item: { ...command, status: "pending", aggregatedOutput: "" },
        },
      });
      for (let delta = 0; delta < 3; delta += 1) {
        events.push({
          type: "item/commandExecution/outputDelta",
          turnId,
          itemId: id,
          data: { itemId: id, delta: `ok ${delta}\n` },
        });
      }
      events.push({
        type: "item/completed",
        turnId,
        itemId: id,
        itemKind: "commandExecution",
        data: {
          item: { ...command, status: "completed", aggregatedOutput: "ok\n" },
        },
      });
    } else if (roll < 0.85) {
      const call = {
        type: "toolCall",
        id,
        tool: "Read",
        arguments: { path: "src/index.ts" },
      };
      events.push({
        type: "item/started",
        turnId,
        itemId: id,
        itemKind: "toolCall",
        data: { item: { ...call, status: "pending", result: null } },
      });
      events.push({
        type: "item/completed",
        turnId,
        itemId: id,
        itemKind: "toolCall",
        data: {
          item: { ...call, status: "completed", result: "export {};\n" },
        },
      });
    } else {
      const change = {
        type: "fileChange",
        id,
        approvalStatus: null,
      };
      events.push({
        type: "item/started",
        turnId,
        itemId: id,
        itemKind: "fileChange",
        data: {
          item: {
            ...change,
            changes: [{ path: "src/index.ts", kind: "update", diff: "" }],
            status: "pending",
          },
        },
      });
      events.push({
        type: "item/completed",
        turnId,
        itemId: id,
        itemKind: "fileChange",
        data: {
          item: {
            ...change,
            changes: [
              {
                path: "src/index.ts",
                kind: "update",
                diff: "@@ -1 +1 @@\n-a\n+b\n",
              },
            ],
            status: "completed",
          },
        },
      });
    }
  }
  const messageId = `message-${turnIndex}`;
  let text = "";
  for (let delta = 0; delta < options.agentDeltas; delta += 1) {
    const line = `${pick(rng, SENTENCES)}\n`;
    text += line;
    events.push({
      type: "item/agentMessage/delta",
      turnId,
      itemId: messageId,
      data: { itemId: messageId, delta: line },
    });
  }
  events.push({
    type: "item/completed",
    turnId,
    itemId: messageId,
    itemKind: "agentMessage",
    data: { item: { type: "agentMessage", id: messageId, text } },
  });
  events.push({
    type: "turn/completed",
    turnId,
    data: { status: "completed" },
  });
  if (rng() < 0.3) {
    events.push({
      type: "turn/plan/updated",
      turnId,
      data: {
        plan: [
          { step: "Investigate", status: "completed" },
          { step: "Fix", status: "active" },
        ],
        explanation: pick(rng, SENTENCES),
      },
    });
  }
  const used = 20_000 + turnIndex * 1_000;
  events.push({
    type: "thread/tokenUsage/updated",
    turnId,
    data: {
      tokenUsage: {
        total: {
          totalTokens: used,
          inputTokens: used - 100,
          cachedInputTokens: used - 200,
          outputTokens: 100,
          reasoningOutputTokens: 10,
        },
        last: {
          totalTokens: 1_000,
          inputTokens: 900,
          cachedInputTokens: 800,
          outputTokens: 100,
          reasoningOutputTokens: 10,
        },
        modelContextWindow: 258_400,
      },
    },
  });
  events.push({
    type: "thread/contextWindowUsage/updated",
    data: {
      contextWindowUsage: {
        usedTokens: used,
        modelContextWindow: 258_400,
        estimated: false,
      },
    },
  });
  return events;
}

function seedActiveThread(harness: TestAppHarness): string {
  return seedThreadFixture(harness, { thread: { status: "active" } }).thread.id;
}

describe("timeline push differential: incremental path vs full rebuild", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(1_800_000_000_000);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it.each([
    { linkedRequests: true, name: "linked request ids" },
    { linkedRequests: false, name: "unlinked request ids (as DS-B seeds)" },
  ])(
    "DS-B shape, $name: every streamed event yields identical deltas",
    async ({ linkedRequests }) => {
      await withTestHarness(SMALL_WINDOWS, async (harness) => {
        const threadId = seedActiveThread(harness);
        const rng = createRng(linkedRequests ? 11 : 12);
        for (let turn = 1; turn <= 30; turn += 1) {
          appendStreamEvents(
            harness.db,
            threadId,
            hugeThreadTurn({
              agentDeltas: 2,
              linkedRequests,
              rng,
              turnIndex: turn,
            }),
          );
        }
        const checker = createDifferentialChecker(harness, threadId);
        checker.check("after bulk prefix");
        for (let turn = 31; turn <= 33; turn += 1) {
          const events = hugeThreadTurn({
            agentDeltas: 6,
            linkedRequests,
            rng,
            turnIndex: turn,
          });
          for (const [index, event] of events.entries()) {
            appendStreamEvents(harness.db, threadId, [event]);
            checker.check(`turn ${turn} event ${index} ${event.type}`);
          }
        }
        expect(checker.checks()).toBeGreaterThan(SURFACES.length * 50);
      });
    },
    120_000,
  );

  it("DS-F shape: a long single-line delta stream yields identical deltas", async () => {
    await withTestHarness(SMALL_WINDOWS, async (harness) => {
      const threadId = seedActiveThread(harness);
      const rng = createRng(21);
      appendStreamEvents(
        harness.db,
        threadId,
        hugeThreadTurn({
          agentDeltas: 1,
          linkedRequests: true,
          rng,
          turnIndex: 1,
        }),
      );
      const checker = createDifferentialChecker(harness, threadId);
      checker.check("before stream");
      const turnId = "turn-stream";
      const messageId = "message-stream";
      const opening: StreamEvent[] = [
        { type: "turn/started", turnId, data: {} },
        {
          type: "item/started",
          turnId,
          itemId: messageId,
          itemKind: "agentMessage",
          data: { item: { type: "agentMessage", id: messageId, text: "" } },
        },
      ];
      for (const event of opening) {
        appendStreamEvents(harness.db, threadId, [event]);
        checker.check(event.type);
      }
      let text = "";
      for (let line = 0; line < 120; line += 1) {
        const delta = `stream line ${line}\n`;
        text += delta;
        appendStreamEvents(harness.db, threadId, [
          {
            type: "item/agentMessage/delta",
            turnId,
            itemId: messageId,
            data: { itemId: messageId, delta },
          },
        ]);
        checker.check(`delta ${line}`);
        if (line % 40 === 39) {
          appendStreamEvents(harness.db, threadId, [
            {
              type: "thread/contextWindowUsage/updated",
              data: {
                contextWindowUsage: {
                  usedTokens: 30_000 + line,
                  modelContextWindow: 258_400,
                  estimated: false,
                },
              },
            },
          ]);
          checker.check(`usage after ${line}`);
        }
      }
      appendStreamEvents(harness.db, threadId, [
        {
          type: "item/completed",
          turnId,
          itemId: messageId,
          itemKind: "agentMessage",
          data: { item: { type: "agentMessage", id: messageId, text } },
        },
        { type: "turn/completed", turnId, data: { status: "completed" } },
      ]);
      checker.check("stream completed");
    });
  }, 120_000);

  it.each([
    { name: "mixed", shape: MIXED_EVENT_LOG, seed: 31, states: false },
    {
      name: "interleaved",
      shape: INTERLEAVED_EVENT_LOG,
      seed: 32,
      states: false,
    },
    {
      name: "extension states",
      shape: EXTENSION_STATE_EVENT_LOG,
      seed: 33,
      states: true,
    },
  ] satisfies {
    name: string;
    seed: number;
    shape: EventLogShape;
    states: boolean;
  }[])(
    "guard event log ($name) with edits, pruning and sweeps yields identical deltas",
    async ({ seed, shape, states }) => {
      await withTestHarness(SMALL_WINDOWS, async (harness) => {
        const rng = createRng(seed);
        const provider = states ? registerGuardProvider(harness) : null;
        const log = createThreadLog({
          harness,
          providerId: provider?.providerId ?? "codex",
          rng,
          shape,
        });
        for (let step = 0; step < 30; step += 1) log.step();
        const checker = createDifferentialChecker(harness, log.threadId);
        checker.check("after prefix");
        for (let operation = 0; operation < 80; operation += 1) {
          const roll = rng();
          let label: string;
          if (roll < 0.75) {
            log.step();
            label = "step";
          } else if (roll < 0.82) {
            label = `edit ${log.editLatestMessage()}`;
          } else if (roll < 0.88) {
            label = `prune ${log.prune()}`;
          } else if (roll < 0.92) {
            log.rename();
            label = "rename";
          } else if (roll < 0.96) {
            label = `sweep ${log.sweepExpiredOutputs()}`;
          } else {
            label = `clock ${log.advanceClockPastRetention()}`;
          }
          checker.check(`seed ${seed} op ${operation} ${label}`);
        }
        log.finishOpenWork();
        checker.check(`seed ${seed} finish`);
      });
    },
    120_000,
  );
});

const SOURCE_DB = process.env.BB_TIMELINE_HISTORY_DB;
const REPLAY_STEPS = Number(process.env.BB_TIMELINE_DIFFERENTIAL_STEPS ?? 200);

interface RecordedEventRow {
  createdAt: number;
  data: string;
  itemId: string | null;
  itemKind: string | null;
  parentToolCallId: string | null;
  providerThreadId: string | null;
  turnId: string | null;
  type: string;
}

function readRecordedThreadEvents(source: string): RecordedEventRow[] {
  const directory = mkdtempSync(join(tmpdir(), "bb-timeline-differential-"));
  const copy = join(directory, "bb.db");
  try {
    const sourceDb = new Database(source, {
      readonly: true,
      fileMustExist: true,
    });
    try {
      sourceDb.prepare("VACUUM INTO ?").run(copy);
    } finally {
      sourceDb.close();
    }
    const db = new Database(copy, { readonly: true });
    try {
      const filter = process.env.BB_TIMELINE_HISTORY_THREADS?.split(",")[0];
      const threadId =
        filter ??
        db
          .prepare<[], { threadId: string }>(
            "SELECT thread_id AS threadId FROM events GROUP BY thread_id ORDER BY count(*) DESC LIMIT 1",
          )
          .get()?.threadId;
      if (threadId === undefined) return [];
      return db
        .prepare<[string], RecordedEventRow>(
          `SELECT created_at AS createdAt, data, item_id AS itemId, item_kind AS itemKind,
             parent_tool_call_id AS parentToolCallId, provider_thread_id AS providerThreadId,
             turn_id AS turnId, type
           FROM events WHERE thread_id = ? ORDER BY sequence`,
        )
        .all(threadId);
    } finally {
      db.close();
    }
  } finally {
    rmSync(directory, { force: true, recursive: true });
  }
}

function appendRecordedEvents(
  db: DbConnection,
  threadId: string,
  rows: readonly RecordedEventRow[],
): void {
  if (rows.length === 0) return;
  const start = getLatestThreadSequence(db, { threadId });
  insertEvents(
    db,
    noopNotifier,
    rows.map((row, index) => ({
      createdAt: row.createdAt,
      data: row.data,
      itemId: row.itemId,
      itemKind: row.itemKind as ThreadEventItemType | null,
      parentToolCallId: row.parentToolCallId,
      providerThreadId: row.providerThreadId,
      scope: row.turnId === null ? threadScope() : turnScope(row.turnId),
      sequence: start + index + 1,
      threadId,
      type: row.type as ThreadEventType,
    })),
  );
}

describe.skipIf(SOURCE_DB === undefined)(
  "timeline push differential: recorded thread replay",
  () => {
    it("replays the recorded tail event by event with identical deltas", async () => {
      const rows = readRecordedThreadEvents(SOURCE_DB!);
      await withTestHarness(async (harness) => {
        const threadId = seedActiveThread(harness);
        const prefix = Math.max(0, rows.length - REPLAY_STEPS);
        for (let offset = 0; offset < prefix; offset += 2_000) {
          appendRecordedEvents(
            harness.db,
            threadId,
            rows.slice(offset, Math.min(prefix, offset + 2_000)),
          );
        }
        const checker = createDifferentialChecker(harness, threadId);
        checker.check(`after ${prefix} recorded events`);
        for (const [index, row] of rows.slice(prefix).entries()) {
          appendRecordedEvents(harness.db, threadId, [row]);
          checker.check(`recorded event ${prefix + index} ${row.type}`);
        }
        const idle = createDifferentialChecker(harness, threadId, () => "idle");
        idle.check("idle status after replay");
      });
    }, 600_000);
  },
);
