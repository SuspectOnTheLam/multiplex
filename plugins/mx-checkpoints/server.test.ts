import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import type { BbPluginApi } from "@get-bb/plugin-sdk";
import { experimental_createHostEntryHarness } from "@get-bb/plugin-sdk/testing/host";
import {
  createFakePluginHost,
  makeMessageDispatchHookContext,
  makeThreadResponse,
} from "@get-bb/plugin-sdk/testing";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { createCheckpointsHostEntry } from "./host.js";
import { createCheckpointsPlugin } from "./server.js";

type Environment = Awaited<
  ReturnType<BbPluginApi["sdk"]["environments"]["get"]>
>;
type ThreadStatus = ReturnType<typeof makeThreadResponse>["status"];

let scratch = "";
let repo = "";
let seq = 0;
let events: Array<{
  seq: number;
  type: string;
  data: Record<string, unknown>;
}> = [];
let threadStatuses: Record<string, ThreadStatus> = {};
let environments: Record<string, Environment> = {};
let forks: unknown[] = [];
let forkFailure: string | null = null;
let providerFork = { supportsFork: true, supportsSessionRewind: true };
let deletedEnvironments: string[] = [];
let eventLimits: number[] = [];
let ids = 0;

const EVENT_LIMIT = 100;

function sh(cwd: string, ...args: string[]): string {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Test",
      GIT_AUTHOR_EMAIL: "test@example.invalid",
      GIT_COMMITTER_NAME: "Test",
      GIT_COMMITTER_EMAIL: "test@example.invalid",
    },
  });
}

function write(root: string, file: string, text: string): void {
  mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
  writeFileSync(path.join(root, file), text);
}

function read(root: string, file: string): string {
  return readFileSync(path.join(root, file), "utf8").replace(/\r\n/gu, "\n");
}

function environment(id: string, root: string): Environment {
  return {
    id,
    name: null,
    projectId: "project-1",
    hostId: "host-1",
    path: root,
    additionalPaths: [],
    isGitRepo: true,
    isWorktree: true,
    branchName: "feature",
    baseBranch: "main",
    defaultBranch: "main",
    mergeBaseBranch: "main",
    status: "ready",
    statusMessage: null,
    environmentProviderId: "git-worktree",
    lifecycle: { phase: "active", retireAt: null, teardown: null },
    hostLifecycle: "active",
    environmentProviderSelection: null,
    environmentProviderInstanceKey: null,
    managed: true,
    heldBy: "user",
    workspaceProvisionType: "managed-worktree",
    createdAt: 0,
    updatedAt: 0,
  } as unknown as Environment;
}

function thread(status: ThreadStatus = "idle") {
  return makeThreadResponse({
    id: "thr_1",
    environmentId: "env-1",
    status,
    title: "Fix the thing",
  });
}

function event(type: string, data: Record<string, unknown> = {}) {
  seq += 1;
  events.push({ seq, type, data });
  return seq;
}

function assistantMessage(text: string): number {
  return event("item/completed", {
    item: { type: "agentMessage", id: `m${seq}`, text },
  });
}

