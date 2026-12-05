// DS-B / DS-B-tools seeder: one very long bb thread (bb DB schema; the fork keeps it).
//
// Derived from bb's packages/scripts/src/lib/seed-perf-fixture.ts (createRng, the
// sentence pools, makeOutput, makeDiff, makeAgentMarkdown and the event shapes of
// buildThreadEvents), MIT License, Copyright (c) 2026 Michael Yong (see ../../LICENSE).
// Changes: no 9,000-event per-thread cap (buildThreadEventTargets is not used);
// the thread is driven by an explicit turn count; "--items-per-turn a..b" draws
// a..b tool items per turn and ends every turn with exactly one agent message
// (so 5,000 turns = 5,000 user + 5,000 agent messages); "--items-per-turn stock"
// keeps the stock 8..60 item budget with the stock item mix (DS-B-tools);
// timestamps come from a fixed --now so the content is deterministic.
//
// Run from the repository root (it imports the repo's packages/db from source):
//   NODE_ENV=development node --conditions=source --import tsx bench/seed/seed-huge-thread.mts \
//     --data-dir <dir> --turns 5000 --items-per-turn 2..6 --seed 1
// (bench/seed/index.ts does this for you.)
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { homedir } from "node:os";
import { fileURLToPath } from "node:url";

const REPO = resolve(
  process.env.BENCH_REPO ??
    join(dirname(fileURLToPath(import.meta.url)), "..", ".."),
);
const db_ = await import(join(REPO, "packages/db/src/index.ts"));
const cfg_ = await import(join(REPO, "packages/config/src/runtime.ts"));
const {
  createConnection,
  migrate,
  environments,
  events,
  hosts,
  projectSources,
  projects,
  promptHistoryEntries,
  threadSearchSegments,
  threads,
} = db_;

const DAY_MS = 24 * 60 * 60 * 1000;
const ID_ALPHABET = "23456789abcdefghijkmnpqrstuvwxyz";
const CHUNK = 500;

const USER_SENTENCES = [
  "Can you take a look at this and fix it?",
  "The tests started failing after the last merge.",
  "Please keep the public API unchanged.",
  "Add tests for the edge cases too.",
  "I think the bug is in the retry logic.",
  "Make sure the build stays green.",
  "Ship it behind a feature flag first.",
  "Also update the docs while you are in there.",
  "The repro steps are in the linked issue.",
  "Keep the change small and focused.",
];
const AGENT_SENTENCES = [
  "I looked at the failing test and found the root cause.",
  "The handler dropped the abort signal, so retries piled up.",
  "I moved the parsing to the boundary and typed the result.",
  "All unit tests pass locally now.",
  "The change is small and keeps the public API stable.",
  "I added a regression test that fails on the old code.",
  "Type checking passes across the affected packages.",
  "The query now uses the covering index instead of a scan.",
  "I verified the fix against the repro from the issue.",
  "Next I will run the integration suite to confirm.",
];
const REASONING_SENTENCES = [
  "The stack trace points at the queue consumer.",
  "I should check whether the config flag is read at startup.",
  "The failing assertion compares timestamps across zones.",
  "A binary search over commits would isolate this faster.",
  "The cache key omits the tenant id, which explains the leak.",
  "Reading the schema first will avoid a wrong guess.",
];
const OUTPUT_LINES = [
  "$ pnpm exec turbo run test --filter=@acme/core",
  "• Packages in scope: @acme/core",
  "PASS src/queue/consumer.test.ts (1.42s)",
  "PASS src/http/routes.test.ts (0.98s)",
  "FAIL src/session/store.test.ts",
  "  ● retries the flush after a transient error",
  "    expected 3, received 2",
  "Tasks: 12 successful, 1 failed",
  "warning: unused variable `attempt` at src/session/store.ts:141",
  "info: rebuilt 214 modules in 1821ms",
  "$ git status --short",
  " M src/session/store.ts",
  "installed 412 packages in 8.2s",
  "coverage: 87.4% statements, 79.1% branches",
];
const FILE_PATHS = [
  "src/session/store.ts",
  "src/queue/consumer.ts",
  "src/http/routes.ts",
  "src/ui/components/Timeline.tsx",
  "src/lib/retry.ts",
  "packages/core/src/index.ts",
  "apps/web/src/pages/settings.tsx",
  "apps/api/src/handlers/upload.ts",
];
const TOOL_NAMES = ["Read", "Edit", "Write", "TaskUpdate", "WebSearch"];

