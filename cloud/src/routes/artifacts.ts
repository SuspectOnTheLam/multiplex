/**
 * Published HTML artifacts (protocols.md §6.9, m4-plan §4.3; owner: cloud): versions in R2
 * (`artifacts/<id>/<version>.html`, sha256 kept in D1), visibility (private / org / public),
 * comments with resolve, and the public `/a/:id` pages served with the sandbox CSP.
 *
 * Who sees what:
 * - `private`: the owner only;
 * - `org`: the owner and every member of the artifact's org;
 * - `public`: anyone may read the content (`/a/:id`, `GET …/content`, `GET …/comments`); the
 *   metadata routes and commenting need a signed-in user.
 * Everyone else gets 404 ARTIFACT_NOT_FOUND, so ids never leak. Only the owner publishes
 * versions, renames, changes visibility or unpublishes (viewers get 403 NOT_OWNER).
 *
 * An artifact lives in its org: it exists only while its owner is a member of that org
 * (`LIVE`). Leaving or being removed from an org unpublishes the person's artifacts there, and
 * deleting an org unpublishes all of its artifacts (`unpublishArtifactsOf`); until that cleanup
 * runs, the membership check alone makes them 404 for everyone, owner included.
 */
import { z } from "zod";
import type { Env } from "../env";
import { json, optionalAuth, type AppContext } from "../app";
import { ApiError, conflict, forbidden, notFound, unauthenticated } from "../lib/errors";
import { utf8, utf8Length } from "../lib/crypto";
import { uuidv7, UUID_RE } from "../lib/ids";
import { queryInt, readJson, readQuery } from "../lib/validate";

/** The CSP every published artifact is served with (m4-plan §4.3). */
export const ARTIFACT_CSP =
  "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' https://esm.sh; style-src 'unsafe-inline'; img-src data: blob:; connect-src 'none'";

/** Largest version (protocols §6.4.7). */
export const MAX_ARTIFACT_BYTES = 2 * 1024 * 1024;
/** Versions kept per artifact; older ones are deleted (D1 and R2). */
export const MAX_ARTIFACT_VERSIONS = 50;
/** Longest comment. */
export const MAX_COMMENT_CHARS = 5000;

type Visibility = "private" | "org" | "public";

const visibility = z.enum(["private", "org", "public"]);
const title = z
  .string()
  .trim()
  .min(1, "must not be empty")
  .max(200)
  .refine((s) => !/[\u0000-\u001f\u007f]/.test(s), "must not contain control characters");
const html = z.string().min(1, "must not be empty");
const orgIdField = z.string().min(1).max(128).regex(/^[A-Za-z0-9._:-]+$/);

const CreateBody = z.strictObject({ orgId: orgIdField, title, visibility, html });
const VersionBody = z.strictObject({ html });
const PatchBody = z.strictObject({ title: title.optional(), visibility: visibility.optional() });
const ListQuery = z.strictObject({ scope: z.enum(["mine", "org"]).default("mine"), orgId: orgIdField.optional() });
const VersionQuery = z.strictObject({ version: queryInt(1, 1_000_000).optional() });
const anchor = z
  .strictObject({
    selector: z.string().max(500).optional(),
    x: z.number().finite().optional(),
    y: z.number().finite().optional(),
  })
  .optional();
const CommentBody = z.strictObject({
  version: z.number().int().min(1),
  body: z.string().max(MAX_COMMENT_CHARS).refine((s) => s.trim().length > 0, "must not be empty"),
  anchor,
});
const ResolveBody = z.strictObject({ resolved: z.boolean() });

/** JSON-escaped HTML can be up to ~6× its size; cap the body generously and check the HTML itself. */
const HTML_BODY = 6 * MAX_ARTIFACT_BYTES + 64 * 1024;

// ---- rows ---------------------------------------------------------------------------------

interface ArtifactRow {
  id: string;
  org_id: string;
  owner_id: string;
  owner_login: string;
  title: string;
  visibility: Visibility;
  current_version: number;
  created_at: number;
  updated_at: number;
  comments: number;
}

/** An artifact row that is still published: not deleted, and its owner is still a member of its org. */
const LIVE = `a.deleted_at IS NULL AND EXISTS (SELECT 1 FROM memberships m WHERE m.org_id = a.org_id AND m.user_id = a.owner_id)`;

