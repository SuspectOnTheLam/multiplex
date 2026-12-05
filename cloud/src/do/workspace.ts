/**
 * Workspace: one Durable Object per cloud workspace (protocols.md §4 "Cloud workspaces", §6.9).
 *
 * State machine (M4):
 *   initializing → starting → running ↔ sleeping → archived;  any live state → failed;
 *   failed → starting (wake retries);  every state but archived → archived.
 *
 * `starting` means a container was launched with a fresh per-workspace secret; the Session DO
 * moves the workspace to `running` when that container connects back. Launching goes through
 * WorkspaceContainer; without a container runtime (CLOUD_CONTAINERS off, tests, `wrangler dev`
 * without Docker) the launch fails with CONTAINERS_UNAVAILABLE and the workspace is `failed`
 * with that code. The container gets the plaintext secret in its env; the Session DO keeps a hash.
 *
 * Failures after the launch reach the workspace too: WorkspaceContainer reports a container exit
 * (`containerExited`; a failed clone, an invalid branch, a crash loop) as `failed` with
 * CONTAINER_EXITED, and an alarm fails a workspace still `starting` after START_TIMEOUT_MS with
 * CONTAINER_START_TIMEOUT. Either way the Session DO learns that no turn runs any more.
 */
import { DurableObject } from "cloudflare:workers";
import type { Env } from "../env";
import { flagOn } from "../env";
import { randomToken, sha256Hex } from "../lib/crypto";

export const WORKSPACE_STATES = ["initializing", "starting", "running", "sleeping", "archived", "failed"] as const;
export type WorkspaceState = (typeof WORKSPACE_STATES)[number];

export const TRANSITIONS: Record<WorkspaceState, readonly WorkspaceState[]> = {
  initializing: ["starting", "failed", "archived"],
  starting: ["running", "sleeping", "failed", "archived"],
  running: ["sleeping", "failed", "archived"],
  sleeping: ["starting", "failed", "archived"],
  failed: ["starting", "archived"],
  archived: [],
};

/** Failure codes a workspace records (`failure.code`). */
export const CONTAINERS_UNAVAILABLE = "CONTAINERS_UNAVAILABLE";
export const CONTAINER_START_FAILED = "CONTAINER_START_FAILED";
export const CONTAINER_EXITED = "CONTAINER_EXITED";
export const CONTAINER_START_TIMEOUT = "CONTAINER_START_TIMEOUT";
export const CREATE_FAILED = "CREATE_FAILED";
/** How long a launched container may take to connect back. */
export const START_TIMEOUT_MS = 3 * 60 * 1000;

export interface WorkspaceFailure {
  code: string;
  message: string;
}

/** What the DO stores. */
export interface WorkspaceRecord {
  id: string;
  orgId: string;
  createdBy: string;
  repoUrl: string;
  branch: string;
  task: string;
  model?: string;
  title: string;
  sessionId: string;
  state: WorkspaceState;
  failure?: WorkspaceFailure;
  containerGeneration: number;
  /** When the current container was launched (the start timeout counts from here). */
  startedAt?: number;
  createdAt: number;
  updatedAt: number;
  revision: number;
}

/** The wire shape (protocols.md §6.4.9 `CloudWorkspace`, plus `createdBy`, `task` and `model`). */
export interface CloudWorkspace {
  id: string;
  orgId: string;
  createdBy: string;
  repoUrl: string;
  branch: string;
  title: string;
  task: string;
  model?: string;
  state: WorkspaceState;
  failure?: WorkspaceFailure;
  sessionId: string;
  createdAt: number;
  updatedAt: number;
}

export type CreateInput = Pick<WorkspaceRecord, "id" | "orgId" | "createdBy" | "repoUrl" | "branch" | "task" | "sessionId"> & {
  model?: string;
  title?: string;
};

/** The result of an action that may be refused. */
export type ActionResult =
  | { ok: true; workspace: CloudWorkspace }
  | { ok: false; code: "ARCHIVED" | "INVALID_STATE" | "NOT_FOUND"; message: string; workspace?: CloudWorkspace };

