import Database from "better-sqlite3";
import { performance } from "node:perf_hooks";
import { Session } from "node:inspector/promises";
import { writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { threadCpuUsage } from "node:process";
import { buildHistoryFixture } from "@bb/db/history-fixture";
import {
  groupHostDaemonEvents,
  type HostDaemonEventEnvelope,
} from "@bb/host-daemon-contract";
import { turnScope, type ThreadEvent } from "@bb/domain";
import { afterAll, describe, expect, it } from "vitest";
import { internalAuthHeaders } from "../helpers/commands.js";
import { seedSession } from "../helpers/seed.js";
import {
  createTestAppHarness,
  type TestAppHarness,
} from "../helpers/test-app.js";

const ENABLED = process.env.BB_INGEST_BENCH === "1";
const POSTS = Number(process.env.BB_INGEST_BENCH_POSTS ?? 400);
const STREAMS = Number(process.env.BB_INGEST_BENCH_STREAMS ?? 4);
const RECORD_PREPARES = process.env.BB_INGEST_BENCH_PREPARES === "1";
const PROFILE_PATH = process.env.BB_INGEST_BENCH_PROFILE;

interface StreamThread {
  threadId: string;
  providerThreadId: string;
  turnId: string;
  itemId: string;
}

const prepareCallers = new Map<string, number>();
const originalPrepare = Database.prototype.prepare;
if (ENABLED && RECORD_PREPARES) {
  Database.prototype.prepare = function prepare(
    this: Database.Database,
    source: string,
  ) {
    const stack = (new Error().stack ?? "").split("\n").slice(2, 9);
    const caller = stack
      .map((line) => line.trim())
      .filter((line) => !line.includes("node_modules"))
      .slice(0, 3)
      .join(" <- ");
    const key = `${source.replace(/\s+/g, " ").slice(0, 120)} @ ${caller}`;
    prepareCallers.set(key, (prepareCallers.get(key) ?? 0) + 1);
    return originalPrepare.call(this, source);
  } as typeof Database.prototype.prepare;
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
  const body = await response.text();
  if (!response.ok) throw new Error(`${response.status} ${body}`);
}

describe.skipIf(!ENABLED)("ingest stream micro-benchmark", () => {
  let harness: TestAppHarness | null = null;

  afterAll(async () => {
    Database.prototype.prepare = originalPrepare;
    await harness?.cleanup();
  });

  it("posts DS-F shaped delta batches", async () => {
    harness = await createTestAppHarness();
    const fixture = buildHistoryFixture(harness.db, {
      historyTurns: 20,
      longTurnSteps: 5,
      neighborThreads: STREAMS,
      neighborTurns: 3,
      providerId: "codex",
    });
    const session = seedSession(harness.deps, fixture.hostId);
    const streams: StreamThread[] = fixture.neighborThreadIds
      .slice(0, STREAMS)
      .map((threadId, index) => ({
        threadId,
        providerThreadId: `provider-neighbor-${index}`,
        turnId: `bench-turn-${index}`,
        itemId: `bench-item-${index}`,
      }));
    const start: HostDaemonEventEnvelope[] = streams.flatMap((stream) => {
      const scope = turnScope(stream.turnId);
      const events: ThreadEvent[] = [
        {
          type: "turn/started",
          threadId: stream.threadId,
          providerThreadId: stream.providerThreadId,
          scope,
        },
        {
          type: "item/started",
          threadId: stream.threadId,
          providerThreadId: stream.providerThreadId,
          scope,
          item: { type: "agentMessage", id: stream.itemId, text: "" },
        },
      ];
      return events.map((event) => ({ threadId: stream.threadId, event }));
    });
    await postEvents(harness, session.id, start);
    const delta = "chunk of streamed text from the scripted provider. ".repeat(
      5,
    );
    const batch = (): HostDaemonEventEnvelope[] =>
      streams.map((stream) => ({
        threadId: stream.threadId,
        event: {
          type: "item/agentMessage/delta",
          threadId: stream.threadId,
          providerThreadId: stream.providerThreadId,
          scope: turnScope(stream.turnId),
          itemId: stream.itemId,
          delta,
        },
      }));
    for (let i = 0; i < 50; i += 1)
      await postEvents(harness, session.id, batch());
    prepareCallers.clear();
    const inspector = PROFILE_PATH ? new Session() : null;
    if (inspector) {
      inspector.connect();
      await inspector.post("Profiler.enable");
      await inspector.post("Profiler.setSamplingInterval", { interval: 100 });
      await inspector.post("Profiler.start");
    }
    const cpu0 = threadCpuUsage();
    const t0 = performance.now();
    for (let i = 0; i < POSTS; i += 1) {
      await postEvents(harness, session.id, batch());
    }
    const wallMs = performance.now() - t0;
    const cpu = threadCpuUsage(cpu0);
    const cpuMs = (cpu.user + cpu.system) / 1000;
    if (inspector && PROFILE_PATH) {
      const { profile } = await inspector.post("Profiler.stop");
      writeFileSync(PROFILE_PATH, JSON.stringify(profile));
      inspector.disconnect();
    }
    const finish: HostDaemonEventEnvelope[] = streams.flatMap((stream) => {
      const scope = turnScope(stream.turnId);
      const events: ThreadEvent[] = [
        {
          type: "item/completed",
          threadId: stream.threadId,
          providerThreadId: stream.providerThreadId,
          scope,
          item: { type: "agentMessage", id: stream.itemId, text: "done" },
        },
        {
          type: "turn/completed",
          threadId: stream.threadId,
          providerThreadId: stream.providerThreadId,
          scope,
          status: "completed",
          providerCheckpointId: `bench-checkpoint-${stream.turnId}`,
        },
      ];
      return events.map((event) => ({ threadId: stream.threadId, event }));
    });
    await postEvents(harness, session.id, finish);
    const idMap = new Map<string, string>();
    for (const table of ["hosts", "projects", "environments", "threads"]) {
      for (const row of harness.db.$client
        .prepare(`SELECT id FROM ${table} ORDER BY rowid`)
        .all() as Array<{ id: string }>) {
        idMap.set(row.id, `${table}#${idMap.size}`);
      }
    }
    const normalize = (value: unknown): string => {
      let text = JSON.stringify(value);
      for (const [id, label] of idMap) text = text.replaceAll(id, label);
      return text.replace(/\b1[78]\d{11}\b/g, "<time>");
    };
    const digest = createHash("sha256");
    const dump: string[] = [];
    for (const [label, source] of [
      [
        "events",
        "SELECT thread_id, environment_id, scope_kind, turn_id, provider_thread_id, sequence, type, item_id, item_kind, parent_tool_call_id, data FROM events ORDER BY rowid",
      ],
      [
        "search",
        "SELECT thread_id, source_kind, source_key, source_seq, text FROM thread_search_segments ORDER BY thread_id, source_key",
      ],
      ["pruning_work", "SELECT * FROM thread_pruning_work"],
      ["threads", "SELECT status, failure_kind FROM threads ORDER BY rowid"],
    ] as const) {
      for (const row of harness.db.$client.prepare(source).raw().all()) {
        const line = `${label} ${normalize(row)}`;
        dump.push(line);
      }
    }
    dump.sort();
    digest.update(dump.join("\n"));
    if (process.env.BB_INGEST_BENCH_DUMP) {
      writeFileSync(process.env.BB_INGEST_BENCH_DUMP, dump.join("\n"));
    }
    const lines = [
      `INGEST_DIGEST ${digest.digest("hex")}`,
      `INGEST_BENCH posts=${POSTS} streams=${STREAMS} wallMs=${wallMs.toFixed(1)} cpuMs=${cpuMs.toFixed(1)} perPostCpuUs=${((cpuMs / POSTS) * 1000).toFixed(0)} native=${process.env.MX_NATIVE ?? "default"}`,
    ];
    if (RECORD_PREPARES) {
      for (const [key, count] of [...prepareCallers].sort(
        (a, b) => b[1] - a[1],
      )) {
        lines.push(`PREPARE ${count} ${key}`);
      }
    }
    process.stdout.write(`${lines.join("\n")}\n`);
    expect(wallMs).toBeGreaterThan(0);
  }, 300_000);
});