const SELECT_ARTIFACT = `SELECT a.id, a.org_id, a.owner_id, u.login AS owner_login, a.title, a.visibility, a.current_version,
    a.created_at, a.updated_at,
    (SELECT COUNT(*) FROM artifact_comments c WHERE c.artifact_id = a.id AND c.resolved_at IS NULL) AS comments
  FROM artifacts a JOIN users u ON u.id = a.owner_id`;

export const artifactUrl = (env: Env, id: string) => `${env.PUBLIC_ORIGIN}/a/${id}`;

/** The wire `PublishedArtifact` (protocols §6.4.7). `comments` counts open (unresolved) comments. */
function toArtifact(env: Env, r: ArtifactRow) {
  return {
    id: r.id,
    orgId: r.org_id,
    ownerId: r.owner_id,
    ownerLogin: r.owner_login,
    title: r.title,
    visibility: r.visibility,
    version: r.current_version,
    url: artifactUrl(env, r.id),
    comments: r.comments,
    createdAt: r.created_at,
    updatedAt: r.updated_at,
  };
}

const missing = () => notFound("No such artifact.", "ARTIFACT_NOT_FOUND");

function idParam(c: AppContext, name = "id"): string {
  const v = c.req.param(name) ?? "";
  if (!UUID_RE.test(v)) throw missing();
  return v.toLowerCase();
}

async function loadArtifact(env: Env, id: string): Promise<ArtifactRow | null> {
  return env.DB.prepare(`${SELECT_ARTIFACT} WHERE a.id = ? AND ${LIVE}`).bind(id).first<ArtifactRow>();
}

async function isMember(env: Env, orgId: string, userId: string): Promise<boolean> {
  const r = await env.DB.prepare("SELECT 1 AS x FROM memberships WHERE org_id = ? AND user_id = ?").bind(orgId, userId).first();
  return !!r;
}

/** Whether `userId` (undefined = anonymous) may read the artifact (a `LIVE` row: its owner is a member). */
async function canView(env: Env, a: ArtifactRow, userId: string | undefined): Promise<boolean> {
  if (a.visibility === "public") return true;
  if (!userId) return false;
  if (a.owner_id === userId) return true;
  return a.visibility === "org" && (await isMember(env, a.org_id, userId));
}

/** The artifact if the caller may read it, else 404. `anonymousPublic`: anonymous callers may read public ones. */
async function viewable(c: AppContext, userId: string | undefined): Promise<ArtifactRow> {
  const a = await loadArtifact(c.env, idParam(c));
  if (!a || !(await canView(c.env, a, userId))) throw missing();
  return a;
}

/** The artifact if the caller owns it: 404 when they can't see it, 403 NOT_OWNER when they only view it. */
async function owned(c: AppContext): Promise<ArtifactRow> {
  const { sub } = c.get("auth");
  const a = await viewable(c, sub);
  if (a.owner_id !== sub) throw forbidden("Only the person who published this artifact can do this.", "NOT_OWNER");
  return a;
}

interface OrgKindRow {
  kind: "personal" | "team";
}

async function orgKind(env: Env, orgId: string): Promise<"personal" | "team"> {
  const r = await env.DB.prepare("SELECT kind FROM orgs WHERE id = ?").bind(orgId).first<OrgKindRow>();
  return r?.kind ?? "personal";
}

async function checkVisibility(env: Env, orgId: string, v: Visibility): Promise<void> {
  if (v === "org" && (await orgKind(env, orgId)) === "personal") {
    throw conflict("A personal organization has no members to share with. Choose Private or Public.", "PERSONAL_ORG");
  }
}

function checkSize(h: string): number {
  const n = utf8Length(h);
  if (n > MAX_ARTIFACT_BYTES) {
    throw new ApiError(413, "PAYLOAD_TOO_LARGE", `Artifacts are at most ${MAX_ARTIFACT_BYTES / (1024 * 1024)} MiB per version.`);
  }
  return n;
}

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const d = await crypto.subtle.digest("SHA-256", bytes);
  return Array.from(new Uint8Array(d), (b) => b.toString(16).padStart(2, "0")).join("");
}

export const versionKey = (id: string, version: number) => `artifacts/${id}/${version}.html`;

