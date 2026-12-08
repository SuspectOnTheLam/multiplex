import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildHistoryFixture } from "@bb/db/history-fixture";
import { getStoredTurnStartedSequence } from "@bb/db";
import {
  groupHostDaemonEvents,
  type HostDaemonEventEnvelope,
} from "@bb/host-daemon-contract";
import { turnScope } from "@bb/domain";
import { afterEach, describe, expect, it, vi } from "vitest";
import { internalAuthHeaders } from "../helpers/commands.js";
import { seedSession } from "../helpers/seed.js";
import {
  createTestAppHarness,
  type TestAppHarness,
} from "../helpers/test-app.js";

interface RecordedBoundary {
  event: "started" | "completed";
  threadId: string;
  turnId: string;
  sequence: number;
  startedSequence?: number | null;
  status?: string;
}

const globals = globalThis as Record<string, unknown>;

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

async function installRecorder(harness: TestAppHarness, workDir: string) {
  const rootDir = join(workDir, "bb-plugin-turn-recorder");
  await mkdir(rootDir, { recursive: true });
  await writeFile(
    join(rootDir, "package.json"),
    JSON.stringify({
      name: "bb-plugin-turn-recorder",
      version: "0.1.0",
      bb: {
        name: "Turn recorder",
        description: "Records turn boundaries.",
        branding: { icon: "Zap" },
        server: "./server.ts",
      },
    }),
  );
  await writeFile(
    join(rootDir, "server.ts"),
    `
      export default function plugin(bb: any) {
        bb.events.on("experimental_turn.started", (event: any) => {
          (globalThis as any).__turns.push({
            event: "started",
            threadId: event.thread.id,
            turnId: event.turnId,
            sequence: event.sequence,
          });
        });
        bb.events.on("experimental_turn.completed", (event: any) => {
          (globalThis as any).__turns.push({
            event: "completed",
            threadId: event.thread.id,
            turnId: event.turnId,
            sequence: event.sequence,
            startedSequence: event.startedSequence,
            status: event.status,
          });
        });
      }
    `,
  );
  const entry = await harness.pluginService.installPath(rootDir);
  expect(entry.status).toBe("running");
}

describe("plugin turn boundary events", () => {
  let harness: TestAppHarness | null = null;
  let workDir: string | null = null;

  afterEach(async () => {
    await harness?.pluginService.stop();
    await harness?.cleanup();
    harness = null;
    if (workDir !== null) await rm(workDir, { recursive: true, force: true });
    workDir = null;
    delete globals.__turns;
  });

  it("announces each top-level turn's start and end with its stored sequences", async () => {
    const recorded: RecordedBoundary[] = [];
    globals.__turns = recorded;
    harness = await createTestAppHarness();
    workDir = await mkdtemp(join(tmpdir(), "bb-turn-boundaries-"));
    await installRecorder(harness, workDir);
    const fixture = buildHistoryFixture(harness.db, {
      historyTurns: 1,
      longTurnSteps: 1,
      neighborThreads: 1,
      neighborTurns: 1,
      providerId: "codex",
    });
    const session = seedSession(harness.deps, fixture.hostId);
    const threadId = fixture.neighborThreadIds[0]!;
    const providerThreadId = "provider-turn-boundaries";
    const envelope = (
      event: HostDaemonEventEnvelope["event"],
    ): HostDaemonEventEnvelope => ({ threadId, event });

    await postEvents(harness, session.id, [
      envelope({
        type: "turn/started",
        threadId,
        providerThreadId,
        scope: turnScope("boundary-turn"),
      }),
      envelope({
        type: "turn/started",
        threadId,
        providerThreadId,
        parentToolCallId: "tool-call-1",
        scope: turnScope("boundary-subagent-turn"),
      }),
      envelope({
        type: "turn/completed",
        threadId,
        providerThreadId,
        scope: turnScope("boundary-subagent-turn"),
        status: "completed",
      }),
      envelope({
        type: "turn/completed",
        threadId,
        providerThreadId,
        scope: turnScope("boundary-turn"),
        status: "interrupted",
      }),
    ]);

    await vi.waitFor(() => expect(recorded).toHaveLength(2));
    const startedSequence = getStoredTurnStartedSequence(harness.db, {
      threadId,
      turnId: "boundary-turn",
    });
    expect(startedSequence).not.toBeNull();
    const [started, completed] = recorded;
    expect(started).toEqual({
      event: "started",
      threadId,
      turnId: "boundary-turn",
      sequence: startedSequence,
    });
    expect(completed).toMatchObject({
      event: "completed",
      threadId,
      turnId: "boundary-turn",
      startedSequence,
      status: "interrupted",
    });
    expect(completed!.sequence).toBeGreaterThan(startedSequence!);
  });
});