export function canTransition(from: WorkspaceState, to: WorkspaceState): boolean {
  return TRANSITIONS[from].includes(to);
}

export function publicView(w: WorkspaceRecord): CloudWorkspace {
  const v: CloudWorkspace = {
    id: w.id,
    orgId: w.orgId,
    createdBy: w.createdBy,
    repoUrl: w.repoUrl,
    branch: w.branch,
    title: w.title,
    task: w.task,
    state: w.state,
    sessionId: w.sessionId,
    createdAt: w.createdAt,
    updatedAt: w.updatedAt,
  };
  if (w.model) v.model = w.model;
  if (w.failure) v.failure = { code: w.failure.code, message: w.failure.message };
  return v;
}

/** The title shown for a new workspace: the task's first line (≤ 80 chars), else `<repo> · <branch>`. */
export function deriveTitle(task: string, repoUrl: string, branch: string): string {
  const line = task.split("\n").map((l) => l.trim()).find((l) => l.length > 0) ?? "";
  if (line) return line.length > 80 ? `${line.slice(0, 79).trimEnd()}…` : line;
  const repo = repoUrl.replace(/\/+$/, "").replace(/\.git$/, "").split("/").pop() || "repo";
  return `${repo} · ${branch}`;
}

/** Maps a launch error to the failure the workspace records. */
export function launchFailure(e: unknown): WorkspaceFailure {
  const message = e instanceof Error ? e.message : String(e);
  if (message.includes(CONTAINERS_UNAVAILABLE)) {
    return { code: CONTAINERS_UNAVAILABLE, message: "This server has no container runtime, so cloud runs can't start." };
  }
  return { code: CONTAINER_START_FAILED, message };
}

/**
 * Maps a container exit (WorkspaceContainer's monitor error) to the failure the workspace records.
 * The supervisor's exit codes (cloud/container/supervisor.sh) get plain explanations.
 */
export function exitFailure(error: string): WorkspaceFailure {
  const code = Number(/code\D{0,3}(\d{1,3})\b/i.exec(error)?.[1] ?? NaN);
  const messages: Record<number, string> = {
    64: "The container started without its configuration.",
    65: "Git refused the branch name.",
    66: "The container image has no Claude Code binary.",
    70: "The agent kept stopping, so the container gave up after several restarts.",
    75: "The repository couldn't be cloned or the branch checked out. Cloud workspaces have no git credentials yet, so only public repositories work.",
  };
  const message = messages[code] ?? `The container stopped unexpectedly${Number.isFinite(code) ? ` (exit code ${code})` : ""}.`;
  return { code: CONTAINER_EXITED, message };
}

export class Workspace extends DurableObject<Env> {
  private async load(): Promise<WorkspaceRecord | undefined> {
    return this.ctx.storage.get<WorkspaceRecord>("workspace");
  }

  private async save(w: WorkspaceRecord): Promise<WorkspaceRecord> {
    w.updatedAt = Math.max(Date.now(), w.updatedAt + 1);
    w.revision += 1;
    await this.ctx.storage.put("workspace", w);
    // Mirror into D1 for listing and membership checks; the DO stays the source of truth.
    try {
      await this.env.DB.prepare("UPDATE cloud_workspaces SET state = ?, title = ?, session_id = ?, updated_at = ? WHERE id = ?")
        .bind(w.state, w.title, w.sessionId, w.updatedAt, w.id)
        .run();
    } catch (e) {
      console.warn("cloud_workspaces mirror failed", e);
    }
    return w;
  }

  private session(w: WorkspaceRecord) {
    return this.env.SESSION.get(this.env.SESSION.idFromName(w.sessionId));
  }