/** Stores one version (R2 + D1). */
async function putVersion(env: Env, id: string, version: number, h: string, userId: string, now: number): Promise<D1PreparedStatement> {
  const bytes = utf8(h);
  const key = versionKey(id, version);
  await env.BLOBS.put(key, bytes, { httpMetadata: { contentType: "text/html; charset=utf-8" } });
  return env.DB.prepare(
    "INSERT INTO artifact_versions (artifact_id, version, r2_key, size, sha256, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
  ).bind(id, version, key, bytes.byteLength, await sha256Hex(bytes), userId, now);
}

/** Deletes the versions beyond the newest MAX_ARTIFACT_VERSIONS. */
async function prune(env: Env, id: string): Promise<void> {
  const { results } = await env.DB.prepare(
    "SELECT version, r2_key FROM artifact_versions WHERE artifact_id = ? ORDER BY version DESC LIMIT -1 OFFSET ?",
  )
    .bind(id, MAX_ARTIFACT_VERSIONS)
    .all<{ version: number; r2_key: string }>();
  if (!results.length) return;
  await deleteBlobs(env, results.map((r) => r.r2_key));
  await env.DB.batch(results.map((r) => env.DB.prepare("DELETE FROM artifact_versions WHERE artifact_id = ? AND version = ?").bind(id, r.version)));
}

// ---- metadata routes -------------------------------------------------------------------------

/** POST /v1/artifacts {orgId, title, visibility, html} → PublishedArtifact (201). */
export async function createArtifact(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const body = await readJson(c, CreateBody, HTML_BODY);
  if (!(await isMember(c.env, body.orgId, sub))) throw notFound("No such organization.", "ORG_NOT_FOUND");
  await checkVisibility(c.env, body.orgId, body.visibility);
  checkSize(body.html);
  const now = Date.now();
  const id = uuidv7(now);
  const version = await putVersion(c.env, id, 1, body.html, sub, now);
  await c.env.DB.batch([
    c.env.DB.prepare(
      "INSERT INTO artifacts (id, org_id, owner_id, title, visibility, current_version, created_at, updated_at) VALUES (?, ?, ?, ?, ?, 1, ?, ?)",
    ).bind(id, body.orgId, sub, body.title, body.visibility, now, now),
    version,
  ]);
  return json(toArtifact(c.env, (await loadArtifact(c.env, id))!), 201);
}

/**
 * Reserves the next version number in D1 and records it, atomically: the
 * row is inserted and `current_version` moved only if nobody else published
 * a version since `cur` was read (two devices, or a double-triggered
 * Publish). Retries a few times on a lost race, then answers 409.
 */
async function reserveVersion(env: Env, id: string, bytes: Uint8Array, sha: string, userId: string): Promise<number> {
  for (let attempt = 0; attempt < 5; attempt++) {
    const cur = await env.DB.prepare("SELECT current_version FROM artifacts WHERE id = ? AND deleted_at IS NULL")
      .bind(id)
      .first<{ current_version: number }>();
    if (!cur) throw missing();
    const next = cur.current_version + 1;
    const now = Date.now();
    const [inserted] = await env.DB.batch([
      env.DB.prepare(
        `INSERT INTO artifact_versions (artifact_id, version, r2_key, size, sha256, created_by, created_at)
           SELECT ?, ?, ?, ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM artifacts WHERE id = ? AND current_version = ?)
             AND NOT EXISTS (SELECT 1 FROM artifact_versions WHERE artifact_id = ? AND version = ?)`,
      ).bind(id, next, versionKey(id, next), bytes.byteLength, sha, userId, now, id, cur.current_version, id, next),
      env.DB.prepare("UPDATE artifacts SET current_version = ?, updated_at = ? WHERE id = ? AND current_version = ?").bind(
        next,
        now,
        id,
        cur.current_version,
      ),
    ]);
    if ((inserted?.meta.changes ?? 0) === 1) return next;
  }
  throw conflict("Another version of this artifact was published at the same time. Try again.", "VERSION_CONFLICT");
}