async function load() {
  const hostEntry = experimental_createHostEntryHarness(
    createCheckpointsHostEntry(),
    {
      experimental_paths: {
        dataDir: path.join(scratch, ".data"),
        tempDir: path.join(scratch, ".tmp"),
      },
    },
  );
  const host = createFakePluginHost({
    pluginId: "mx-checkpoints",
    experimental_callHostRpc: (call) =>
      hostEntry.experimental_call(
        call.method as "snapshot",
        call.input as Parameters<
          typeof hostEntry.experimental_call<"snapshot">
        >[1],
      ),
    sdk: {
      threads: {
        events: {
          list: async (args: {
            order?: string;
            limit?: string;
            types?: readonly string[];
            afterSeq?: string;
            beforeSeq?: string;
          }) => {
            const limit = Number(args.limit ?? EVENT_LIMIT);
            eventLimits.push(limit);
            if (limit > EVENT_LIMIT) {
              throw new Error(
                `Thread event limit cannot exceed ${EVENT_LIMIT}`,
              );
            }
            const after =
              args.afterSeq === undefined ? -1 : Number(args.afterSeq);
            const before =
              args.beforeSeq === undefined
                ? Number.POSITIVE_INFINITY
                : Number(args.beforeSeq);
            const rows = events
              .filter((row) => row.seq > after && row.seq < before)
              .filter(
                (row) =>
                  args.types === undefined || args.types.includes(row.type),
              )
              .sort((left, right) =>
                args.order === "desc"
                  ? right.seq - left.seq
                  : left.seq - right.seq,
              )
              .slice(0, limit);
            return rows.map((row) => ({
              id: `e${row.seq}`,
              scope: "thread",
              threadId: "thr_1",
              createdAt: 0,
              ...row,
            }));
          },
        },
        get: async ({ threadId }: { threadId: string }) =>
          makeThreadResponse({
            id: threadId,
            environmentId: "env-1",
            providerId: "agent",
            title: "Fix the thing",
          }),
        list: async () =>
          Object.entries(threadStatuses).map(([id, status]) =>
            makeThreadResponse({ id, environmentId: "env-1", status }),
          ),
        fork: async (args: unknown) => {
          if (forkFailure !== null) throw new Error(forkFailure);
          forks.push(args);
          return makeThreadResponse({ id: `thr_fork_${forks.length}` });
        },
      },
      providers: {
        list: async () => [
          { id: "other", capabilities: { supportsFork: false } },
          { id: "agent", capabilities: providerFork },
        ],
      },
      environments: {
        get: async ({ environmentId }: { environmentId: string }) => {
          const found = environments[environmentId];
          if (found === undefined) throw new Error("not found");
          return found;
        },
        experimental_create: async () => {
          const fork = path.join(scratch, "fork");
          sh(repo, "worktree", "add", "-q", "-b", "forked", fork, "HEAD");
          const created = environment("env-2", realpathSync(fork));
          environments["env-2"] = created;
          return created;
        },
        delete: async ({ environmentId }: { environmentId: string }) => {
          deletedEnvironments.push(environmentId);
          return { ok: true };
        },
      },
    } as never,
  });
  createCheckpointsPlugin({
    hookBudgetMs: 10_000,
    now: () => 1_000,
    newId: () => `id-${++ids}`,
  })(host.bb);
  const hook = host.harness.inspection.registrations.hooks["message.dispatch"];
  if (hook === null) throw new Error("no dispatch hook");
  return { host, hostEntry, hook };
}

async function runTurn(
  loaded: Awaited<ReturnType<typeof load>>,
  edit: () => void,
  options: { toolCallsAfterReply?: number } = {},
) {
  event("client/turn/requested");
  await expect(
    loaded.hook(
      makeMessageDispatchHookContext({
        thread: thread("idle"),
        environment: environments["env-1"] ?? null,
      }),
    ),
  ).resolves.toEqual({ action: "proceed" });
  const started = event("turn/started");
  await loaded.host.harness.behavior.emitThreadEvent(
    "experimental_turn.started",
    { thread: thread("active"), turnId: `turn-${started}`, sequence: started },
  );
  edit();
  const footer = assistantMessage("done");
  for (let index = 0; index < (options.toolCallsAfterReply ?? 0); index += 1) {
    event("item/completed", {
      item: {
        type: "agentMessage",
        id: `sub${seq}`,
        text: "subagent",
        parentToolCallId: "tool-1",
      },
    });
  }
  const completed = event("turn/completed");
  await loaded.host.harness.behavior.emitThreadEvent(
    "experimental_turn.completed",
    {
      thread: thread("active"),
      turnId: `turn-${started}`,
      sequence: completed,
      startedSequence: started,
      status: "completed",
    },
  );
  event("thread/status");
  await loaded.host.harness.behavior.emitThreadEvent("thread.idle", {
    thread: thread("idle"),
    lastAssistantText: "done",
  });
  return footer;
}