interface Rng {
  next(): number;
  int(a: number, b: number): number;
  pick<T>(v: readonly T[]): T;
  chance(p: number): boolean;
  idSuffix(): string;
  hex(n: number): string;
  uuid(): string;
}
function createRng(seed: number): Rng {
  let state = seed >>> 0;
  const next = (): number => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const int = (a: number, b: number) => a + Math.floor(next() * (b - a + 1));
  const pick = <T,>(v: readonly T[]): T => v[int(0, v.length - 1)];
  const hex = (n: number) => {
    let s = "";
    for (let i = 0; i < n; i++) s += "0123456789abcdef"[int(0, 15)];
    return s;
  };
  return {
    next,
    int,
    pick,
    hex,
    chance: (p) => next() < p,
    idSuffix: () => {
      let s = "";
      for (let i = 0; i < 10; i++)
        s += ID_ALPHABET[int(0, ID_ALPHABET.length - 1)];
      return s;
    },
    uuid: () => `${hex(8)}-${hex(4)}-7${hex(3)}-${hex(4)}-${hex(12)}`,
  };
}
const sentences = (rng: Rng, pool: readonly string[], n: number) =>
  Array.from({ length: n }, () => rng.pick(pool)).join(" ");
const makeOutput = (rng: Rng, n: number) =>
  Array.from({ length: n }, () => rng.pick(OUTPUT_LINES)).join("\n");
function makeDiff(rng: Rng, hunks: number): string {
  const path = rng.pick(FILE_PATHS);
  const lines = [
    `diff --git a/${path} b/${path}`,
    `index ${rng.hex(12)}..${rng.hex(12)} 100644`,
    `--- a/${path}`,
    `+++ b/${path}`,
  ];
  for (let h = 0; h < hunks; h++) {
    const start = rng.int(10, 400);
    lines.push(`@@ -${start},7 +${start},9 @@`);
    for (let i = 0; i < rng.int(4, 12); i++)
      lines.push(
        `${rng.pick([" ", "-", "+", "+"])}  ${rng.pick(AGENT_SENTENCES)}`,
      );
  }
  return lines.join("\n");
}
function makeAgentMarkdown(rng: Rng): string {
  const parts = [sentences(rng, AGENT_SENTENCES, rng.int(1, 3))];
  if (rng.chance(0.4))
    parts.push(
      `- ${rng.pick(AGENT_SENTENCES)}\n- ${rng.pick(AGENT_SENTENCES)}\n- ${rng.pick(AGENT_SENTENCES)}`,
    );
  if (rng.chance(0.3))
    parts.push("```ts\n" + makeOutput(rng, rng.int(3, 8)) + "\n```");
  if (rng.chance(0.5))
    parts.push(sentences(rng, AGENT_SENTENCES, rng.int(1, 4)));
  return parts.join("\n\n");
}

// ------------------------------------------------------------------ args
const argv = process.argv.slice(2);
const arg = (name: string, dflt?: string) => {
  const i = argv.indexOf(name);
  return i >= 0 ? argv[i + 1] : dflt;
};
const dataDir = resolve(arg("--data-dir")!);
const turns = Number(arg("--turns", "5000"));
const ipt = arg("--items-per-turn", "2..6")!;
const stock = ipt === "stock";
const [ipMin, ipMax] = stock ? [8, 60] : ipt.split("..").map(Number);
const seed = Number(arg("--seed", "1"));
const nowMs = Number(arg("--now", String(Date.UTC(2026, 11, 1))));
const title = arg(
  "--title",
  stock ? "DS-B-tools: tool-heavy thread" : "DS-B: 10k-message thread",
)!;
if (
  !dataDir ||
  [".bb", ".bb-dev", ".multiplex", ".multiplex-dev"].some(
    (d) => resolve(dataDir) === resolve(join(homedir(), d)),
  )
)
  throw new Error(
    "refusing: need a --data-dir that is not a real bb/Multiplex data dir",
  );

