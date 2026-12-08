import {
  experimental_PluginRpcRefusal,
  type BbPluginApi,
  type MessageDispatchHookContext,
} from "@get-bb/plugin-sdk";
import type { ExperimentalHostClient } from "@get-bb/plugin-sdk";
import type {
  checkpointsHostContract,
  checkpointsHostSignals,
  FilePatch,
  RestorePoint,
} from "./contract.js";
import type { CheckpointRow, CheckpointStore, RestoreRow } from "./store.js";

export const SNAPSHOT_TIMEOUT_MS = 60_000;
export const RESTORE_TIMEOUT_MS = 300_000;
export const WORKTREE_PROVIDER_ID = "git-worktree";
export const EVENT_PAGE_SIZE = 100;
const FOOTER_SEARCH_PAGES = 20;
const BUSY_STATUSES = new Set(["starting", "active", "stopping"]);

type Sdk = BbPluginApi["sdk"];
type Environment = Awaited<ReturnType<Sdk["environments"]["get"]>>;
type Thread = Awaited<ReturnType<Sdk["threads"]["get"]>>;

export interface TurnBounds {
  startSeq: number | null;
  endSeq: number;
}
export type CheckpointsHost = ExperimentalHostClient<
  typeof checkpointsHostContract,
  typeof checkpointsHostSignals
>;

export interface Workspace {
  environmentId: string;
  hostId: string;
  root: string;
}

export interface CheckpointsDeps {
  pluginId: string;
  store: CheckpointStore;
  host: CheckpointsHost;
  sdk: Sdk;
  log: Pick<BbPluginApi["log"], "warn">;
  invalidate(threadId: string): void;
  now(): number;
  newId(): string;
}

export function refName(
  threadId: string,
  ...parts: Array<string | number>
): string {
  const safe = threadId.replace(/[^A-Za-z0-9_-]/gu, "_");
  return ["refs/multiplex/checkpoints", safe, ...parts.map(String)].join("/");
}

function refuse(message: string): never {
  throw new experimental_PluginRpcRefusal({ code: "conflict", message });
}