beforeEach(() => {
  scratch = realpathSync(
    mkdtempSync(path.join(tmpdir(), "mx-checkpoints-server-")),
  );
  mkdirSync(path.join(scratch, ".tmp"));
  repo = path.join(scratch, "repo");
  mkdirSync(repo);
  sh(repo, "init", "-q", "-b", "main");
  write(repo, "README.md", "hello\n");
  write(repo, "src/app.ts", "export const a = 1;\n");
  sh(repo, "add", "-A");
  sh(repo, "commit", "-q", "-m", "init");
  seq = 0;
  events = [];
  threadStatuses = { thr_1: "idle" };
  environments = { "env-1": environment("env-1", repo) };
  forks = [];
  forkFailure = null;
  providerFork = { supportsFork: true, supportsSessionRewind: true };
  deletedEnvironments = [];
  eventLimits = [];
  ids = 0;
});

afterEach(() => {
  rmSync(scratch, { recursive: true, force: true });
});

describe("turn checkpoints", () => {
  it("snapshots before and after each turn and lists what the turn changed", async () => {
    const loaded = await load();
    const footer = await runTurn(loaded, () => {
      write(repo, "README.md", "hello\nworld\n");
      write(repo, "src/new.ts", "new\n");
    });
    const list = await loaded.host.harness.behavior.callRpc("list", {
      threadId: "thr_1",
    });
    expect(list).toMatchObject({
      checkpoints: [
        {
          turn: 1,
          status: "done",
          hasStart: true,
          hasEnd: true,
          footerSeq: footer,
          endSeq: footer + 1,
          files: [
            {
              path: "README.md",
              status: "modified",
              additions: 1,
              deletions: 0,
            },
            { path: "src/new.ts", status: "added", additions: 1, deletions: 0 },
          ],
        },
      ],
      restores: [],
    });
    expect(
      sh(repo, "for-each-ref", "--format=%(refname)", "refs/multiplex/")
        .trim()
        .split("\n"),
    ).toEqual([
      "refs/multiplex/checkpoints/thr_1/1/end",
      "refs/multiplex/checkpoints/thr_1/1/start",
    ]);
    expect(sh(repo, "status", "--porcelain")).toBe(
      " M README.md\n?? src/new.ts\n",
    );
  });

  it("finds the turn's last reply among more events than one page holds", async () => {
    const loaded = await load();
    const footer = await runTurn(
      loaded,
      () => write(repo, "README.md", "paged\n"),
      { toolCallsAfterReply: 250 },
    );
    const list = (await loaded.host.harness.behavior.callRpc("list", {
      threadId: "thr_1",
    })) as { checkpoints: Array<{ footerSeq: number | null }> };
    expect(list.checkpoints[0]?.footerSeq).toBe(footer);
    expect(eventLimits.length).toBeGreaterThan(0);
    expect(Math.max(...eventLimits)).toBeLessThanOrEqual(EVENT_LIMIT);
  });

  it("ignores a late completion of an earlier turn", async () => {
    const loaded = await load();
    const footer = await runTurn(loaded, () =>
      write(repo, "README.md", "one\n"),
    );
    event("client/turn/requested");
    await loaded.hook(
      makeMessageDispatchHookContext({
        thread: thread("idle"),
        environment: environments["env-1"] ?? null,
      }),
    );
    await loaded.host.harness.behavior.emitThreadEvent(
      "experimental_turn.completed",
      {
        thread: thread("idle"),
        turnId: "turn-old",
        sequence: footer + 1,
        startedSequence: 2,
        status: "completed",
      },
    );
    const list = (await loaded.host.harness.behavior.callRpc("list", {
      threadId: "thr_1",
    })) as { checkpoints: Array<{ turn: number; status: string }> };
    expect(list.checkpoints.map((row) => [row.turn, row.status])).toEqual([
      [1, "done"],
      [2, "running"],
    ]);
  });

  it("closes a turn when the chat fails before the turn starts", async () => {
    const loaded = await load();
    event("client/turn/requested");
    await loaded.hook(
      makeMessageDispatchHookContext({
        thread: thread("idle"),
        environment: environments["env-1"] ?? null,
      }),
    );
    await loaded.host.harness.behavior.emitThreadEvent("thread.failed", {
      thread: thread("error"),
      error: "provider crashed",
    });
    const list = (await loaded.host.harness.behavior.callRpc("list", {
      threadId: "thr_1",
    })) as { checkpoints: Array<{ status: string }> };
    expect(list.checkpoints.map((row) => row.status)).toEqual(["failed"]);
  });

  it("does not open a second turn when the same dispatch is attempted again", async () => {
    const loaded = await load();
    const context = makeMessageDispatchHookContext({
      thread: thread("idle"),
      environment: environments["env-1"] ?? null,
    });
    await loaded.hook(context);
    await loaded.hook(context);
    const list = await loaded.host.harness.behavior.callRpc("list", {
      threadId: "thr_1",
    });
    expect((list as { checkpoints: unknown[] }).checkpoints).toHaveLength(1);
  });

  it("shows a turn's diff", async () => {
    const loaded = await load();
    await runTurn(loaded, () => write(repo, "README.md", "changed\n"));
    const diff = await loaded.host.harness.behavior.callRpc("turnDiff", {
      threadId: "thr_1",
      turn: 1,
    });
    expect(diff).toMatchObject({
      truncated: false,
      files: [{ path: "README.md", status: "modified", binary: false }],
    });
    expect(JSON.stringify(diff)).toContain("+changed");
  });
});