/** POST /v1/artifacts/:id/versions {html} → PublishedArtifact (owner). Keeps the newest 50. */
export async function createArtifactVersion(c: AppContext): Promise<Response> {
  const a = await owned(c);
  const { sub } = c.get("auth");
  const body = await readJson(c, VersionBody, HTML_BODY);
  checkSize(body.html);
  const bytes = utf8(body.html);
  // D1 first: only the request that won version `next` writes its R2 key,
  // so a concurrent upload can never overwrite another's bytes.
  const next = await reserveVersion(c.env, a.id, bytes, await sha256Hex(bytes), sub);
  try {
    await c.env.BLOBS.put(versionKey(a.id, next), bytes, { httpMetadata: { contentType: "text/html; charset=utf-8" } });
  } catch (e) {
    // Undo the reservation (unless a newer version already followed it).
    await c.env.DB.batch([
      c.env.DB.prepare("DELETE FROM artifact_versions WHERE artifact_id = ? AND version = ?").bind(a.id, next),
      c.env.DB.prepare(
        "UPDATE artifacts SET current_version = (SELECT COALESCE(MAX(version), 0) FROM artifact_versions WHERE artifact_id = ?) WHERE id = ? AND current_version = ?",
      ).bind(a.id, a.id, next),
    ]);
    throw e;
  }
  await prune(c.env, a.id);
  return json(toArtifact(c.env, (await loadArtifact(c.env, a.id))!));
}

/** GET /v1/artifacts?scope=mine|org&orgId= → {artifacts} (newest first). */
export async function listArtifacts(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const q = readQuery(c, ListQuery);
  let rows: ArtifactRow[];
  if (q.scope === "mine") {
    const filter = q.orgId ? " AND a.org_id = ?" : "";
    const binds = q.orgId ? [sub, q.orgId] : [sub];
    rows = (
      await c.env.DB.prepare(`${SELECT_ARTIFACT} WHERE a.owner_id = ? AND ${LIVE}${filter} ORDER BY a.updated_at DESC, a.id LIMIT 500`)
        .bind(...binds)
        .all<ArtifactRow>()
    ).results;
  } else {
    if (!q.orgId) throw new ApiError(400, "INVALID_REQUEST", "orgId is required for scope=org.");
    if (!(await isMember(c.env, q.orgId, sub))) throw notFound("No such organization.", "ORG_NOT_FOUND");
    rows = (
      await c.env.DB.prepare(
        `${SELECT_ARTIFACT} WHERE a.org_id = ? AND ${LIVE} AND (a.visibility IN ('org', 'public') OR a.owner_id = ?)
          ORDER BY a.updated_at DESC, a.id LIMIT 500`,
      )
        .bind(q.orgId, sub)
        .all<ArtifactRow>()
    ).results;
  }
  return json({ artifacts: rows.map((r) => toArtifact(c.env, r)) });
}

/** GET /v1/artifacts/:id → PublishedArtifact (viewer). */
export async function getArtifact(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  return json(toArtifact(c.env, await viewable(c, sub)));
}

/** PATCH /v1/artifacts/:id {title?, visibility?} → PublishedArtifact (owner). */
export async function updateArtifact(c: AppContext): Promise<Response> {
  const a = await owned(c);
  const body = await readJson(c, PatchBody, 4096);
  if (body.visibility) await checkVisibility(c.env, a.org_id, body.visibility);
  await c.env.DB.prepare("UPDATE artifacts SET title = ?, visibility = ?, updated_at = ? WHERE id = ?")
    .bind(body.title ?? a.title, body.visibility ?? a.visibility, Date.now(), a.id)
    .run();
  return json(toArtifact(c.env, (await loadArtifact(c.env, a.id))!));
}

/** DELETE /v1/artifacts/:id → {} (owner). Removes every version (R2), its comments and the link. */
export async function deleteArtifact(c: AppContext): Promise<Response> {
  const a = await owned(c);
  const { results } = await c.env.DB.prepare("SELECT r2_key FROM artifact_versions WHERE artifact_id = ?").bind(a.id).all<{ r2_key: string }>();
  await deleteBlobs(c.env, results.map((r) => r.r2_key));
  await c.env.DB.prepare("DELETE FROM artifacts WHERE id = ?").bind(a.id).run();
  return json({});
}

/** R2 deletes at most 1000 keys per call. */
async function deleteBlobs(env: Env, keys: string[]): Promise<void> {
  for (let i = 0; i < keys.length; i += 1000) await env.BLOBS.delete(keys.slice(i, i + 1000));
}

/**
 * Unpublishes the artifacts of org `orgId` (only `ownerId`'s when given): every version (R2),
 * comment and link. Called when someone leaves or is removed from an org (their artifacts
 * there) and when an org is deleted (all of them), after the membership is gone. Returns how
 * many were removed.
 */
