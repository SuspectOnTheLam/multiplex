import { createMigratedConnection } from "../../src/testing.js";
import { buildHistoryFixture } from "../../src/history-fixture.js";
import {
  appendStoredThreadEventsInTransaction,
  createEnvironment,
  createProject,
  createThread,
  getHighWaterMarks,
  listActiveBackgroundTaskCountsByThreadIds,
  listStoredTurnCompletedKeys,
  listStoredTurnStartedKeys,
  listThreadEnvironmentAssignmentsOnHost,
  noopNotifier,
  upsertHost,
  type DbConnection,
} from "@bb/db";
import { turnScope } from "@bb/domain";
import { describe, expect, it, vi } from "vitest";

interface World {
  db: DbConnection;
  hostId: string;
  otherHostThreadIds: string[];
  threadIds: string[];
  unassignedThreadIds: string[];
  turnKeys: Array<{ threadId: string; turnId: string }>;
}

function buildWorld(): World {
  const db = createMigratedConnection();
  const fixture = buildHistoryFixture(db, {
    historyTurns: 3,
    longTurnSteps: 1,
    neighborThreads: 40,
    neighborTurns: 2,
    providerId: "codex",
  });
  const otherHost = upsertHost(db, noopNotifier, { name: "other-host" });
  const { project } = createProject(db, noopNotifier, {
    name: "other",
    source: { type: "local_path", hostId: otherHost.id, path: "/other" },
  });
  const environment = createEnvironment(db, noopNotifier, {
    projectId: project.id,
    hostId: otherHost.id,
    path: "/other",
    providerOwnsPath: false,
    status: "ready",
  });
  const otherHostThreadIds = [0, 1, 2].map(
    () =>
      createThread(db, noopNotifier, {
        projectId: project.id,
        environmentId: environment.id,
        providerId: "codex",
      }).id,
  );
  const unassignedThreadIds = [0, 1].map(
    () =>
      createThread(db, noopNotifier, {
        projectId: fixture.projectId,
        providerId: "codex",
      }).id,
  );
  const threadIds = [
    fixture.threadId,
    fixture.liveTurn.threadId,
    ...fixture.neighborThreadIds,
  ];
  const turnKeys = db.$client
    .prepare(
      "SELECT DISTINCT thread_id AS threadId, turn_id AS turnId FROM events WHERE turn_id IS NOT NULL ORDER BY thread_id, turn_id",
    )
    .all() as Array<{ threadId: string; turnId: string }>;
  const taskTypes = ["local_bash", "local_agent", "local_workflow"];
  db.transaction((tx) =>
    appendStoredThreadEventsInTransaction(
      tx,
      turnKeys.slice(0, 9).map((key, index) => ({
        threadId: key.threadId,
        providerThreadId: "provider-open-tasks",
        scope: turnScope(key.turnId),
        type: "item/started" as const,
        data: {
          providerThreadId: "provider-open-tasks",
          item: {
            type: "backgroundTask" as const,
            id: `open-task-${index}`,
            taskType: taskTypes[index % taskTypes.length]!,
            description: "pnpm dev",
            skipTranscript: false,
            foreground: false,
            status: "pending" as const,
            taskStatus: "running" as const,
          },
        },
      })),
    ),
  );
  return {
    db,
    hostId: fixture.hostId,
    otherHostThreadIds,
    threadIds,
    unassignedThreadIds,
    turnKeys,
  };
}

function referenceHighWaterMarks(
  db: DbConnection,
  threadIds: readonly string[],
): Record<string, number> {
  const statement = db.$client.prepare(
    "SELECT MAX(sequence) AS maxSeq FROM events WHERE thread_id = ?",
  );
  const result: Record<string, number> = {};
  for (const threadId of threadIds) {
    const row = statement.get(threadId) as { maxSeq: number | null };
    if (row.maxSeq !== null) result[threadId] = row.maxSeq;
  }
  return result;
}

function referenceTurnKeys(
  db: DbConnection,
  keys: ReadonlyArray<{ threadId: string; turnId: string }>,
  type: "turn/started" | "turn/completed",
): string[] {
  const statement = db.$client.prepare(
    "SELECT thread_id AS threadId, turn_id AS turnId FROM events WHERE type = ? AND thread_id = ? AND turn_id = ?",
  );
  const seen = new Set<string>();
  const rows: string[] = [];
  for (const key of keys) {
    const id = `${key.threadId}\0${key.turnId}`;
    if (seen.has(id)) continue;
    seen.add(id);
    for (const row of statement.all(type, key.threadId, key.turnId) as Array<{
      threadId: string;
      turnId: string;
    }>) {
      rows.push(`${row.threadId}\0${row.turnId}`);
    }
  }
  return rows.sort();
}

function referenceAssignments(
  db: DbConnection,
  hostId: string,
  threadIds: readonly string[],
): string[] {
  const statement = db.$client.prepare(
    "SELECT threads.id AS threadId, environments.id AS environmentId FROM threads JOIN environments ON threads.environment_id = environments.id WHERE threads.id = ? AND environments.host_id = ?",
  );
  return threadIds
    .flatMap(
      (threadId) =>
        statement.all(threadId, hostId) as Array<{
          threadId: string;
          environmentId: string;
        }>,
    )
    .map((row) => `${row.threadId}:${row.environmentId}`)
    .sort();
}