const rng = createRng(seed);
const hostIdPath = join(dataDir, "host-id");
const hostId = existsSync(hostIdPath)
  ? readFileSync(hostIdPath, "utf8").trim()
  : "host_seedfixture";
const db = createConnection(cfg_.resolveDataDirDatabasePath({ dataDir }));
migrate(db);

const fixtureStart = nowMs - 30 * DAY_MS;
db.insert(hosts)
  .values({
    id: hostId,
    name: "seed-host",
    type: "persistent",
    maxPermissionMode: "full",
    lastSeenAt: nowMs,
    createdAt: fixtureStart,
    updatedAt: nowMs,
  })
  .onConflictDoNothing()
  .run();

const projectName = stock ? "huge-tools" : "huge-thread";
const workspacePath = join(dataDir, "seed-workspaces", projectName);
const projectId = `proj_${rng.idSuffix()}`;
const envId = `env_${rng.idSuffix()}`;
const threadId = `thr_${rng.idSuffix()}`;
const startAt = fixtureStart + DAY_MS;
const endAt = nowMs - 60 * 60 * 1000;
db.transaction((tx: any) => {
  tx.insert(projects)
    .values({
      id: projectId,
      kind: "standard",
      name: projectName,
      gitRemoteUrl: `https://github.com/seed-fixture/${projectName}.git`,
      sortKey: "V",
      createdAt: fixtureStart,
      updatedAt: nowMs,
    })
    .run();
  tx.insert(projectSources)
    .values({
      id: `src_${rng.idSuffix()}`,
      projectId,
      type: "local_path",
      hostId,
      path: workspacePath,
      isDefault: true,
      createdAt: fixtureStart,
      updatedAt: fixtureStart,
    })
    .run();
  tx.insert(environments)
    .values({
      id: envId,
      name: null,
      projectId,
      hostId,
      path: workspacePath,
      isGitRepo: true,
      branchName: "main",
      baseBranch: null,
      defaultBranch: "main",
      mergeBaseBranch: null,
      environmentProviderId: null,
      environmentProviderSelection: null,
      environmentProviderInstanceKey: null,
      status: "ready",
      createdAt: fixtureStart,
      updatedAt: nowMs,
    })
    .run();
  tx.insert(threads)
    .values({
      id: threadId,
      projectId,
      environmentId: envId,
      providerId: "claude-code",
      title,
      titleFallback: title,
      status: "idle",
      originKind: null,
      visibility: "visible",
      archivedAt: null,
      pinnedAt: endAt,
      pinSortKey: "V",
      lastReadAt: endAt + 60_000,
      latestAttentionAt: endAt,
      createdAt: startAt,
      updatedAt: endAt,
    })
    .run();
});

let pending: any[] = [];
let total = 0;
const counts: Record<string, number> = {};
const flush = () => {
  if (!pending.length) return;
  const batch = pending;
  pending = [];
  db.transaction((tx: any) => {
    for (let o = 0; o < batch.length; o += CHUNK)
      tx.insert(events)
        .values(batch.slice(o, o + CHUNK))
        .run();
  });
};
const providerThreadId = rng.uuid();
const stepMs = Math.max(5, Math.floor((endAt - startAt) / (turns * 30)));
let at = startAt,
  sequence = 0;