export async function unpublishArtifactsOf(env: Env, orgId: string, ownerId?: string): Promise<number> {
  const filter = ownerId !== undefined ? " AND owner_id = ?" : "";
  const binds = ownerId !== undefined ? [orgId, ownerId] : [orgId];
  const { results: ids } = await env.DB.prepare(`SELECT id FROM artifacts WHERE org_id = ?${filter}`)
    .bind(...binds)
    .all<{ id: string }>();
  // D1 binds at most 100 parameters per statement.
  for (let i = 0; i < ids.length; i += 90) {
    const chunk = ids.slice(i, i + 90).map((r) => r.id);
    const marks = chunk.map(() => "?").join(", ");
    const { results } = await env.DB.prepare(`SELECT r2_key FROM artifact_versions WHERE artifact_id IN (${marks})`)
      .bind(...chunk)
      .all<{ r2_key: string }>();
    await deleteBlobs(env, results.map((r) => r.r2_key));
    await env.DB.prepare(`DELETE FROM artifacts WHERE id IN (${marks})`).bind(...chunk).run();
  }
  return ids.length;
}

/** GET /v1/artifacts/:id/versions → {versions: [{version, size, sha256, createdAt, createdBy}]} newest first (viewer). */
export async function listArtifactVersions(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const a = await viewable(c, sub);
  const { results } = await c.env.DB.prepare(
    `SELECT v.version, v.size, v.sha256, v.created_at, COALESCE(u.login, v.created_by) AS created_by FROM artifact_versions v
       LEFT JOIN users u ON u.id = v.created_by WHERE v.artifact_id = ? ORDER BY v.version DESC`,
  )
    .bind(a.id)
    .all<{ version: number; size: number; sha256: string; created_at: number; created_by: string }>();
  return json({
    versions: results.map((v) => ({ version: v.version, size: v.size, sha256: v.sha256, createdAt: v.created_at, createdBy: v.created_by })),
  });
}

/** Reads one version's HTML (404 when it was pruned or never existed). */
async function readVersion(env: Env, a: ArtifactRow, version: number | undefined): Promise<{ html: string; version: number; sha256: string }> {
  const v = version ?? a.current_version;
  const row = await env.DB.prepare("SELECT r2_key, sha256 FROM artifact_versions WHERE artifact_id = ? AND version = ?")
    .bind(a.id, v)
    .first<{ r2_key: string; sha256: string }>();
  if (!row) throw notFound("No such version.", "VERSION_NOT_FOUND");
  const obj = await env.BLOBS.get(row.r2_key);
  if (!obj) throw notFound("No such version.", "VERSION_NOT_FOUND");
  return { html: await obj.text(), version: v, sha256: row.sha256 };
}

/** GET /v1/artifacts/:id/content?version= → {html, version, sha256} (owner / org members for org / anyone for public). */
export async function getArtifactContent(c: AppContext): Promise<Response> {
  const a = await viewable(c, optionalAuth(c)?.sub);
  const q = readQuery(c, VersionQuery);
  return json(await readVersion(c.env, a, q.version));
}

// ---- comments ---------------------------------------------------------------------------------

interface CommentRow {
  id: string;
  artifact_id: string;
  version: number;
  user_id: string;
  login: string;
  body: string;
  anchor: string | null;
  created_at: number;
  resolved_at: number | null;
}

const SELECT_COMMENT = `SELECT c.id, c.artifact_id, c.version, c.user_id, u.login, c.body, c.anchor, c.created_at, c.resolved_at
  FROM artifact_comments c JOIN users u ON u.id = c.user_id`;

function toComment(r: CommentRow) {
  let anchorValue: unknown;
  if (r.anchor) {
    try {
      anchorValue = JSON.parse(r.anchor);
    } catch {
      anchorValue = undefined;
    }
  }
  return {
    id: r.id,
    artifactId: r.artifact_id,
    version: r.version,
    userId: r.user_id,
    login: r.login,
    body: r.body,
    ...(anchorValue !== undefined ? { anchor: anchorValue } : {}),
    createdAt: r.created_at,
    ...(r.resolved_at !== null ? { resolvedAt: r.resolved_at } : {}),
  };
}