const SIZES = [1, 2, 3, 4, 8, 31, 32, 33, 40] as const;

describe("ingest hot-path statements", () => {
  const world = buildWorld();
  const { db } = world;
  const unknownIds = ["missing-thread-a", "missing-thread-b"];

  it.each(SIZES)(
    "getHighWaterMarks matches a per-thread MAX(sequence) for %i threads",
    (size) => {
      const ids = [...world.threadIds, ...unknownIds].slice(0, size);
      expect(getHighWaterMarks(db, ids)).toEqual(
        referenceHighWaterMarks(db, ids),
      );
      expect(db.transaction((tx) => getHighWaterMarks(tx, ids))).toEqual(
        referenceHighWaterMarks(db, ids),
      );
    },
  );

  it("getHighWaterMarks sees rows written earlier in the same transaction", () => {
    const ids = world.threadIds.slice(0, 4);
    const before = referenceHighWaterMarks(db, ids);
    const target = ids[2]!;
    db.transaction((tx) => {
      db.$client
        .prepare(
          "UPDATE events SET sequence = sequence + 1000 WHERE thread_id = ? AND sequence = ?",
        )
        .run(target, before[target]);
      expect(getHighWaterMarks(tx, ids)[target]).toBe(before[target]! + 1000);
      db.$client
        .prepare(
          "UPDATE events SET sequence = sequence - 1000 WHERE thread_id = ? AND sequence = ?",
        )
        .run(target, before[target]! + 1000);
    });
    expect(getHighWaterMarks(db, ids)).toEqual(before);
  });

  it.each([1, 2, 4, 32, 33, 64, 300] as const)(
    "turn key lookups match the reference for %i keys",
    (size) => {
      const keys = Array.from({ length: size }, (_, index) => {
        const key = world.turnKeys[index % world.turnKeys.length]!;
        return index % 5 === 4
          ? { threadId: key.threadId, turnId: `missing-${index}` }
          : key;
      });
      const started = listStoredTurnStartedKeys(db, { keys })
        .map((key) => `${key.threadId}\0${key.turnId}`)
        .sort();
      const completed = listStoredTurnCompletedKeys(db, { keys })
        .map((key) => `${key.threadId}\0${key.turnId}`)
        .sort();
      expect(started).toEqual(referenceTurnKeys(db, keys, "turn/started"));
      expect(completed).toEqual(referenceTurnKeys(db, keys, "turn/completed"));
      expect(started.length).toBeGreaterThan(0);
    },
  );

  it.each(SIZES)(
    "thread ownership lookup matches the reference for %i threads",
    (size) => {
      const ids = [
        ...world.otherHostThreadIds.slice(0, 1),
        ...world.unassignedThreadIds.slice(0, 1),
        ...world.threadIds,
      ].slice(0, size);
      const actual = listThreadEnvironmentAssignmentsOnHost(db, {
        hostId: world.hostId,
        threadIds: ids,
      })
        .map((row) => `${row.threadId}:${row.environmentId}`)
        .sort();
      expect(actual).toEqual(referenceAssignments(db, world.hostId, ids));
    },
  );

  it("active background task counts agree between cached and uncached batch shapes", () => {
    const allIds = [
      ...world.threadIds,
      ...world.otherHostThreadIds,
      ...unknownIds,
    ];
    expect(allIds.length).toBeGreaterThan(32);
    const uncached = listActiveBackgroundTaskCountsByThreadIds(db, {
      threadIds: allIds,
    });
    expect(uncached.length).toBeGreaterThan(0);
    const perThread = allIds.flatMap((threadId) =>
      listActiveBackgroundTaskCountsByThreadIds(db, { threadIds: [threadId] }),
    );
    expect(
      [...perThread].sort((left, right) =>
        left.threadId < right.threadId ? -1 : 1,
      ),
    ).toEqual(uncached);
    for (const size of [2, 3, 8, 32]) {
      const ids = allIds.slice(0, size);
      expect(
        listActiveBackgroundTaskCountsByThreadIds(db, { threadIds: ids }),
      ).toEqual(uncached.filter((row) => ids.includes(row.threadId)));
    }
  });

  it("reuses prepared statements for repeated batch shapes", () => {
    const ids = world.threadIds.slice(0, 4);
    const keys = world.turnKeys.slice(0, 4);
    const run = () => {
      getHighWaterMarks(db, ids);
      db.transaction((tx) => {
        getHighWaterMarks(tx, ids);
        listStoredTurnStartedKeys(tx, { keys });
      });
      listStoredTurnStartedKeys(db, { keys });
      listThreadEnvironmentAssignmentsOnHost(db, {
        hostId: world.hostId,
        threadIds: ids,
      });
      listActiveBackgroundTaskCountsByThreadIds(db, { threadIds: ids });
    };
    run();
    const prepare = vi.spyOn(db.$client, "prepare");
    try {
      run();
      run();
      expect(prepare).not.toHaveBeenCalled();
    } finally {
      prepare.mockRestore();
    }
  });
});
