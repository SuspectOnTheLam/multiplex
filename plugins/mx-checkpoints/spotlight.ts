import { createHash } from "node:crypto";
import {
  mkdir,
  mkdtemp,
  readFile,
  readdir,
  rm,
  writeFile,
} from "node:fs/promises";
import path from "node:path";
import type { SpotlightSession, SpotlightTarget } from "./contract.js";
import type { Git } from "./git.js";

export interface SpotlightWatch {
  dispose(): Promise<void>;
}

export type SpotlightWatcher = (
  root: string,
  onChange: () => void,
) => Promise<SpotlightWatch>;

interface StoredSession {
  key: string;
  workspaceRoot: string;
  targetRoot: string;
  baseCommit: string;
  appliedCommit: string;
  startedAt: number;
  syncedAt: number;
  error: string | null;
}

interface LiveSession {
  watch: SpotlightWatch | null;
  running: Promise<void> | null;
  again: boolean;
}

export class SpotlightError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "SpotlightError";
  }
}

export const DIRTY_TARGET_MESSAGE =
  "The main checkout has uncommitted changes. Commit or stash them before starting spotlight.";
export const DRIFT_MESSAGE =
  "The main checkout changed outside spotlight, so syncing stopped. Stop spotlight to put the main checkout back.";

export function spotlightKey(targetRoot: string): string {
  return createHash("sha256").update(targetRoot).digest("hex").slice(0, 16);
}

function refs(key: string) {
  return {
    base: `refs/multiplex/spotlight/${key}/base`,
    applied: `refs/multiplex/spotlight/${key}/applied`,
    beforeStop: `refs/multiplex/spotlight/${key}/before-stop`,
  };
}

export class SpotlightManager {
  private readonly live = new Map<string, LiveSession>();

  constructor(
    private readonly git: Git,
    private readonly paths: { dataDir: string; tempDir: string },
    private readonly watcher: SpotlightWatcher,
    private readonly onChange: (workspaceRoot: string) => void,
    private readonly now: () => number = Date.now,
  ) {}

  private stateDir(): string {
    return path.join(this.paths.dataDir, "spotlight");
  }

  private stateFile(key: string): string {
    return path.join(this.stateDir(), `${key}.json`);
  }

  private async read(key: string): Promise<StoredSession | null> {
    const text = await readFile(this.stateFile(key), "utf8").catch(() => null);
    if (text === null) return null;
    try {
      return JSON.parse(text) as StoredSession;
    } catch {
      return null;
    }
  }

  private async write(session: StoredSession): Promise<void> {
    await mkdir(this.stateDir(), { recursive: true });
    await writeFile(this.stateFile(session.key), JSON.stringify(session));
  }

  private async sessions(): Promise<StoredSession[]> {
    const names = await readdir(this.stateDir()).catch(() => []);
    const found: StoredSession[] = [];
    for (const name of names) {
      if (!name.endsWith(".json")) continue;
      const session = await this.read(name.slice(0, -5));
      if (session !== null) found.push(session);
    }
    return found;
  }

  private view(session: StoredSession): SpotlightSession {
    return {
      workspaceRoot: session.workspaceRoot,
      targetRoot: session.targetRoot,
      baseCommit: session.baseCommit,
      appliedCommit: session.appliedCommit,
      startedAt: session.startedAt,
      syncedAt: session.syncedAt,
      error: session.error,
      active: this.live.get(session.key)?.watch != null,
    };
  }

  async target(workspaceRoot: string): Promise<SpotlightTarget> {
    const root = await this.git.topLevel(workspaceRoot);
    const { gitDir, commonDir } = await this.git.commonDirs(root);
    if (gitDir === commonDir) {
      return {
        targetRoot: null,
        reason:
          "Spotlight works for workspaces that are git worktrees of a main checkout.",
      };
    }
    if (path.basename(commonDir) !== ".git") {
      return {
        targetRoot: null,
        reason: "The repository has no main checkout to spotlight into.",
      };
    }
    return { targetRoot: path.dirname(commonDir), reason: null };
  }

  private async resolve(workspaceRoot: string) {
    const root = await this.git.topLevel(workspaceRoot);
    const target = await this.target(root);
    if (target.targetRoot === null) {
      throw new SpotlightError(target.reason ?? "Spotlight is not available.");
    }
    const targetRoot = await this.git.topLevel(target.targetRoot);
    return { workspaceRoot: root, targetRoot, key: spotlightKey(targetRoot) };
  }

  async status(workspaceRoot: string): Promise<SpotlightSession | null> {
    const root = await this.git.topLevel(workspaceRoot);
    for (const session of await this.sessions()) {
      if (session.workspaceRoot === root || session.targetRoot === root) {
        return this.view(session);
      }
    }
    return null;
  }