function missing(message: string): never {
  throw new experimental_PluginRpcRefusal({ code: "not_found", message });
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function workspaceOf(environment: Environment | null): Workspace | null {
  if (
    environment === null ||
    environment.path === null ||
    !environment.isGitRepo ||
    environment.status !== "ready"
  ) {
    return null;
  }
  return {
    environmentId: environment.id,
    hostId: environment.hostId,
    root: environment.path,
  };
}

function itemOf(data: Record<string, unknown>): Record<string, unknown> | null {
  const item = data["item"];
  return typeof item === "object" && item !== null
    ? (item as Record<string, unknown>)
    : null;
}

export class Checkpoints {
  private readonly chains = new Map<string, Promise<unknown>>();

  constructor(private readonly deps: CheckpointsDeps) {}

  private serial<T>(threadId: string, work: () => Promise<T>): Promise<T> {
    const previous = this.chains.get(threadId) ?? Promise.resolve();
    const next = previous.catch(() => undefined).then(work);
    const tail = next.catch(() => undefined);
    this.chains.set(threadId, tail);
    void tail.then(() => {
      if (this.chains.get(threadId) === tail) this.chains.delete(threadId);
    });
    return next;
  }

  async idle(threadId: string): Promise<void> {
    await this.chains.get(threadId);
  }

  private async environment(environmentId: string | null) {
    if (environmentId === null) return null;
    return this.deps.sdk.environments.get({ environmentId }).catch(() => null);
  }

  private async latestSeq(threadId: string): Promise<number | null> {
    const rows = await this.deps.sdk.threads.events
      .list({ threadId, order: "desc", limit: "1" })
      .catch(() => []);
    return rows[0]?.seq ?? null;
  }

  private async footerSeq(
    threadId: string,
    afterSeq: number | null,
    throughSeq: number | null,
  ): Promise<number | null> {
    let beforeSeq = throughSeq === null ? null : throughSeq + 1;
    for (let page = 0; page < FOOTER_SEARCH_PAGES; page += 1) {
      let rows: Awaited<ReturnType<Sdk["threads"]["events"]["list"]>>;
      try {
        rows = await this.deps.sdk.threads.events.list({
          threadId,
          order: "desc",
          limit: String(EVENT_PAGE_SIZE),
          types: ["item/completed"],
          ...(afterSeq === null ? {} : { afterSeq: String(afterSeq) }),
          ...(beforeSeq === null ? {} : { beforeSeq: String(beforeSeq) }),
        });
      } catch (error) {
        this.deps.log.warn(
          `could not read the replies of a turn of ${threadId}: ${message(error)}`,
        );
        return null;
      }
      for (const row of rows) {
        const item = itemOf(row.data);
        if (
          item !== null &&
          item["type"] === "agentMessage" &&
          typeof item["parentToolCallId"] !== "string" &&
          (afterSeq === null || row.seq > afterSeq)
        ) {
          return row.seq;
        }
      }
      const last = rows.at(-1);
      if (rows.length < EVENT_PAGE_SIZE || last === undefined) return null;
      beforeSeq = last.seq;
    }
    return null;
  }

  private async snapshot(
    workspace: Workspace,
    ref: string,
    label: string,
  ): Promise<string> {
    const result = await this.deps.host.call(
      "snapshot",
      { root: workspace.root, ref, message: label },
      { hostId: workspace.hostId, timeoutMs: SNAPSHOT_TIMEOUT_MS },
    );
    return result.commit;
  }

  private async begin(
    thread: Thread,
    environment: Environment | null,
    activeSeen: boolean,
    knownStartSeq: number | null = null,
  ): Promise<void> {
    const workspace = workspaceOf(environment);
    const row = this.deps.store.create({
      threadId: thread.id,
      environmentId: workspace?.environmentId ?? thread.environmentId,
      hostId: workspace?.hostId ?? null,
      root: workspace?.root ?? null,
      createdAt: this.deps.now(),
    });
    const startSeq = knownStartSeq ?? (await this.latestSeq(thread.id));
    this.deps.store.update(thread.id, row.turn, { startSeq, activeSeen });
    if (startSeq !== null) {
      this.deps.store.removeAfterSeq(thread.id, startSeq, row.turn);
    }
    this.deps.invalidate(thread.id);
    if (workspace === null) return;
    try {
      const commit = await this.snapshot(
        workspace,
        refName(thread.id, row.turn, "start"),
        `Checkpoint before turn ${row.turn}`,
      );
      this.deps.store.update(thread.id, row.turn, { startCommit: commit });
    } catch (error) {
      this.deps.log.warn(
        `checkpoint before turn failed for ${thread.id}: ${message(error)}`,
      );
    }
    this.deps.invalidate(thread.id);
  }

  onDispatch(context: MessageDispatchHookContext): Promise<void> {
    if (context.attempt !== "start-turn") return Promise.resolve();
    const thread = context.thread;
    return this.serial(thread.id, async () => {
      const open = this.deps.store.open(thread.id);
      if (open !== null && !open.activeSeen) return;
      if (open !== null) await this.finish(open, false);
      await this.begin(thread, context.environment, false);
    });
  }

  onTurnStarted(thread: Thread, sequence: number): Promise<void> {
    return this.serial(thread.id, async () => {
      const environment = await this.environment(thread.environmentId);
      let open = this.deps.store.open(thread.id);
      if (open !== null && open.activeSeen) {
        await this.finish(open, false, open.environmentId, {
          startSeq: open.startSeq,
          endSeq: sequence - 1,
        });
        open = null;
      }
      if (open === null) {
        await this.begin(thread, environment, true, sequence);
        return;
      }
      this.deps.store.update(thread.id, open.turn, {
        activeSeen: true,
        startSeq: sequence,
      });
      this.deps.invalidate(thread.id);
      const workspace = workspaceOf(environment);
      if (open.startCommit !== null || workspace === null) return;
      this.deps.store.update(thread.id, open.turn, {
        environmentId: workspace.environmentId,
        hostId: workspace.hostId,
        root: workspace.root,
      });
      try {
        const commit = await this.snapshot(
          workspace,
          refName(thread.id, open.turn, "start"),
          `Checkpoint before turn ${open.turn}`,
        );
        this.deps.store.update(thread.id, open.turn, { startCommit: commit });
      } catch (error) {
        this.deps.log.warn(
          `checkpoint before turn failed for ${thread.id}: ${message(error)}`,
        );
      }
      this.deps.invalidate(thread.id);
    });
  }

  onTurnCompleted(
    thread: Thread,
    bounds: TurnBounds,
    failed: boolean,
  ): Promise<void> {
    return this.serial(thread.id, async () => {
      const open = this.deps.store.open(thread.id);
      if (open === null) return;
      if (open.startSeq !== null && bounds.endSeq <= open.startSeq) return;
      await this.finish(open, failed, thread.environmentId, bounds);
    });
  }

  onFailed(thread: Thread): Promise<void> {
    return this.serial(thread.id, async () => {
      const open = this.deps.store.open(thread.id);
      if (open === null || open.activeSeen) return;
      await this.finish(open, true, thread.environmentId);
    });
  }

  private async finish(
    row: CheckpointRow,
    failed: boolean,
    environmentId: string | null = row.environmentId,
    bounds: TurnBounds | null = null,
  ): Promise<void> {
    const { store } = this.deps;
    const workspace: Workspace | null =
      row.root !== null && row.hostId !== null && row.environmentId !== null
        ? {
            environmentId: row.environmentId,
            hostId: row.hostId,
            root: row.root,
          }
        : workspaceOf(await this.environment(environmentId));
    const completedAt = this.deps.now();
    const endSeq = bounds?.endSeq ?? (await this.latestSeq(row.threadId));
    const footerSeq = await this.footerSeq(
      row.threadId,
      bounds?.startSeq ?? row.startSeq,
      bounds === null ? null : bounds.endSeq,
    );
    if (workspace === null) {
      store.update(row.threadId, row.turn, {
        status: failed ? "failed" : "done",
        endSeq,
        footerSeq,
        completedAt,
      });
      this.deps.invalidate(row.threadId);
      return;
    }
    try {
      const end = await this.snapshot(
        workspace,
        refName(row.threadId, row.turn, "end"),
        `Checkpoint after turn ${row.turn}`,
      );
      const from =
        row.startCommit ??
        store.previous(row.threadId, row.turn)?.endCommit ??
        null;
      const { files } = await this.deps.host.call(
        "changes",
        { root: workspace.root, from, to: end },
        { hostId: workspace.hostId, timeoutMs: SNAPSHOT_TIMEOUT_MS },
      );
      store.update(row.threadId, row.turn, {
        environmentId: workspace.environmentId,
        hostId: workspace.hostId,
        root: workspace.root,
        endCommit: end,
        status: failed ? "failed" : "done",
        files,
        endSeq,
        footerSeq,
        completedAt,
      });
    } catch (error) {
      store.update(row.threadId, row.turn, {
        status: "failed",
        error: message(error),
        endSeq,
        footerSeq,
        completedAt,
      });
    }
    this.deps.invalidate(row.threadId);
  }

  async onDeleted(threadId: string): Promise<void> {
    await this.serial(threadId, async () => {
      const rows = this.deps.store.removeThread(threadId);
      const seen = new Set<string>();
      for (const row of rows) {
        if (row.root === null || row.hostId === null) continue;
        const key = `${row.hostId}\0${row.root}`;
        if (seen.has(key)) continue;
        seen.add(key);
        await this.deps.host
          .call(
            "deleteRefs",
            { root: row.root, prefix: `${refName(threadId)}/` },
            { hostId: row.hostId, timeoutMs: SNAPSHOT_TIMEOUT_MS },
          )
          .catch(() => undefined);
      }
      this.deps.invalidate(threadId);
    });
  }

  private requireRow(threadId: string, turn: number): CheckpointRow {
    return (
      this.deps.store.get(threadId, turn) ??
      missing(`Turn ${turn} has no checkpoint.`)
    );
  }

  private pointCommit(row: CheckpointRow, point: RestorePoint): string {
    const commit =
      point === "end"
        ? row.endCommit
        : (row.startCommit ??
          this.deps.store.previous(row.threadId, row.turn)?.endCommit ??
          null);
    return (
      commit ??
      refuse(
        point === "end"
          ? `Turn ${row.turn} has not finished, so there is nothing to restore yet.`
          : `There is no checkpoint from before turn ${row.turn}.`,
      )
    );
  }

  private async currentWorkspace(threadId: string): Promise<Workspace> {
    const thread = await this.deps.sdk.threads.get({ threadId });
    const workspace = workspaceOf(await this.environment(thread.environmentId));
    return (
      workspace ??
      refuse(
        "This chat's workspace is not ready, so its files cannot be restored.",
      )
    );
  }

  private async assertIdle(environmentId: string): Promise<void> {
    const threads = await this.deps.sdk.threads.list({
      environmentId,
      limit: 200,
    });
    if (threads.some((thread) => BUSY_STATUSES.has(thread.status))) {
      refuse(
        "A chat in this workspace is still working. Wait for it to finish or stop it, then try again.",
      );
    }
  }

  private async restoreTo(
    threadId: string,
    workspace: Workspace,
    target: string,
    label: string,
  ) {
    await this.assertIdle(workspace.environmentId);
    const at = this.deps.now();
    const id = this.deps.newId();
    const safety = await this.snapshot(
      workspace,
      refName(threadId, "safety", id),
      label,
    );
    const restore: RestoreRow = {
      id,
      threadId,
      environmentId: workspace.environmentId,
      hostId: workspace.hostId,
      root: workspace.root,
      safetyCommit: safety,
      label,
      createdAt: at,
    };
    this.deps.store.addRestore(restore);
    const result = await this.deps.host.call(
      "restore",
      { root: workspace.root, target, current: safety, deletions: "all" },
      { hostId: workspace.hostId, timeoutMs: RESTORE_TIMEOUT_MS },
    );
    this.deps.invalidate(threadId);
    return { restoreId: id, ...result };
  }

  async restore(threadId: string, turn: number, point: RestorePoint) {
    const row = this.requireRow(threadId, turn);
    const target = this.pointCommit(row, point);
    const workspace = await this.currentWorkspace(threadId);
    return this.restoreTo(
      threadId,
      workspace,
      target,
      `Files before restoring to ${point === "end" ? "after" : "before"} turn ${turn}`,
    );
  }

  async undoRestore(threadId: string, restoreId: string) {
    const previous =
      this.deps.store.restore(threadId, restoreId) ??
      missing("That restore is no longer recorded.");
    const workspace = await this.currentWorkspace(threadId);
    return this.restoreTo(
      threadId,
      workspace,
      previous.safetyCommit,
      "Files before undoing a restore",
    );
  }

  private async assertForkable(source: Thread, turn: number): Promise<void> {
    const providers = await this.deps.sdk.providers
      .list(
        source.environmentId === null
          ? {}
          : { environmentId: source.environmentId },
      )
      .catch(() => null);
    const provider = providers?.find((entry) => entry.id === source.providerId);
    if (provider === undefined) return;
    if (!provider.capabilities.supportsFork) {
      refuse(
        "This chat's agent cannot fork a conversation, so it cannot continue from an earlier turn.",
      );
    }
    if (provider.capabilities.supportsSessionRewind) return;
    const latest = this.deps.store.list(source.id).at(-1);
    if (latest?.turn !== turn) {
      refuse(
        "This chat's agent can only fork from its latest turn, not from an earlier one.",
      );
    }
  }

  private async fork(
    source: Thread,
    sourceSeqEnd: number,
    environmentId: string,
  ): Promise<string> {
    try {
      const fork = await this.deps.sdk.threads.fork({
        sourceThreadId: source.id,
        sourceSeqEnd,
        ...(source.title === null ? {} : { title: source.title }),
        environment: { type: "reuse", environmentId },
        origin: "plugin",
        originPluginId: this.deps.pluginId,
      });
      return fork.id;
    } catch (error) {
      if (error instanceof experimental_PluginRpcRefusal) throw error;
      refuse(`The chat could not be forked: ${message(error)}`);
    }
  }

  async rollbackChat(threadId: string, turn: number, sourceSeqEnd: number) {
    const row = this.requireRow(threadId, turn);
    const target = this.pointCommit(row, "end");
    const source = await this.deps.sdk.threads.get({ threadId });
    const environmentId =
      source.environmentId ?? refuse("This chat has no workspace.");
    const workspace = await this.currentWorkspace(threadId);
    await this.assertForkable(source, turn);
    const restored = await this.restoreTo(
      threadId,
      workspace,
      target,
      `Files before rolling back to turn ${turn}`,
    );
    try {
      return { threadId: await this.fork(source, sourceSeqEnd, environmentId) };
    } catch (error) {
      const safety = this.deps.store.restore(threadId, restored.restoreId);
      if (safety !== null) {
        await this.deps.host.call(
          "restore",
          {
            root: workspace.root,
            target: safety.safetyCommit,
            current: target,
            deletions: "all",
          },
          { hostId: workspace.hostId, timeoutMs: RESTORE_TIMEOUT_MS },
        );
        this.deps.store.removeRestore(threadId, restored.restoreId);
        this.deps.invalidate(threadId);
      }
      throw error;
    }
  }

  async forkToWorkspace(threadId: string, turn: number, sourceSeqEnd: number) {
    const row = this.requireRow(threadId, turn);
    const target = this.pointCommit(row, "end");
    const source = await this.deps.sdk.threads.get({ threadId });
    const environment = await this.environment(source.environmentId);
    if (environment === null)
      refuse("This chat has no workspace to fork from.");
    await this.assertForkable(source, turn);
    const created = await this.deps.sdk.environments.experimental_create({
      projectId: source.projectId,
      machine: { type: "existing", hostId: environment.hostId },
      provider: { id: WORKTREE_PROVIDER_ID },
      hold: "user",
      wait: true,
    });
    try {
      const workspace =
        workspaceOf(created) ?? refuse("The new workspace is not ready.");
      const current = await this.snapshot(
        workspace,
        refName(threadId, turn, "fork", created.id),
        `Files of a new workspace before applying turn ${turn}`,
      );
      await this.deps.host.call(
        "restore",
        { root: workspace.root, target, current, deletions: "tracked" },
        { hostId: workspace.hostId, timeoutMs: RESTORE_TIMEOUT_MS },
      );
      const forkId = await this.fork(source, sourceSeqEnd, created.id);
      return { threadId: forkId, environmentId: created.id };
    } catch (error) {
      await this.deps.sdk.environments
        .delete({ environmentId: created.id })
        .catch(() => undefined);
      throw error;
    }
  }

  async turnDiff(
    threadId: string,
    turn: number,
  ): Promise<{ files: FilePatch[]; truncated: boolean }> {
    const row = this.requireRow(threadId, turn);
    if (row.endCommit === null || row.root === null || row.hostId === null) {
      return { files: [], truncated: false };
    }
    const from =
      row.startCommit ??
      this.deps.store.previous(threadId, turn)?.endCommit ??
      null;
    return this.deps.host.call(
      "patches",
      { root: row.root, from, to: row.endCommit },
      { hostId: row.hostId, timeoutMs: SNAPSHOT_TIMEOUT_MS },
    );
  }
}
