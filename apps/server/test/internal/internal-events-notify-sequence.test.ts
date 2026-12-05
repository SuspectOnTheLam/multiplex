import { buildHistoryFixture } from "@bb/db/history-fixture";
import { getLatestThreadSequence } from "@bb/db";
import {
  groupHostDaemonEvents,
  type HostDaemonEventEnvelope,
} from "@bb/host-daemon-contract";
import { turnScope, type ThreadEvent } from "@bb/domain";
import { afterEach, describe, expect, it, vi } from "vitest";
import { internalAuthHeaders } from "../helpers/commands.js";
import { seedSession } from "../helpers/seed.js";
import {
  createTestAppHarness,
  type TestAppHarness,
} from "../helpers/test-app.js";

interface StreamThread {
  threadId: string;
  providerThreadId: string;
  turnId: string;
  itemId: string;
}

async function postEvents(
  harness: TestAppHarness,
  sessionId: string,
  events: HostDaemonEventEnvelope[],
): Promise<void> {
  const response = await harness.app.request("/internal/session/events", {
    method: "POST",
    headers: internalAuthHeaders(harness),
    body: JSON.stringify({
      sessionId,
      eventGroups: groupHostDaemonEvents(events),
    }),
  });
  if (!response.ok) {
    throw new Error(`${response.status} ${await response.text()}`);
  }
}

function envelope(
  stream: StreamThread,
  event: ThreadEvent,
): HostDaemonEventEnvelope {
  return { threadId: stream.threadId, event };
}

describe("daemon event notifications", () => {
  let harness: TestAppHarness | null = null;

  afterEach(async () => {
    await harness?.cleanup();
    harness = null;
  });

  it("announce the stored high-water mark of every appended thread", async () => {
    harness = await createTestAppHarness();
    const fixture = buildHistoryFixture(harness.db, {
      historyTurns: 2,
      longTurnSteps: 1,
      neighborThreads: 5,
      neighborTurns: 2,
      providerId: "codex",
    });
    const session = seedSession(harness.deps, fixture.hostId);
    const streams: StreamThread[] = fixture.neighborThreadIds.map(
      (threadId, index) => ({
        threadId,
        providerThreadId: `provider-neighbor-${index}`,
        turnId: `notify-turn-${index}`,
        itemId: `notify-item-${index}`,
      }),
    );
    const notifications: Array<{
      expected: number;
      sequence: unknown;
      threadId: string;
    }> = [];
    const db = harness.db;
    const notifyThread = harness.hub.notifyThread.bind(harness.hub);
    vi.spyOn(harness.hub, "notifyThread").mockImplementation(
      (threadId, changes, details) => {
        if (changes.includes("events-appended")) {
          notifications.push({
            expected: getLatestThreadSequence(db, { threadId }),
            sequence: details?.timelineSequence,
            threadId,
          });
        }
        return notifyThread(threadId, changes, details);
      },
    );

    const batches: HostDaemonEventEnvelope[][] = [
      streams.flatMap((stream) => [
        envelope(stream, {
          type: "turn/started",
          threadId: stream.threadId,
          providerThreadId: stream.providerThreadId,
          scope: turnScope(stream.turnId),
        }),
        envelope(stream, {
          type: "item/started",
          threadId: stream.threadId,
          providerThreadId: stream.providerThreadId,
          scope: turnScope(stream.turnId),
          item: { type: "agentMessage", id: stream.itemId, text: "" },
        }),
      ]),
      streams.slice(0, 3).flatMap((stream, index) =>
        Array.from({ length: index + 1 }, (_, deltaIndex) =>
          envelope(stream, {
            type: "item/agentMessage/delta",
            threadId: stream.threadId,
            providerThreadId: stream.providerThreadId,
            scope: turnScope(stream.turnId),
            itemId: stream.itemId,
            delta: `delta ${deltaIndex}`,
          }),
        ),
      ),
      [
        envelope(streams[0]!, {
          type: "turn/started",
          threadId: streams[0]!.threadId,
          providerThreadId: streams[0]!.providerThreadId,
          scope: turnScope(streams[0]!.turnId),
        }),
        envelope(streams[1]!, {
          type: "thread/tokenUsage/updated",
          threadId: streams[1]!.threadId,
          providerThreadId: streams[1]!.providerThreadId,
          scope: turnScope("never-started"),
          tokenUsage: {
            total: {
              totalTokens: 10,
              inputTokens: 5,
              cachedInputTokens: 0,
              outputTokens: 5,
              reasoningOutputTokens: 0,
            },
            last: {
              totalTokens: 10,
              inputTokens: 5,
              cachedInputTokens: 0,
              outputTokens: 5,
              reasoningOutputTokens: 0,
            },
            modelContextWindow: null,
          },
        }),
        envelope(streams[2]!, {
          type: "item/agentMessage/delta",
          threadId: streams[2]!.threadId,
          providerThreadId: streams[2]!.providerThreadId,
          scope: turnScope(streams[2]!.turnId),
          itemId: streams[2]!.itemId,
          delta: "after the skipped events",
        }),
      ],
      streams.flatMap((stream) => [
        envelope(stream, {
          type: "item/completed",
          threadId: stream.threadId,
          providerThreadId: stream.providerThreadId,
          scope: turnScope(stream.turnId),
          item: { type: "agentMessage", id: stream.itemId, text: "done" },
        }),
        envelope(stream, {
          type: "turn/completed",
          threadId: stream.threadId,
          providerThreadId: stream.providerThreadId,
          scope: turnScope(stream.turnId),
          status: "completed",
          providerCheckpointId: `checkpoint-${stream.turnId}`,
        }),
      ]),
    ];

    for (const batch of batches) {
      notifications.length = 0;
      await postEvents(harness, session.id, batch);
      const appendedThreadIds = new Set(
        notifications.map((entry) => entry.threadId),
      );
      expect(appendedThreadIds.size).toBeGreaterThan(0);
      for (const entry of notifications) {
        expect(entry.sequence).toBe(entry.expected);
      }
    }
  });
});