  async start(workspaceRoot: string): Promise<SpotlightSession> {
    const resolved = await this.resolve(workspaceRoot);
    const existing = await this.read(resolved.key);
    if (existing !== null) {
      if (existing.workspaceRoot !== resolved.workspaceRoot) {
        throw new SpotlightError(
          `Spotlight is already showing ${existing.workspaceRoot} in the main checkout. Stop it there first.`,
        );
      }
      await this.watch(existing);
      await this.sync(existing.key);
      const current = await this.read(existing.key);
      return this.view(current ?? existing);
    }
    if (!(await this.git.isClean(resolved.targetRoot))) {
      throw new SpotlightError(DIRTY_TARGET_MESSAGE);
    }
    const names = refs(resolved.key);
    const base = await this.git.snapshot({
      root: resolved.targetRoot,
      ref: names.base,
      message: "Multiplex spotlight: main checkout before spotlight",
      tempDir: this.paths.tempDir,
    });
    const workspace = await this.git.snapshot({
      root: resolved.workspaceRoot,
      ref: null,
      message: "Multiplex spotlight: workspace",
      tempDir: this.paths.tempDir,
    });
    const from =
      (base.head !== null && workspace.head !== null
        ? await this.git.mergeBase(
            resolved.targetRoot,
            workspace.head,
            base.head,
          )
        : null) ??
      workspace.head ??
      (await this.git.emptyTree(resolved.targetRoot, this.paths.tempDir));
    try {
      await this.apply(resolved.targetRoot, from, workspace.commit);
    } catch (error) {
      await this.git.deleteRefs(
        resolved.targetRoot,
        `refs/multiplex/spotlight/${resolved.key}/`,
      );
      throw new SpotlightError(
        `The workspace's changes do not apply to the main checkout: ${
          error instanceof Error ? error.message : String(error)
        }`,
      );
    }
    await this.git.updateRef(
      resolved.targetRoot,
      names.applied,
      workspace.commit,
    );
    const at = this.now();
    const session: StoredSession = {
      key: resolved.key,
      workspaceRoot: resolved.workspaceRoot,
      targetRoot: resolved.targetRoot,
      baseCommit: base.commit,
      appliedCommit: workspace.commit,
      startedAt: at,
      syncedAt: at,
      error: null,
    };
    await this.write(session);
    await this.watch(session);
    this.onChange(session.workspaceRoot);
    return this.view(session);
  }

  private async apply(root: string, from: string, to: string): Promise<void> {
    const patch = await this.git.diffText(root, from, to);
    if (patch.trim() === "") return;
    const dir = await mkdtemp(path.join(this.paths.tempDir, "mx-spotlight-"));
    try {
      const file = path.join(dir, "changes.patch");
      await writeFile(file, patch);
      await this.git.applyPatchFile(root, file);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  }

  private async watch(session: StoredSession): Promise<void> {
    const live = this.live.get(session.key) ?? {
      watch: null,
      running: null,
      again: false,
    };
    this.live.set(session.key, live);
    if (live.watch !== null) return;
    live.watch = await this.watcher(session.workspaceRoot, () => {
      this.sync(session.key).catch(() => undefined);
    });
  }

  async sync(key: string): Promise<void> {
    const live = this.live.get(key);
    if (live === undefined) return;
    if (live.running !== null) {
      live.again = true;
      return live.running;
    }
    live.running = (async () => {
      do {
        live.again = false;
        await this.syncOnce(key);
      } while (live.again);
    })().finally(() => {
      live.running = null;
    });
    return live.running;
  }

  private async syncOnce(key: string): Promise<void> {
    const session = await this.read(key);
    if (session === null || session.error !== null) return;
    const workspace = await this.git.snapshot({
      root: session.workspaceRoot,
      ref: null,
      message: "Multiplex spotlight: workspace",
      tempDir: this.paths.tempDir,
    });
    const appliedTree = await this.git.treeOf(
      session.targetRoot,
      session.appliedCommit,
    );
    if (appliedTree === workspace.tree) return;
    try {
      await this.apply(
        session.targetRoot,
        session.appliedCommit,
        workspace.commit,
      );
    } catch {
      await this.write({ ...session, error: DRIFT_MESSAGE });
      this.onChange(session.workspaceRoot);
      return;
    }
    await this.git.updateRef(
      session.targetRoot,
      refs(key).applied,
      workspace.commit,
    );
    await this.write({
      ...session,
      appliedCommit: workspace.commit,
      syncedAt: this.now(),
    });
    this.onChange(session.workspaceRoot);
  }

  async stop(
    workspaceRoot: string,
  ): Promise<{ restored: boolean; safetyCommit: string | null }> {
    const root = await this.git.topLevel(workspaceRoot);
    const session = (await this.sessions()).find(
      (candidate) =>
        candidate.workspaceRoot === root || candidate.targetRoot === root,
    );
    if (session === undefined) return { restored: false, safetyCommit: null };
    const live = this.live.get(session.key);
    if (live !== undefined) {
      this.live.delete(session.key);
      await live.watch?.dispose();
      await live.running?.catch(() => undefined);
    }
    const names = refs(session.key);
    const safety = await this.git.snapshot({
      root: session.targetRoot,
      ref: names.beforeStop,
      message: "Multiplex spotlight: main checkout before stopping",
      tempDir: this.paths.tempDir,
    });
    await this.git.restore({
      root: session.targetRoot,
      target: session.baseCommit,
      current: safety.commit,
      deletions: "all",
      tempDir: this.paths.tempDir,
    });
    for (const ref of [names.base, names.applied]) {
      await this.git.deleteRefs(session.targetRoot, ref).catch(() => undefined);
    }
    await rm(this.stateFile(session.key), { force: true });
    this.onChange(session.workspaceRoot);
    return { restored: true, safetyCommit: safety.commit };
  }

  async dispose(): Promise<void> {
    const sessions = [...this.live.values()];
    this.live.clear();
    for (const live of sessions) {
      await live.watch?.dispose().catch(() => undefined);
    }
  }
}
