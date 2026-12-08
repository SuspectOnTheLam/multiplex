import { randomUUID } from "node:crypto";
import {
  experimental_PluginRpcRefusal,
  type BbPluginApi,
} from "@get-bb/plugin-sdk";
import {
  Checkpoints,
  workspaceOf,
  type CheckpointsHost,
} from "./checkpoints.js";
import {
  checkpointsHostContract,
  checkpointsHostSignals,
  checkpointsRpcContract,
  spotlightTag,
  threadTag,
  type SpotlightStatus,
} from "./contract.js";
import { CheckpointStore, MIGRATIONS, toRestoreView, toView } from "./store.js";

export const HOOK_BUDGET_MS = 1_500;
const SPOTLIGHT_TIMEOUT_MS = 120_000;
const SPOTLIGHT_KEY_PREFIX = "spotlight:";

interface SpotlightRecord {
  environmentId: string;
  hostId: string;
  root: string;
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms).unref();
  });
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export interface CheckpointsPluginOptions {
  hookBudgetMs?: number;
  now?: () => number;
  newId?: () => string;
}

export function createCheckpointsPlugin(
  options: CheckpointsPluginOptions = {},
) {
  return function checkpointsPlugin(bb: BbPluginApi): void {
    const db = bb.storage.database();
    bb.storage.migrate(db, MIGRATIONS);
    const store = new CheckpointStore(db);
    const host: CheckpointsHost = bb.hosts.experimental_client({
      contract: checkpointsHostContract,
      experimental_signals: checkpointsHostSignals,
    });
    const checkpoints = new Checkpoints({
      pluginId: bb.pluginId,
      store,
      host,
      sdk: bb.sdk,
      log: bb.log,
      invalidate: (threadId) =>
        bb.rpc.experimental_invalidate([threadTag(threadId)]),
      now: options.now ?? Date.now,
      newId: options.newId ?? randomUUID,
    });
    const hookBudget = options.hookBudgetMs ?? HOOK_BUDGET_MS;

    bb.experimental_hooks.on("message.dispatch", async (context) => {
      const work = checkpoints.onDispatch(context).catch((error: unknown) => {
        bb.log.warn(
          `checkpoint before turn failed for ${context.thread.id}: ${errorText(error)}`,
        );
      });
      await Promise.race([work, wait(hookBudget)]);
      return { action: "proceed" };
    });
    bb.events.on("experimental_turn.started", ({ thread, sequence }) =>
      checkpoints.onTurnStarted(thread, sequence),
    );
    bb.events.on(
      "experimental_turn.completed",
      ({ thread, sequence, startedSequence, status }) =>
        checkpoints.onTurnCompleted(
          thread,
          { startSeq: startedSequence, endSeq: sequence },
          status === "failed",
        ),
    );
    bb.events.on("thread.failed", ({ thread }) => checkpoints.onFailed(thread));
    bb.events.on("thread.deleted", ({ thread }) =>
      checkpoints.onDeleted(thread.id),
    );

    async function environmentWorkspace(environmentId: string) {
      const environment = await bb.sdk.environments.get({ environmentId });
      const workspace = workspaceOf(environment);
      if (workspace === null) {
        throw new experimental_PluginRpcRefusal({
          code: "conflict",
          message: "This workspace is not ready.",
        });
      }
      return workspace;
    }

    async function spotlightStatus(
      environmentId: string,
    ): Promise<SpotlightStatus> {
      const environment = await bb.sdk.environments.get({ environmentId });
      const workspace = workspaceOf(environment);
      if (workspace === null) {
        return {
          available: false,
          reason: "Spotlight needs a ready git workspace.",
          targetRoot: null,
          session: null,
        };
      }
      const callOptions = {
        hostId: workspace.hostId,
        timeoutMs: SPOTLIGHT_TIMEOUT_MS,
      };
      const target = await host.call(
        "spotlightTarget",
        { workspaceRoot: workspace.root },
        callOptions,
      );
      const { session } = await host.call(
        "spotlightStatus",
        { workspaceRoot: workspace.root },
        callOptions,
      );
      return {
        available: target.targetRoot !== null,
        reason: target.reason,
        targetRoot: target.targetRoot,
        session,
      };
    }

    async function spotlightRecords(): Promise<SpotlightRecord[]> {
      const keys = await bb.storage.kv.list(SPOTLIGHT_KEY_PREFIX);
      const records: SpotlightRecord[] = [];
      for (const key of keys) {
        const record = await bb.storage.kv.get<SpotlightRecord>(key);
        if (record !== undefined) records.push(record);
      }
      return records;
    }

    host.experimental_onSignal("spotlightChanged", async ({ payload }) => {
      const tags = (await spotlightRecords())
        .filter((record) => record.root === payload.workspaceRoot)
        .map((record) => spotlightTag(record.environmentId));
      if (tags.length > 0) bb.rpc.experimental_invalidate(tags);
    });

    bb.rpc.register(checkpointsRpcContract, {
      async list({ threadId }) {
        return {
          checkpoints: store.list(threadId).map(toView),
          restores: store.restores(threadId).map(toRestoreView),
        };
      },
      async turnDiff({ threadId, turn }) {
        return checkpoints.turnDiff(threadId, turn);
      },
      async restore({ threadId, turn, point }) {
        return checkpoints.restore(threadId, turn, point);
      },
      async undoRestore({ threadId, restoreId }) {
        return checkpoints.undoRestore(threadId, restoreId);
      },
      async rollbackChat({ threadId, turn, sourceSeqEnd }) {
        return checkpoints.rollbackChat(threadId, turn, sourceSeqEnd);
      },
      async forkToWorkspace({ threadId, turn, sourceSeqEnd }) {
        return checkpoints.forkToWorkspace(threadId, turn, sourceSeqEnd);
      },
      async spotlightStatus({ environmentId }) {
        return spotlightStatus(environmentId);
      },
      async spotlightStart({ environmentId }) {
        const workspace = await environmentWorkspace(environmentId);
        let workspaceRoot = workspace.root;
        try {
          const session = await host.call(
            "spotlightStart",
            { workspaceRoot: workspace.root },
            { hostId: workspace.hostId, timeoutMs: SPOTLIGHT_TIMEOUT_MS },
          );
          workspaceRoot = session.workspaceRoot;
        } catch (error) {
          throw new experimental_PluginRpcRefusal({
            code: "conflict",
            message: errorText(error),
          });
        }
        await bb.storage.kv.set(`${SPOTLIGHT_KEY_PREFIX}${environmentId}`, {
          environmentId,
          hostId: workspace.hostId,
          root: workspaceRoot,
        } satisfies SpotlightRecord);
        bb.rpc.experimental_invalidate([spotlightTag(environmentId)]);
        return spotlightStatus(environmentId);
      },
      async spotlightStop({ environmentId }) {
        const workspace = await environmentWorkspace(environmentId);
        await host.call(
          "spotlightStop",
          { workspaceRoot: workspace.root },
          { hostId: workspace.hostId, timeoutMs: SPOTLIGHT_TIMEOUT_MS },
        );
        await bb.storage.kv.delete(`${SPOTLIGHT_KEY_PREFIX}${environmentId}`);
        bb.rpc.experimental_invalidate([spotlightTag(environmentId)]);
        return spotlightStatus(environmentId);
      },
    });

    void (async () => {
      const records = await spotlightRecords().catch(() => []);
      for (const record of records) {
        await host
          .call(
            "spotlightStart",
            { workspaceRoot: record.root },
            { hostId: record.hostId, timeoutMs: SPOTLIGHT_TIMEOUT_MS },
          )
          .catch((error: unknown) => {
            bb.log.warn(
              `could not resume spotlight for ${record.environmentId}: ${errorText(error)}`,
            );
          });
      }
    })();
  };
}

export default createCheckpointsPlugin();