describe("rollback", () => {
  it("restores files to an earlier turn after a safety checkpoint, and can undo it", async () => {
    const loaded = await load();
    await runTurn(loaded, () => write(repo, "notes.txt", "one\n"));
    await runTurn(loaded, () => {
      write(repo, "notes.txt", "two\n");
      write(repo, "extra.txt", "extra\n");
    });

    const restored = await loaded.host.harness.behavior.callRpc("restore", {
      threadId: "thr_1",
      turn: 1,
      point: "end",
    });
    expect(restored).toMatchObject({
      restoreId: "id-1",
      written: 1,
      deleted: 1,
    });
    expect(read(repo, "notes.txt")).toBe("one\n");
    expect(existsSync(path.join(repo, "extra.txt"))).toBe(false);

    await loaded.host.harness.behavior.callRpc("undoRestore", {
      threadId: "thr_1",
      restoreId: "id-1",
    });
    expect(read(repo, "notes.txt")).toBe("two\n");
    expect(read(repo, "extra.txt")).toBe("extra\n");

    await loaded.host.harness.behavior.callRpc("restore", {
      threadId: "thr_1",
      turn: 1,
      point: "start",
    });
    expect(existsSync(path.join(repo, "notes.txt"))).toBe(false);
    const list = (await loaded.host.harness.behavior.callRpc("list", {
      threadId: "thr_1",
    })) as { restores: unknown[] };
    expect(list.restores).toHaveLength(3);
  });

  it("refuses while a chat in the same workspace is working", async () => {
    const loaded = await load();
    await runTurn(loaded, () => write(repo, "notes.txt", "one\n"));
    threadStatuses["thr_other"] = "active";
    await expect(
      loaded.host.harness.behavior.callRpc("restore", {
        threadId: "thr_1",
        turn: 1,
        point: "start",
      }),
    ).rejects.toThrow(/still working/u);
    expect(read(repo, "notes.txt")).toBe("one\n");
  });

  it("rolls the chat back by restoring files and forking the conversation in the same workspace", async () => {
    const loaded = await load();
    const footer = await runTurn(loaded, () =>
      write(repo, "notes.txt", "one\n"),
    );
    await runTurn(loaded, () => write(repo, "notes.txt", "two\n"));
    await expect(
      loaded.host.harness.behavior.callRpc("rollbackChat", {
        threadId: "thr_1",
        turn: 1,
        sourceSeqEnd: footer,
      }),
    ).resolves.toEqual({ threadId: "thr_fork_1" });
    expect(read(repo, "notes.txt")).toBe("one\n");
    expect(forks).toEqual([
      {
        sourceThreadId: "thr_1",
        sourceSeqEnd: footer,
        title: "Fix the thing",
        environment: { type: "reuse", environmentId: "env-1" },
        origin: "plugin",
        originPluginId: "mx-checkpoints",
      },
    ]);
  });
});