/** GET /v1/artifacts/:id/comments?version= → {comments} oldest first (viewers; public: anyone). */
export async function listArtifactComments(c: AppContext): Promise<Response> {
  const a = await viewable(c, optionalAuth(c)?.sub);
  const q = readQuery(c, VersionQuery);
  const filter = q.version !== undefined ? " AND c.version = ?" : "";
  const binds: (string | number)[] = q.version !== undefined ? [a.id, q.version] : [a.id];
  const { results } = await c.env.DB.prepare(`${SELECT_COMMENT} WHERE c.artifact_id = ?${filter} ORDER BY c.created_at, c.id LIMIT 1000`)
    .bind(...binds)
    .all<CommentRow>();
  return json({ comments: results.map(toComment) });
}

/** POST /v1/artifacts/:id/comments {version, body, anchor?} → ArtifactComment (201; viewers, public: signed-in users). */
export async function createArtifactComment(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  if (!sub) throw unauthenticated();
  const a = await viewable(c, sub);
  const body = await readJson(c, CommentBody, 32 * 1024);
  const exists = await c.env.DB.prepare("SELECT 1 AS x FROM artifact_versions WHERE artifact_id = ? AND version = ?").bind(a.id, body.version).first();
  if (!exists) throw notFound("No such version.", "VERSION_NOT_FOUND");
  const now = Date.now();
  const id = uuidv7(now);
  await c.env.DB.prepare(
    "INSERT INTO artifact_comments (id, artifact_id, version, user_id, body, anchor, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
  )
    .bind(id, a.id, body.version, sub, body.body, body.anchor ? JSON.stringify(body.anchor) : null, now)
    .run();
  const row = await c.env.DB.prepare(`${SELECT_COMMENT} WHERE c.id = ?`).bind(id).first<CommentRow>();
  return json(toComment(row!), 201);
}

/** PATCH /v1/artifacts/:id/comments/:cid {resolved} → ArtifactComment (the artifact's owner or the comment's author). */
export async function updateArtifactComment(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const a = await viewable(c, sub);
  const cid = c.req.param("cid") ?? "";
  if (!UUID_RE.test(cid)) throw notFound("No such comment.", "COMMENT_NOT_FOUND");
  const existing = await c.env.DB.prepare(`${SELECT_COMMENT} WHERE c.id = ? AND c.artifact_id = ?`).bind(cid.toLowerCase(), a.id).first<CommentRow>();
  if (!existing) throw notFound("No such comment.", "COMMENT_NOT_FOUND");
  if (existing.user_id !== sub && a.owner_id !== sub) {
    throw forbidden("Only the artifact's owner or the comment's author can resolve it.", "NOT_OWNER");
  }
  const body = await readJson(c, ResolveBody, 1024);
  const now = Date.now();
  await c.env.DB.prepare("UPDATE artifact_comments SET resolved_at = ?, resolved_by = ? WHERE id = ?")
    .bind(body.resolved ? now : null, body.resolved ? sub : null, existing.id)
    .run();
  return json(toComment({ ...existing, resolved_at: body.resolved ? now : null }));
}

// ---- public pages -------------------------------------------------------------------------------

/** Headers of a served artifact: sandboxed, never sniffed, briefly cacheable, no cookies. */
export function artifactHeaders(sha256: string): Record<string, string> {
  return {
    "Content-Type": "text/html; charset=utf-8",
    "Content-Security-Policy": ARTIFACT_CSP,
    "X-Content-Type-Options": "nosniff",
    "Cache-Control": "private, max-age=60",
    "Referrer-Policy": "no-referrer",
    "Cross-Origin-Resource-Policy": "same-origin",
    ETag: `"${sha256}"`,
  };
}

async function servePublic(c: AppContext, version: number | undefined): Promise<Response> {
  const a = await loadArtifact(c.env, idParam(c));
  if (!a || a.visibility !== "public") throw missing();
  const v = await readVersion(c.env, a, version);
  return new Response(v.html, { status: 200, headers: artifactHeaders(v.sha256) });
}

/** GET /a/:id (public artifacts only; others 404). */
export async function artifactPage(c: AppContext): Promise<Response> {
  return servePublic(c, undefined);
}

/** GET /a/:id/v/:version (public artifacts only; others 404). */
export async function artifactVersionPage(c: AppContext): Promise<Response> {
  const raw = c.req.param("version") ?? "";
  if (!/^\d{1,7}$/.test(raw) || Number(raw) < 1) throw missing();
  return servePublic(c, Number(raw));
}