  /**
   * Idempotent create: records the workspace, initializes its Session DO, queues the task as the
   * first message and launches the container. Always resolves with the workspace (a launch failure
   * leaves it `failed` with the code).
   */
  async create(input: CreateInput): Promise<CloudWorkspace> {
    const existing = await this.load();
    if (existing) return publicView(existing);
    const now = Date.now();
    let w: WorkspaceRecord = {
      id: input.id,
      orgId: input.orgId,
      createdBy: input.createdBy,
      repoUrl: input.repoUrl,
      branch: input.branch,
      task: input.task,
      title: input.title ?? deriveTitle(input.task, input.repoUrl, input.branch),
      sessionId: input.sessionId,
      state: "initializing",
      containerGeneration: 0,
      createdAt: now,
      updatedAt: now,
      revision: 0,
    };
    if (input.model) w.model = input.model;
    w = await this.save(w);
    try {
      const session = this.session(w);
      await session.init({ sessionId: w.sessionId, workspaceId: w.id });
      if (w.task.trim()) await session.enqueue({ text: w.task, mode: "queue", by: w.createdBy });
    } catch (e) {
      // Never leave a workspace `initializing` for good.
      console.warn("cloud workspace create failed", e);
      w.state = "failed";
      w.failure = { code: CREATE_FAILED, message: "The workspace couldn't be set up. Archive it and try again." };
      return publicView(await this.save(w));
    }
    return publicView(await this.start(w));
  }

  async get(): Promise<CloudWorkspace | null> {
    const w = await this.load();
    return w ? publicView(w) : null;
  }

  /** Low-level transition (tests and internal use). Throws on an illegal move. */
  async transition(to: WorkspaceState, failure?: WorkspaceFailure): Promise<CloudWorkspace> {
    const w = await this.require();
    if (!canTransition(w.state, to)) throw new Error(`INVALID_STATE: cannot go from ${w.state} to ${to}`);
    w.state = to;
    if (to === "failed") w.failure = failure ?? { code: "INTERNAL", message: "failed" };
    else delete w.failure;
    return publicView(await this.save(w));
  }

  /** The container connected back (Session DO): `starting` becomes `running`. */
  async containerConnected(generation: number): Promise<CloudWorkspace | null> {
    const w = await this.load();
    if (!w) return null;
    if (generation === w.containerGeneration && w.state === "starting") {
      w.state = "running";
      delete w.failure;
      delete w.startedAt;
      return publicView(await this.save(w));
    }
    return publicView(w);
  }

  /**
   * WorkspaceContainer: the container of `generation` exited (`error` null for exit code 0). A
   * live workspace becomes `failed` with CONTAINER_EXITED (`sleeping` after a clean exit); a stale
   * generation or a workspace that already moved on is left alone.
   */
  async containerExited(generation: number, error: string | null): Promise<CloudWorkspace | null> {
    const w = await this.load();
    if (!w) return null;
    if (generation !== w.containerGeneration || (w.state !== "starting" && w.state !== "running")) return publicView(w);
    if (error === null) {
      w.state = "sleeping";
      delete w.failure;
    } else {
      w.state = "failed";
      w.failure = exitFailure(error);
    }
    delete w.startedAt;
    await this.session(w).containerStopped(generation);
    return publicView(await this.save(w));
  }

  /** The start timeout: a workspace still `starting` after START_TIMEOUT_MS fails. */
  override async alarm(): Promise<void> {
    const w = await this.load();
    if (!w || w.state !== "starting" || w.startedAt === undefined) return;
    const due = w.startedAt + START_TIMEOUT_MS;
    if (Date.now() < due) {
      await this.ctx.storage.setAlarm(due);
      return;
    }
    await this.stopContainer(w);
    w.state = "failed";
    w.failure = { code: CONTAINER_START_TIMEOUT, message: "The container didn't connect back within 3 minutes." };
    delete w.startedAt;
    await this.session(w).containerStopped(w.containerGeneration);
    await this.save(w);
  }

  /** Stops the container; `starting`/`running` become `sleeping`. Idempotent while asleep. */
  async sleep(): Promise<ActionResult> {
    const w = await this.load();
    if (!w) return { ok: false, code: "NOT_FOUND", message: "No such workspace." };
    if (w.state === "sleeping") return { ok: true, workspace: publicView(w) };
    if (w.state === "archived") return { ok: false, code: "ARCHIVED", message: "This cloud workspace is archived.", workspace: publicView(w) };
    if (w.state !== "starting" && w.state !== "running") {
      return { ok: false, code: "INVALID_STATE", message: `A ${w.state} workspace can't sleep.`, workspace: publicView(w) };
    }
    await this.stopContainer(w);
    w.state = "sleeping";
    delete w.startedAt;
    await this.session(w).setSleeping(true);
    return { ok: true, workspace: publicView(await this.save(w)) };
  }

