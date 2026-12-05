/**
 * Cloud workspaces (protocols.md §4, §6.9; owner: cloudws). Every route answers 501 NOT_ENABLED
 * unless CLOUD_WORKSPACES=on. Members of the workspace's org may read and act on it; anyone else
 * gets 404. The Workspace DO owns the state machine, the Session DO the inbox and the items.
 */
import { z } from "zod";
import { flagOn } from "../env";
import { json, requireWebSocket, type AppContext } from "../app";
import { ApiError, conflict, notFound } from "../lib/errors";
import { UUID_RE, uuidv7 } from "../lib/ids";
import { parseWith, queryInt, readJson } from "../lib/validate";
import { CONTAINERS_UNAVAILABLE, deriveTitle, type ActionResult, type CloudWorkspace } from "../do/workspace";
import { MAX_MESSAGE_CHARS } from "../do/session";

function requireEnabled(c: AppContext): void {
  if (!flagOn(c.env.CLOUD_WORKSPACES)) throw new ApiError(501, "NOT_ENABLED", "Cloud workspaces are not enabled on this server.");
}

const nonBlank = (max: number) =>
  z
    .string()
    .max(max)
    .refine((s) => s.trim().length > 0, "must not be empty");

const CreateBody = z.strictObject({
  repoUrl: z
    .string()
    .max(500)
    .url()
    .refine((u) => /^https:\/\//.test(u), "must be an https URL"),
  branch: z
    .string()
    .min(1)
    .max(255)
    // git check-ref-format --branch rules for this charset; a leading "-" would read as an option.
    .regex(/^(?![-\/.])(?!.*\/\/|.*\.\.|.*@\{|.*\.lock(?:\/|$)|.*\/$|.*\/\.|.*\.$)[A-Za-z0-9._\/-]+$/, "must be a valid branch name"),
  task: nonBlank(20_000),
  orgId: z.string().regex(UUID_RE).optional(),
  model: z
    .string()
    .min(1)
    .max(100)
    .regex(/^[A-Za-z0-9._:\[\]-]+$/, "must be a model id")
    .optional(),
});

const MessageBody = z.strictObject({
  text: nonBlank(MAX_MESSAGE_CHARS),
  mode: z.enum(["queue", "steer"]).default("queue"),
});

const ListQuery = z.object({ orgId: z.string().regex(UUID_RE).optional() });
const ItemsQuery = z.object({ after: queryInt(0, Number.MAX_SAFE_INTEGER).optional() });

const workspaceStub = (c: AppContext, id: string) => c.env.WORKSPACE.get(c.env.WORKSPACE.idFromName(id));
const sessionStub = (c: AppContext, id: string) => c.env.SESSION.get(c.env.SESSION.idFromName(id));

/** The workspace row when the caller is a member of its org; 404 otherwise. */
async function memberWorkspace(c: AppContext, id: string): Promise<{ id: string; sessionId: string }> {
  if (!UUID_RE.test(id)) throw notFound("No such workspace.");
  const row = await c.env.DB.prepare(
    `SELECT w.id, w.session_id FROM cloud_workspaces w JOIN memberships m ON m.org_id = w.org_id AND m.user_id = ? WHERE w.id = ?`,
  )
    .bind(c.get("auth").sub, id)
    .first<{ id: string; session_id: string | null }>();
  if (!row || !row.session_id) throw notFound("No such workspace.");
  return { id: row.id, sessionId: row.session_id };
}

/** An action result as a response: refusals are 409 with the code (`ARCHIVED`, `INVALID_STATE`). */
function actionResponse(r: ActionResult): Response {
  if (r.ok) return json({ workspace: r.workspace });
  if (r.code === "NOT_FOUND") throw notFound("No such workspace.");
  throw conflict(r.message, r.code);
}

/** POST /v1/cloud/workspaces {repoUrl, branch, task, orgId?, model?} → 201 {workspace} */
export async function createCloudWorkspace(c: AppContext): Promise<Response> {
  requireEnabled(c);
  const body = await readJson(c, CreateBody, 64 * 1024);
  const userId = c.get("auth").sub;
  const orgId = body.orgId ?? userId; // the personal org shares the user's id
  const member = await c.env.DB.prepare("SELECT role FROM memberships WHERE org_id = ? AND user_id = ?")
    .bind(orgId, userId)
    .first<{ role: string }>();
  if (!member) throw notFound("No such organization.", "ORG_NOT_FOUND");

  const now = Date.now();
  const id = uuidv7(now);
  const sessionId = uuidv7(now);
  const title = deriveTitle(body.task, body.repoUrl, body.branch);
  await c.env.DB.prepare(
    `INSERT INTO cloud_workspaces (id, org_id, created_by, repo_url, branch, state, created_at, title, session_id, updated_at)
     VALUES (?, ?, ?, ?, ?, 'initializing', ?, ?, ?, ?)`,
  )
    .bind(id, orgId, userId, body.repoUrl, body.branch, now, title, sessionId, now)
    .run();
  const ws = await workspaceStub(c, id).create({
    id,
    orgId,
    createdBy: userId,
    repoUrl: body.repoUrl,
    branch: body.branch,
    task: body.task,
    sessionId,
    title,
    ...(body.model ? { model: body.model } : {}),
  });
  // A workspace whose container could not start is still created (state `failed`, failure code).
  return json({ workspace: ws }, 201);
}

/** GET /v1/cloud/workspaces?orgId= → {workspaces} (the caller's orgs, newest first, ≤ 100). */
export async function listCloudWorkspaces(c: AppContext): Promise<Response> {
  requireEnabled(c);
  const q = parseWith(ListQuery, c.req.query());
  const userId = c.get("auth").sub;
  if (q.orgId) {
    const member = await c.env.DB.prepare("SELECT 1 AS ok FROM memberships WHERE org_id = ? AND user_id = ?").bind(q.orgId, userId).first();
    if (!member) throw notFound("No such organization.", "ORG_NOT_FOUND");
  }
  const rows = await c.env.DB.prepare(
    `SELECT w.id FROM cloud_workspaces w JOIN memberships m ON m.org_id = w.org_id AND m.user_id = ?
     WHERE (? IS NULL OR w.org_id = ?) ORDER BY COALESCE(w.updated_at, w.created_at) DESC LIMIT 100`,
  )
    .bind(userId, q.orgId ?? null, q.orgId ?? null)
    .all<{ id: string }>();
  const all = await Promise.all(rows.results.map((r) => workspaceStub(c, r.id).get()));
  const workspaces = all.filter((w): w is CloudWorkspace => w !== null).sort((a, b) => b.updatedAt - a.updatedAt);
  return json({ workspaces });
}

/** GET /v1/cloud/workspaces/:id → {workspace} */
export async function getCloudWorkspace(c: AppContext): Promise<Response> {
  requireEnabled(c);
  const { id } = await memberWorkspace(c, c.req.param("id") ?? "");
  const ws = await workspaceStub(c, id).get();
  if (!ws) throw notFound("No such workspace.");
  return json({ workspace: ws });
}

/** POST /v1/cloud/workspaces/:id/sleep → {workspace} (409 ARCHIVED / INVALID_STATE) */
export async function sleepCloudWorkspace(c: AppContext): Promise<Response> {
  requireEnabled(c);
  const { id } = await memberWorkspace(c, c.req.param("id") ?? "");
  return actionResponse(await workspaceStub(c, id).sleep());
}

/**
 * POST /v1/cloud/workspaces/:id/wake → {workspace}. 409 ARCHIVED; 409 CONTAINERS_UNAVAILABLE when
 * the relaunch failed because this server has no container runtime (the workspace stays `failed`).
 */
export async function wakeCloudWorkspace(c: AppContext): Promise<Response> {
  requireEnabled(c);
  const { id } = await memberWorkspace(c, c.req.param("id") ?? "");
  const r = await workspaceStub(c, id).wake();
  if (r.ok && r.workspace.state === "failed" && r.workspace.failure?.code === CONTAINERS_UNAVAILABLE) {
    throw conflict(r.workspace.failure.message, CONTAINERS_UNAVAILABLE);
  }
  return actionResponse(r);
}

/** POST /v1/cloud/workspaces/:id/archive → {workspace} (idempotent) */
export async function archiveCloudWorkspace(c: AppContext): Promise<Response> {
  requireEnabled(c);
  const { id } = await memberWorkspace(c, c.req.param("id") ?? "");
  return actionResponse(await workspaceStub(c, id).archive());
}

/**
 * POST /v1/cloud/workspaces/:id/messages {text, mode} → 201 {messageId}. `queue` (default) is
 * delivered after the current turn, `steer` at once. 409 ARCHIVED on an archived workspace; a
 * sleeping workspace is woken (best effort; the message waits in the inbox either way).
 */
export async function sendCloudMessage(c: AppContext): Promise<Response> {
  requireEnabled(c);
  const { id, sessionId } = await memberWorkspace(c, c.req.param("id") ?? "");
  const body = await readJson(c, MessageBody, 512 * 1024);
  const stub = workspaceStub(c, id);
  const ws = await stub.get();
  if (!ws) throw notFound("No such workspace.");
  if (ws.state === "archived") throw conflict("This cloud workspace is archived.", "ARCHIVED");
  const { messageId } = await sessionStub(c, sessionId).enqueue({ text: body.text, mode: body.mode, by: c.get("auth").sub });
  if (ws.state === "sleeping") c.executionCtx.waitUntil(stub.wake().catch((e: unknown) => console.warn("wake on send failed", e)));
  return json({ messageId }, 201);
}

/**
 * GET /v1/cloud/workspaces/:id/changes → {runs: [{generation, at, base, files, patch, truncated}]}:
 * what each recent container changed relative to the remote, newest first (kept after the
 * container is gone; the way a run's results get out while no git credentials are wired).
 */
export async function cloudWorkspaceChanges(c: AppContext): Promise<Response> {
  requireEnabled(c);
  const { sessionId } = await memberWorkspace(c, c.req.param("id") ?? "");
  return json(await sessionStub(c, sessionId).changes());
}

/** GET /v1/cloud/sessions/:id/items?after= → {items, revision, hasMore} (members of the workspace's org). */
export async function cloudSessionItems(c: AppContext): Promise<Response> {
  requireEnabled(c);
  const sessionId = c.req.param("id") ?? "";
  if (!UUID_RE.test(sessionId)) throw notFound("No such session.");
  const q = parseWith(ItemsQuery, c.req.query());
  const row = await c.env.DB.prepare(
    `SELECT w.id FROM cloud_workspaces w JOIN memberships m ON m.org_id = w.org_id AND m.user_id = ? WHERE w.session_id = ?`,
  )
    .bind(c.get("auth").sub, sessionId)
    .first<{ id: string }>();
  if (!row) throw notFound("No such session.");
  return json(await sessionStub(c, sessionId).readItems(q.after ?? 0));
}

/** GET /v1/cloud/sessions/:id/connect (WebSocket): the container's connect-back; the Session DO checks the secret. */
export async function containerConnect(c: AppContext): Promise<Response> {
  requireEnabled(c);
  requireWebSocket(c);
  const id = c.req.param("id") ?? "";
  if (!UUID_RE.test(id)) throw notFound();
  const headers = new Headers({ Upgrade: "websocket", Authorization: c.req.header("authorization") ?? "" });
  return sessionStub(c, id).fetch(new Request("https://internal/connect", { headers }));
}