describe("rollback without a working fork", () => {
  it("refuses before touching files when the chat's agent cannot fork", async () => {
    const loaded = await load();
    const footer = await runTurn(loaded, () =>
      write(repo, "notes.txt", "one\n"),
    );
    await runTurn(loaded, () => write(repo, "notes.txt", "two\n"));
    providerFork = { supportsFork: false, supportsSessionRewind: false };
    await expect(
      loaded.host.harness.behavior.callRpc("rollbackChat", {
        threadId: "thr_1",
        turn: 1,
        sourceSeqEnd: footer,
      }),
    ).rejects.toThrow(/cannot fork/u);
    expect(read(repo, "notes.txt")).toBe("two\n");
    const list = (await loaded.host.harness.behavior.callRpc("list", {
      threadId: "thr_1",
    })) as { restores: unknown[] };
    expect(list.restores).toEqual([]);
  });

  it("refuses an earlier turn when the agent can only fork at the latest one", async () => {
    const loaded = await load();
    const first = await runTurn(loaded, () =>
      write(repo, "notes.txt", "one\n"),
    );
    const second = await runTurn(loaded, () =>
      write(repo, "notes.txt", "two\n"),
    );
    providerFork = { supportsFork: true, supportsSessionRewind: false };
    await expect(
      loaded.host.harness.behavior.callRpc("rollbackChat", {
        threadId: "thr_1",
        turn: 1,
        sourceSeqEnd: first,
      }),
    ).rejects.toThrow(/latest turn/u);
    expect(read(repo, "notes.txt")).toBe("two\n");
    await expect(
      loaded.host.harness.behavior.callRpc("rollbackChat", {
        threadId: "thr_1",
        turn: 2,
        sourceSeqEnd: second,
      }),
    ).resolves.toEqual({ threadId: "thr_fork_1" });
  });

  it("puts the files back when the fork itself fails", async () => {
    const loaded = await load();
    const footer = await runTurn(loaded, () =>
      write(repo, "notes.txt", "one\n"),
    );
    await runTurn(loaded, () => {
      write(repo, "notes.txt", "two\n");
      write(repo, "extra.txt", "extra\n");
    });
    forkFailure = "Provider agent does not support thread forks";
    await expect(
      loaded.host.harness.behavior.callRpc("rollbackChat", {
        threadId: "thr_1",
        turn: 1,
        sourceSeqEnd: footer,
      }),
    ).rejects.toThrow(/could not be forked/u);
    expect(read(repo, "notes.txt")).toBe("two\n");
    expect(read(repo, "extra.txt")).toBe("extra\n");
    const list = (await loaded.host.harness.behavior.callRpc("list", {
      threadId: "thr_1",
    })) as { restores: unknown[] };
    expect(list.restores).toEqual([]);
  });
});

describe("fork to a new workspace", () => {
  it("deletes the new workspace when the fork fails", async () => {
    const loaded = await load();
    const footer = await runTurn(loaded, () =>
      write(repo, "feature.ts", "feature\n"),
    );
    forkFailure = "Provider agent does not support thread forks";
    await expect(
      loaded.host.harness.behavior.callRpc("forkToWorkspace", {
        threadId: "thr_1",
        turn: 1,
        sourceSeqEnd: footer,
      }),
    ).rejects.toThrow(/could not be forked/u);
    expect(deletedEnvironments).toEqual(["env-2"]);
  });

  it("refuses before creating a workspace when the agent cannot fork", async () => {
    const loaded = await load();
    const footer = await runTurn(loaded, () =>
      write(repo, "feature.ts", "feature\n"),
    );
    providerFork = { supportsFork: false, supportsSessionRewind: false };
    await expect(
      loaded.host.harness.behavior.callRpc("forkToWorkspace", {
        threadId: "thr_1",
        turn: 1,
        sourceSeqEnd: footer,
      }),
    ).rejects.toThrow(/cannot fork/u);
    expect(environments["env-2"]).toBeUndefined();
  });

  it("creates a worktree whose files match the turn's checkpoint", async () => {
    const loaded = await load();
    const footer = await runTurn(loaded, () => {
      write(repo, "feature.ts", "feature\n");
      rmSync(path.join(repo, "src/app.ts"));
    });
    await runTurn(loaded, () => write(repo, "feature.ts", "later\n"));

    await expect(
      loaded.host.harness.behavior.callRpc("forkToWorkspace", {
        threadId: "thr_1",
        turn: 1,
        sourceSeqEnd: footer,
      }),
    ).resolves.toEqual({ threadId: "thr_fork_1", environmentId: "env-2" });
    const fork = path.join(scratch, "fork");
    expect(read(fork, "feature.ts")).toBe("feature\n");
    expect(existsSync(path.join(fork, "src/app.ts"))).toBe(false);
    expect(read(repo, "feature.ts")).toBe("later\n");
    expect(forks).toEqual([
      expect.objectContaining({
        sourceSeqEnd: footer,
        environment: { type: "reuse", environmentId: "env-2" },
      }),
    ]);
  });
});