  /** Relaunches a sleeping or failed workspace; a no-op while starting or running. */
  async wake(): Promise<ActionResult> {
    const w = await this.load();
    if (!w) return { ok: false, code: "NOT_FOUND", message: "No such workspace." };
    if (w.state === "archived") return { ok: false, code: "ARCHIVED", message: "This cloud workspace is archived.", workspace: publicView(w) };
    if (w.state !== "sleeping" && w.state !== "failed") return { ok: true, workspace: publicView(w) };
    return { ok: true, workspace: publicView(await this.start(w)) };
  }

  /** Stops the container and archives the workspace and its session. Idempotent. */
  async archive(): Promise<ActionResult> {
    const w = await this.load();
    if (!w) return { ok: false, code: "NOT_FOUND", message: "No such workspace." };
    if (w.state === "archived") return { ok: true, workspace: publicView(w) };
    await this.stopContainer(w);
    w.state = "archived";
    delete w.failure;
    delete w.startedAt;
    await this.session(w).archive();
    return { ok: true, workspace: publicView(await this.save(w)) };
  }

  /**
   * Launches the container through WorkspaceContainer. Throws `CONTAINERS_UNAVAILABLE` when this
   * server has no container runtime. The container reports its exit back to `containerExited`
   * with `generation`. (Tests replace this method to stand in for a container.)
   */
  async launchContainer(id: string, env: Record<string, string>, generation: number): Promise<void> {
    if (!flagOn(this.env.CLOUD_CONTAINERS)) {
      throw new Error(`${CONTAINERS_UNAVAILABLE}: containers are turned off on this server (CLOUD_CONTAINERS)`);
    }
    await this.env.WORKSPACE_CONTAINER.get(this.env.WORKSPACE_CONTAINER.idFromName(id)).launch(env, { workspaceId: id, generation });
  }

  private async require(): Promise<WorkspaceRecord> {
    const w = await this.load();
    if (!w) throw new Error("NOT_FOUND: workspace not created");
    return w;
  }

  /** Mints a fresh secret, hands its hash to the Session DO and launches the container. */
  private async start(w: WorkspaceRecord): Promise<WorkspaceRecord> {
    const secret = randomToken(32, "mxw_");
    const generation = w.containerGeneration + 1;
    w.containerGeneration = generation;
    await this.session(w).setContainerSecret(await sha256Hex(secret), generation);
    const env: Record<string, string> = {
      MX_AGENT_MODE: "cloud",
      MX_WORKSPACE_ID: w.id,
      MX_SESSION_ID: w.sessionId,
      MX_WORKSPACE_SECRET: secret,
      MX_CONNECT_URL: `${this.env.PUBLIC_ORIGIN.replace(/^http/, "ws")}/v1/cloud/sessions/${w.sessionId}/connect`,
      MX_REPO_URL: w.repoUrl,
      MX_BRANCH: w.branch,
    };
    if (w.model) env.MX_MODEL = w.model;
    try {
      await this.launchContainer(w.id, env, generation);
      w.state = "starting";
      w.startedAt = Date.now();
      delete w.failure;
      await this.ctx.storage.setAlarm(w.startedAt + START_TIMEOUT_MS);
    } catch (e) {
      w.state = "failed";
      w.failure = launchFailure(e);
      delete w.startedAt;
    }
    return this.save(w);
  }

  private async stopContainer(w: WorkspaceRecord): Promise<void> {
    if (!flagOn(this.env.CLOUD_CONTAINERS)) return;
    try {
      await this.env.WORKSPACE_CONTAINER.get(this.env.WORKSPACE_CONTAINER.idFromName(w.id)).stop();
    } catch (e) {
      console.warn("container stop failed", e);
    }
  }
}