const emit = (row: {
  type: string;
  itemId?: string;
  itemKind?: string;
  turnId?: string;
  data: object;
}): number => {
  sequence += 1;
  at += rng.int(1, stepMs);
  total += 1;
  counts[row.type] = (counts[row.type] ?? 0) + 1;
  pending.push({
    id: `evt_${rng.idSuffix()}`,
    threadId,
    environmentId: envId,
    scopeKind: row.turnId === undefined ? "thread" : "turn",
    turnId: row.turnId ?? null,
    providerThreadId:
      row.type.startsWith("client/") || row.type.startsWith("system/")
        ? null
        : providerThreadId,
    sequence,
    type: row.type,
    itemId: row.itemId ?? null,
    itemKind: row.itemKind ?? null,
    data: JSON.stringify(row.data),
    createdAt: Math.min(at, endAt),
  });
  if (pending.length >= 20_000) flush();
  return sequence;
};
const segs: any[] = [];
const hist: any[] = [];
const exec = {
  model: "claude-opus-5",
  permissionMode: "full",
  reasoningLevel: "medium",
  serviceTier: "default",
  source: "client/turn/requested",
};

// thread start (as the stock seeder)
const firstText = `${title}. ${sentences(rng, USER_SENTENCES, rng.int(1, 4))}`;
emit({
  type: "client/turn/requested",
  data: {
    direction: "outbound",
    requestId: `creq_${rng.idSuffix()}`,
    source: "spawn",
    initiator: "user",
    senderThreadId: null,
    request: { method: "thread/start", params: {} },
    input: [{ type: "text", text: firstText, mentions: [] }],
    target: { kind: "thread-start" },
    execution: exec,
  },
});
emit({
  type: "client/thread/start",
  data: {
    direction: "outbound",
    source: "spawn",
    initiator: "user",
    request: { method: "thread/start", params: {} },
  },
});
for (let i = 0; i < 3; i++)
  emit({
    type: "system/thread-provisioning",
    data: {
      provisioningId: `tpv_${rng.idSuffix()}`,
      status: i < 2 ? "active" : "completed",
      environmentId: envId,
      entries: [],
    },
  });
emit({ type: "thread/identity", data: { providerThreadId } });
segs.push({
  id: `${threadId}:title:title`,
  threadId,
  sourceKind: "title",
  sourceKey: "title",
  sourceSeq: null,
  text: title,
  createdAt: at,
  updatedAt: at,
});

const turnBase = rng.hex(16);
let userMessages = 0,
  agentMessages = 0,
  assistantSegs = 0;