describe("cleanup", () => {
  it("removes a deleted chat's checkpoints and refs", async () => {
    const loaded = await load();
    await runTurn(loaded, () => write(repo, "notes.txt", "one\n"));
    await loaded.host.harness.behavior.emitThreadEvent("thread.deleted", {
      thread: thread("idle"),
    });
    expect(
      sh(repo, "for-each-ref", "--format=%(refname)", "refs/multiplex/").trim(),
    ).toBe("");
    await expect(
      loaded.host.harness.behavior.callRpc("list", { threadId: "thr_1" }),
    ).resolves.toEqual({ checkpoints: [], restores: [] });
  });
});

describe("spotlight", () => {
  it("starts and stops spotlight for a worktree workspace and remembers it for restarts", async () => {
    const workspace = path.join(scratch, "ws");
    sh(repo, "worktree", "add", "-q", "-b", "feature", workspace, "main");
    write(workspace, "README.md", "from the workspace\n");
    environments["env-ws"] = environment("env-ws", realpathSync(workspace));
    const loaded = await load();

    await expect(
      loaded.host.harness.behavior.callRpc("spotlightStatus", {
        environmentId: "env-ws",
      }),
    ).resolves.toMatchObject({
      available: true,
      targetRoot: repo,
      session: null,
    });
    await expect(
      loaded.host.harness.behavior.callRpc("spotlightStart", {
        environmentId: "env-ws",
      }),
    ).resolves.toMatchObject({
      session: { targetRoot: repo, active: true, error: null },
    });
    expect(read(repo, "README.md")).toBe("from the workspace\n");
    await expect(loaded.host.bb.storage.kv.list("spotlight:")).resolves.toEqual(
      ["spotlight:env-ws"],
    );

    await expect(
      loaded.host.harness.behavior.callRpc("spotlightStop", {
        environmentId: "env-ws",
      }),
    ).resolves.toMatchObject({ session: null });
    expect(read(repo, "README.md")).toBe("hello\n");
    await expect(loaded.host.bb.storage.kv.list("spotlight:")).resolves.toEqual(
      [],
    );
  });

  it("refuses to start when the main checkout has uncommitted changes", async () => {
    const workspace = path.join(scratch, "ws");
    sh(repo, "worktree", "add", "-q", "-b", "feature", workspace, "main");
    environments["env-ws"] = environment("env-ws", realpathSync(workspace));
    write(repo, "README.md", "local edit\n");
    const loaded = await load();
    await expect(
      loaded.host.harness.behavior.callRpc("spotlightStart", {
        environmentId: "env-ws",
      }),
    ).rejects.toThrow(/uncommitted changes/u);
    expect(read(repo, "README.md")).toBe("local edit\n");
  });

  it("reports spotlight as unavailable for a plain checkout", async () => {
    const loaded = await load();
    await expect(
      loaded.host.harness.behavior.callRpc("spotlightStatus", {
        environmentId: "env-1",
      }),
    ).resolves.toMatchObject({ available: false, session: null });
  });
});