for (let turnIndex = 1; turnIndex <= turns; turnIndex++) {
  const turnId = `turn_${turnBase}_${turnIndex}`;
  const userText =
    turnIndex === 1 ? firstText : sentences(rng, USER_SENTENCES, rng.int(1, 3));
  if (turnIndex > 1) {
    const s = emit({
      type: "client/turn/requested",
      data: {
        direction: "outbound",
        source: "tell",
        initiator: "user",
        request: { method: "turn/start", params: {} },
        requestId: `creq_${rng.idSuffix()}`,
        senderThreadId: null,
        input: [{ type: "text", text: userText, mentions: [] }],
        target: { kind: "new-turn" },
        execution: exec,
      },
    });
    segs.push({
      id: `${threadId}:user_message:event:${s}`,
      threadId,
      sourceKind: "user_message",
      sourceKey: `event:${s}`,
      sourceSeq: s,
      text: userText,
      createdAt: at,
      updatedAt: at,
    });
  }
  userMessages++;
  hist.push({
    id: `phist_${rng.idSuffix()}`,
    projectId,
    threadId,
    scope: "thread",
    requestSequence: turnIndex,
    input: JSON.stringify([{ type: "text", text: userText, mentions: [] }]),
    createdAt: at,
  });
  emit({ type: "turn/started", turnId, data: { providerThreadId } });
  emit({
    type: "turn/input/accepted",
    turnId,
    data: { providerThreadId, clientRequestId: `creq_${rng.idSuffix()}` },
  });

  const agentMessage = () => {
    const itemId = `msg_${rng.hex(24)}`;
    const text = makeAgentMarkdown(rng);
    const deltas = rng.int(1, 3);
    for (let i = 0; i < deltas; i++)
      emit({
        type: "item/agentMessage/delta",
        turnId,
        itemId,
        data: { providerThreadId, itemId, delta: rng.pick(AGENT_SENTENCES) },
      });
    const s = emit({
      type: "item/completed",
      turnId,
      itemId,
      itemKind: "agentMessage",
      data: {
        providerThreadId,
        item: { type: "agentMessage", id: itemId, text },
      },
    });
    agentMessages++;
    if (assistantSegs < 30) {
      assistantSegs++;
      segs.push({
        id: `${threadId}:assistant_message:event:${s}`,
        threadId,
        sourceKind: "assistant_message",
        sourceKey: `event:${s}`,
        sourceSeq: s,
        text: text.slice(0, 2000),
        createdAt: at,
        updatedAt: at,
      });
    }
    return deltas + 1;
  };
  const reasoning = (budget: number) => {
    const itemId = `claude-reasoning-${sequence}`;
    const deltas = Math.max(0, Math.min(budget - 1, rng.int(2, 6)));
    for (let i = 0; i < deltas; i++)
      emit({
        type: "item/reasoning/textDelta",
        turnId,
        itemId,
        data: {
          providerThreadId,
          itemId,
          delta: rng.pick(REASONING_SENTENCES),
        },
      });
    emit({
      type: "item/completed",
      turnId,
      itemId,
      itemKind: "reasoning",
      data: {
        providerThreadId,
        item: {
          type: "reasoning",
          id: itemId,
          summary: [sentences(rng, REASONING_SENTENCES, rng.int(1, 3))],
          content: [],
        },
      },
    });
    return deltas + 1;
  };
  const command = (budget: number) => {
    const itemId = `toolu_${rng.hex(24)}`;
    const cmd = `$ ${rng.pick(OUTPUT_LINES)}`;
    emit({
      type: "item/started",
      turnId,
      itemId,
      itemKind: "commandExecution",
      data: {
        providerThreadId,
        item: {
          type: "commandExecution",
          id: itemId,
          command: cmd,
          cwd: "",
          status: "pending",
          approvalStatus: null,
          aggregatedOutput: "",
        },
      },
    });
    const deltas = Math.max(0, Math.min(budget - 2, rng.int(0, 3)));
    for (let i = 0; i < deltas; i++)
      emit({
        type: "item/commandExecution/outputDelta",
        turnId,
        itemId,
        data: {
          providerThreadId,
          itemId,
          delta: makeOutput(rng, rng.int(4, 20)),
        },
      });
    emit({
      type: "item/completed",
      turnId,
      itemId,
      itemKind: "commandExecution",
      data: {
        providerThreadId,
        item: {
          type: "commandExecution",
          id: itemId,
          command: cmd,
          cwd: "",
          status: "completed",
          approvalStatus: null,
          aggregatedOutput: makeOutput(rng, rng.int(10, 120)),
        },
      },
    });
    return deltas + 2;
  };
  const toolCall = () => {
    const itemId = `toolu_${rng.hex(24)}`;
    const tool = rng.pick(TOOL_NAMES);
    emit({
      type: "item/started",
      turnId,
      itemId,
      itemKind: "toolCall",
      data: {
        providerThreadId,
        item: {
          type: "toolCall",
          id: itemId,
          tool,
          arguments: { path: rng.pick(FILE_PATHS) },
          status: "pending",
          result: null,
        },
      },
    });
    emit({
      type: "item/completed",
      turnId,
      itemId,
      itemKind: "toolCall",
      data: {
        providerThreadId,
        item: {
          type: "toolCall",
          id: itemId,
          tool,
          arguments: { path: rng.pick(FILE_PATHS) },
          status: "completed",
          result: makeOutput(rng, rng.int(2, 40)),
        },
      },
    });
    return 2;
  };
  const fileChange = () => {
    const itemId = `exec-${rng.uuid()}`;
    const diff = makeDiff(rng, rng.int(1, 4));
    emit({
      type: "item/started",
      turnId,
      itemId,
      itemKind: "fileChange",
      data: {
        providerThreadId,
        item: {
          type: "fileChange",
          id: itemId,
          changes: [{ path: rng.pick(FILE_PATHS), kind: "update", diff: "" }],
          status: "pending",
          approvalStatus: null,
        },
      },
    });
    emit({
      type: "item/completed",
      turnId,
      itemId,
      itemKind: "fileChange",
      data: {
        providerThreadId,
        item: {
          type: "fileChange",
          id: itemId,
          changes: [{ path: rng.pick(FILE_PATHS), kind: "update", diff }],
          status: "completed",
          approvalStatus: null,
        },
      },
    });
    return 2;
  };

  if (stock) {
    // stock item budget and mix (seed-perf-fixture.ts), event-count driven
    let budget = rng.int(ipMin, ipMax);
    while (budget > 0) {
      const roll = rng.next();
      if (roll < 0.3) budget -= reasoning(budget);
      else if (roll < 0.65) budget -= command(budget);
      else if (roll < 0.78) budget -= agentMessage();
      else if (roll < 0.9) budget -= toolCall();
      else budget -= fileChange();
    }
  } else {
    // DS-B: a..b tool items (stock relative mix of command/toolCall/fileChange,
    // reasoning 30% before a tool), then exactly one agent message
    const n = rng.int(ipMin, ipMax);
    for (let k = 0; k < n; k++) {
      if (rng.chance(0.3)) reasoning(6);
      const roll = rng.next();
      if (roll < 0.6) command(5);
      else if (roll < 0.85) toolCall();
      else fileChange();
    }
    agentMessage();
  }

  emit({
    type: "turn/completed",
    turnId,
    data: { providerThreadId, status: "completed" },
  });
  if (rng.chance(0.6))
    emit({
      type: "turn/diff/updated",
      turnId,
      data: { providerThreadId, diff: makeDiff(rng, rng.int(4, 24)) },
    });
  if (rng.chance(0.3))
    emit({
      type: "turn/plan/updated",
      turnId,
      data: {
        providerThreadId,
        plan: [
          { step: "Investigate", status: "completed" },
          { step: "Fix", status: "active" },
          { step: "Verify", status: "pending" },
        ],
        explanation: rng.pick(AGENT_SENTENCES),
      },
    });
  const used = rng.int(20_000, 220_000);
  emit({
    type: "thread/tokenUsage/updated",
    turnId,
    data: {
      providerThreadId,
      tokenUsage: {
        total: {
          totalTokens: used * turnIndex,
          inputTokens: Math.floor(used * turnIndex * 0.97),
          cachedInputTokens: Math.floor(used * turnIndex * 0.9),
          outputTokens: Math.floor(used * turnIndex * 0.03),
          reasoningOutputTokens: Math.floor(used * turnIndex * 0.01),
        },
        last: {
          totalTokens: used,
          inputTokens: Math.floor(used * 0.97),
          cachedInputTokens: Math.floor(used * 0.9),
          outputTokens: Math.floor(used * 0.03),
          reasoningOutputTokens: Math.floor(used * 0.01),
        },
        modelContextWindow: 258_400,
      },
    },
  });
  emit({
    type: "thread/contextWindowUsage/updated",
    data: {
      providerThreadId,
      contextWindowUsage: {
        usedTokens: used,
        modelContextWindow: 258_400,
        estimated: false,
      },
    },
  });
  if (turnIndex % 500 === 0)
    process.stdout.write(`  turn ${turnIndex}/${turns} (${total} events)\n`);
}
flush();
db.transaction((tx: any) => {
  for (let o = 0; o < segs.length; o += CHUNK)
    tx.insert(threadSearchSegments)
      .values(segs.slice(o, o + CHUNK))
      .run();
  for (let o = 0; o < hist.length; o += CHUNK)
    tx.insert(promptHistoryEntries)
      .values(hist.slice(o, o + CHUNK))
      .run();
});
db.$client.pragma("wal_checkpoint(TRUNCATE)");
db.$client.close();
mkdirSync(workspacePath, { recursive: true });
if (!existsSync(join(workspacePath, ".git")))
  execFileSync("git", ["init", "--quiet", "--initial-branch=main"], {
    cwd: workspacePath,
  });
console.log(
  JSON.stringify({
    threadId,
    projectId,
    environmentId: envId,
    turns,
    itemsPerTurn: ipt,
    userMessages,
    agentMessages,
    events: total,
    eventTypes: counts,
  }),
);
