/**
 * Org admin routes (protocols.md §6.9; owner: cloud): org settings (managed settings and
 * prompts), org MCP servers, shared snippets and artifact templates.
 *
 * Access: reads are for members (any role), writes for owners and admins (403
 * INSUFFICIENT_ROLE); non-members get 404 ORG_NOT_FOUND; personal orgs answer 409 PERSONAL_ORG
 * (they have no org content). Every write publishes `{kind: "org.<what>", orgId}` to the
 * members' uplink `team` topic through OrgHub so their daemons refetch.
 */
import { z } from "zod";
import type { Env } from "../env";
import { json, type AppContext } from "../app";
import { ApiError, conflict, notFound } from "../lib/errors";
import { uuidv7 } from "../lib/ids";
import { utf8Length } from "../lib/crypto";
import { readJson } from "../lib/validate";
import { membership, param, requireRole, type OrgRow } from "./orgs";

/** Largest template HTML (protocols §6.4.7). */
export const MAX_TEMPLATE_BYTES = 512 * 1024;
/** Most snippets, servers and templates per org (abuse bound). */
export const MAX_ITEMS_PER_ORG = 200;

// ---- schemas ----------------------------------------------------------------------------

const permissionMode = z.enum(["plan", "default", "acceptEdits", "auto", "bypassPermissions"]);
const PERMISSION_RANK: Record<z.infer<typeof permissionMode>, number> = {
  plan: 0,
  default: 1,
  acceptEdits: 2,
  auto: 3,
  bypassPermissions: 4,
};

/** `ManagedSettings` (protocols §6.2). `null` clears a field in a PATCH. */
export const ManagedSettingsSchema = z
  .strictObject({
    defaultPermissionMode: permissionMode.nullable().optional(),
    maxPermissionMode: permissionMode.nullable().optional(),
    enterprisePrivacy: z.literal(true).nullable().optional(),
    allowAgentsEditWorkspaces: z.literal(false).nullable().optional(),
    allowAgentsUsePreviews: z.literal(false).nullable().optional(),
    defaultModel: z.string().trim().min(1).max(100).nullable().optional(),
  })
  .refine(
    (m) =>
      !m.defaultPermissionMode ||
      !m.maxPermissionMode ||
      PERMISSION_RANK[m.defaultPermissionMode] <= PERMISSION_RANK[m.maxPermissionMode],
    { message: "defaultPermissionMode must not be more permissive than maxPermissionMode" },
  );

const promptText = z.string().max(20_000).nullable().optional();
/** `Prompts` (M3 §5.2). */
export const PromptsSchema = z.strictObject({
  general: promptText,
  codeReview: promptText,
  createPr: promptText,
  fixErrors: promptText,
  resolveConflicts: promptText,
  renameBranch: promptText,
});

const SettingsPatchBody = z.strictObject({
  managed: ManagedSettingsSchema.optional(),
  prompts: PromptsSchema.optional(),
});

const itemName = (max: number) =>
  z
    .string()
    .trim()
    .min(1, "must not be empty")
    .max(max)
    .refine((s) => !/[\u0000-\u001f\u007f]/.test(s), "must not contain control characters");

const httpsUrl = z
  .string()
  .trim()
  .max(2048)
  .refine((s) => {
    try {
      const u = new URL(s);
      return u.protocol === "https:" && !!u.hostname && !u.username && !u.password;
    } catch {
      return false;
    }
  }, "must be an https:// URL without credentials");

const McpName = z
  .string()
  .trim()
  .regex(/^[A-Za-z0-9_-]{1,40}$/, "must be 1–40 letters, digits, - or _");
const McpBody = z.strictObject({
  name: McpName,
  url: httpsUrl,
  transport: z.enum(["http", "sse"]),
  auth: z.enum(["none", "oauth"]),
});
const McpPatch = McpBody.partial();

const keyword = z.string().trim().regex(/^[a-z0-9-]{1,32}$/, "must be 1–32 lowercase letters, digits or dashes");
const snippetBody = z.string().max(20_000).refine((s) => s.trim().length > 0, "must not be empty");
const SnippetBody = z.strictObject({
  name: itemName(100),
  keyword: keyword.nullable().optional(),
  body: snippetBody,
});
const SnippetPatch = z.strictObject({
  name: itemName(100).optional(),
  keyword: keyword.nullable().optional(),
  body: snippetBody.optional(),
});

const TemplateBody = z.strictObject({
  name: itemName(100),
  description: z.string().trim().max(500).nullable().optional(),
  html: z.string().min(1, "must not be empty"),
});
const TemplatePatch = TemplateBody.partial();

/** JSON bodies are capped well above the content limits (escaping can grow a body). */
const SMALL_BODY = 64 * 1024;
const TEMPLATE_BODY = 4 * 1024 * 1024;

// ---- helpers ----------------------------------------------------------------------------

/** The caller's membership of a team org (404 non-member, 409 personal). */
async function teamMembership(c: AppContext): Promise<OrgRow> {
  const { sub } = c.get("auth");
  const row = await membership(c.env, param(c, "id"), sub);
  if (row.kind === "personal") {
    throw conflict("A personal organization has no organization settings.", "PERSONAL_ORG");
  }
  return row;
}

/** Same, and the caller must be an owner or admin. */
async function adminMembership(c: AppContext): Promise<OrgRow> {
  const row = await teamMembership(c);
  requireRole(row, "admin");
  return row;
}

/** Tells every member's daemon to refetch (best effort: a failing hub never fails the write). */
export async function publishOrgEvent(env: Env, orgId: string, kind: "org.settings" | "org.mcp" | "org.snippets" | "org.templates"): Promise<void> {
  try {
    await env.ORG_HUB.get(env.ORG_HUB.idFromName(orgId)).publish(orgId, { kind, orgId });
  } catch (e) {
    console.warn(`org event ${kind} for ${orgId} not published`, e);
  }
}

async function countIn(env: Env, table: "org_snippets" | "org_mcp_servers" | "org_templates", orgId: string): Promise<number> {
  const r = await env.DB.prepare(`SELECT COUNT(*) AS n FROM ${table} WHERE org_id = ?`).bind(orgId).first<{ n: number }>();
  return r?.n ?? 0;
}

function limitReached(what: string): ApiError {
  return conflict(`This organization already has ${MAX_ITEMS_PER_ORG} ${what}.`, "LIMIT_REACHED");
}

/** `WHERE` clause that keeps an org's table under the cap (checked in the INSERT itself, so concurrent creates can't pass it). */
const UNDER_CAP = (table: "org_snippets" | "org_mcp_servers" | "org_templates") =>
  `(SELECT COUNT(*) FROM ${table} WHERE org_id = ?) < ${MAX_ITEMS_PER_ORG}`;

const isUniqueViolation = (e: unknown) => e instanceof Error && /UNIQUE constraint failed/i.test(e.message);

/** Drops `null`/`undefined` fields (stored JSON keeps only what is set). */
function compact<T extends Record<string, unknown>>(o: T): Partial<T> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(o)) if (v !== null && v !== undefined && v !== "") out[k] = v;
  return out as Partial<T>;
}

function parseObject(s: string | null | undefined): Record<string, unknown> {
  if (!s) return {};
  try {
    const v = JSON.parse(s);
    return v && typeof v === "object" && !Array.isArray(v) ? v : {};
  } catch {
    return {};
  }
}

// ---- settings ---------------------------------------------------------------------------

interface SettingsRow {
  managed: string;
  prompts: string;
  updated_at: number;
  updated_by: string | null;
  login: string | null;
}

async function readSettings(env: Env, orgId: string) {
  const row = await env.DB.prepare(
    `SELECT s.managed, s.prompts, s.updated_at, s.updated_by, u.login FROM org_settings s
       LEFT JOIN users u ON u.id = s.updated_by WHERE s.org_id = ?`,
  )
    .bind(orgId)
    .first<SettingsRow>();
  return {
    managed: parseObject(row?.managed),
    prompts: parseObject(row?.prompts),
    updatedAt: row?.updated_at ?? 0,
    ...(row?.login ? { updatedBy: row.login } : {}),
  };
}

/** GET /v1/orgs/:id/settings → {managed, prompts, updatedAt, updatedBy?} (member). */
export async function getOrgSettings(c: AppContext): Promise<Response> {
  const row = await teamMembership(c);
  return json(await readSettings(c.env, row.id));
}

/**
 * PATCH /v1/orgs/:id/settings {managed?, prompts?} (admin). Each given object replaces the
 * stored one field by field: a field set to `null` (or left out of a given object) is cleared.
 */
export async function updateOrgSettings(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const { sub } = c.get("auth");
  const body = await readJson(c, SettingsPatchBody, SMALL_BODY);
  const current = await readSettings(c.env, row.id);
  const managed = body.managed !== undefined ? compact(body.managed) : current.managed;
  const prompts = body.prompts !== undefined ? compact(body.prompts) : current.prompts;
  const now = Date.now();
  await c.env.DB.prepare(
    `INSERT INTO org_settings (org_id, managed, prompts, updated_at, updated_by) VALUES (?, ?, ?, ?, ?)
       ON CONFLICT (org_id) DO UPDATE SET managed = excluded.managed, prompts = excluded.prompts,
         updated_at = excluded.updated_at, updated_by = excluded.updated_by`,
  )
    .bind(row.id, JSON.stringify(managed), JSON.stringify(prompts), now, sub)
    .run();
  await publishOrgEvent(c.env, row.id, "org.settings");
  return json(await readSettings(c.env, row.id));
}

// ---- MCP servers ------------------------------------------------------------------------

interface McpRow {
  id: string;
  org_id: string;
  name: string;
  url: string;
  transport: "http" | "sse";
  auth: "none" | "oauth";
  updated_at: number;
}

const toMcp = (r: McpRow) => ({
  id: r.id,
  orgId: r.org_id,
  name: r.name,
  url: r.url,
  transport: r.transport,
  auth: r.auth,
  updatedAt: r.updated_at,
});

async function mcpRow(env: Env, orgId: string, sid: string): Promise<McpRow> {
  const r = await env.DB.prepare("SELECT * FROM org_mcp_servers WHERE id = ? AND org_id = ?").bind(sid, orgId).first<McpRow>();
  if (!r) throw notFound("No such MCP server.", "MCP_SERVER_NOT_FOUND");
  return r;
}

async function mcpNameTaken(env: Env, orgId: string, name: string, exceptId: string): Promise<boolean> {
  const r = await env.DB.prepare("SELECT 1 AS x FROM org_mcp_servers WHERE org_id = ? AND name = ? COLLATE NOCASE AND id != ?")
    .bind(orgId, name, exceptId)
    .first();
  return !!r;
}

const duplicateName = () => conflict("An MCP server with this name already exists in the organization.", "DUPLICATE_NAME");

/** GET /v1/orgs/:id/mcp-servers → {servers} (member). */
export async function listOrgMcpServers(c: AppContext): Promise<Response> {
  const row = await teamMembership(c);
  const { results } = await c.env.DB.prepare("SELECT * FROM org_mcp_servers WHERE org_id = ? ORDER BY name COLLATE NOCASE")
    .bind(row.id)
    .all<McpRow>();
  return json({ servers: results.map(toMcp) });
}

/** POST /v1/orgs/:id/mcp-servers {name, url, transport, auth} → OrgMcpServer (admin). */
export async function createOrgMcpServer(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const { sub } = c.get("auth");
  const body = await readJson(c, McpBody, SMALL_BODY);
  if ((await countIn(c.env, "org_mcp_servers", row.id)) >= MAX_ITEMS_PER_ORG) throw limitReached("MCP servers");
  const now = Date.now();
  const r: McpRow = { id: uuidv7(now), org_id: row.id, name: body.name, url: body.url, transport: body.transport, auth: body.auth, updated_at: now };
  let changes = 0;
  try {
    // Names are unique case-insensitively (agents match them that way).
    const res = await c.env.DB.prepare(
      `INSERT INTO org_mcp_servers (id, org_id, name, url, transport, auth, created_by, created_at, updated_at)
         SELECT ?, ?, ?, ?, ?, ?, ?, ?, ? WHERE ${UNDER_CAP("org_mcp_servers")}
           AND NOT EXISTS (SELECT 1 FROM org_mcp_servers WHERE org_id = ? AND name = ? COLLATE NOCASE)`,
    )
      .bind(r.id, r.org_id, r.name, r.url, r.transport, r.auth, sub, now, now, row.id, row.id, r.name)
      .run();
    changes = res.meta.changes;
  } catch (e) {
    if (isUniqueViolation(e)) throw duplicateName();
    throw e;
  }
  if (changes === 0) {
    if (await mcpNameTaken(c.env, row.id, r.name, r.id)) throw duplicateName();
    throw limitReached("MCP servers");
  }
  await publishOrgEvent(c.env, row.id, "org.mcp");
  return json(toMcp(r), 201);
}

/** PATCH /v1/orgs/:id/mcp-servers/:sid {name?, url?, transport?, auth?} → OrgMcpServer (admin). */
export async function updateOrgMcpServer(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const existing = await mcpRow(c.env, row.id, param(c, "sid"));
  const body = await readJson(c, McpPatch, SMALL_BODY);
  const r: McpRow = { ...existing, ...compact(body), updated_at: Date.now() };
  let changes = 0;
  try {
    const res = await c.env.DB.prepare(
      `UPDATE org_mcp_servers SET name = ?, url = ?, transport = ?, auth = ?, updated_at = ? WHERE id = ?
         AND NOT EXISTS (SELECT 1 FROM org_mcp_servers WHERE org_id = ? AND name = ? COLLATE NOCASE AND id != ?)`,
    )
      .bind(r.name, r.url, r.transport, r.auth, r.updated_at, r.id, row.id, r.name, r.id)
      .run();
    changes = res.meta.changes;
  } catch (e) {
    if (isUniqueViolation(e)) throw duplicateName();
    throw e;
  }
  if (changes === 0) {
    if (await mcpNameTaken(c.env, row.id, r.name, r.id)) throw duplicateName();
    throw notFound("No such MCP server.", "MCP_SERVER_NOT_FOUND");
  }
  await publishOrgEvent(c.env, row.id, "org.mcp");
  return json(toMcp(r));
}

/** DELETE /v1/orgs/:id/mcp-servers/:sid → {} (admin). */
export async function deleteOrgMcpServer(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const existing = await mcpRow(c.env, row.id, param(c, "sid"));
  await c.env.DB.prepare("DELETE FROM org_mcp_servers WHERE id = ?").bind(existing.id).run();
  await publishOrgEvent(c.env, row.id, "org.mcp");
  return json({});
}

// ---- snippets ---------------------------------------------------------------------------

interface SnippetRow {
  id: string;
  org_id: string;
  name: string;
  keyword: string | null;
  body: string;
  created_at: number;
  updated_at: number;
}

const toSnippet = (r: SnippetRow) => ({
  id: r.id,
  name: r.name,
  ...(r.keyword ? { keyword: r.keyword } : {}),
  body: r.body,
  createdAt: r.created_at,
  updatedAt: r.updated_at,
  source: "org" as const,
  orgId: r.org_id,
});

async function snippetRow(env: Env, orgId: string, sid: string): Promise<SnippetRow> {
  const r = await env.DB.prepare("SELECT * FROM org_snippets WHERE id = ? AND org_id = ?").bind(sid, orgId).first<SnippetRow>();
  if (!r) throw notFound("No such snippet.", "SNIPPET_NOT_FOUND");
  return r;
}

const duplicateKeyword = () => conflict("Another organization snippet uses this keyword.", "DUPLICATE_KEYWORD");

/** GET /v1/orgs/:id/snippets → {snippets} (member). */
export async function listOrgSnippets(c: AppContext): Promise<Response> {
  const row = await teamMembership(c);
  const { results } = await c.env.DB.prepare("SELECT * FROM org_snippets WHERE org_id = ? ORDER BY name COLLATE NOCASE, id")
    .bind(row.id)
    .all<SnippetRow>();
  return json({ snippets: results.map(toSnippet) });
}

/** POST /v1/orgs/:id/snippets {name, keyword?, body} → Snippet (admin). */
export async function createOrgSnippet(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const { sub } = c.get("auth");
  const body = await readJson(c, SnippetBody, SMALL_BODY);
  if ((await countIn(c.env, "org_snippets", row.id)) >= MAX_ITEMS_PER_ORG) throw limitReached("snippets");
  const now = Date.now();
  const r: SnippetRow = { id: uuidv7(now), org_id: row.id, name: body.name, keyword: body.keyword ?? null, body: body.body, created_at: now, updated_at: now };
  let changes = 0;
  try {
    const res = await c.env.DB.prepare(
      `INSERT INTO org_snippets (id, org_id, name, keyword, body, created_by, created_at, updated_at)
         SELECT ?, ?, ?, ?, ?, ?, ?, ? WHERE ${UNDER_CAP("org_snippets")}`,
    )
      .bind(r.id, r.org_id, r.name, r.keyword, r.body, sub, now, now, row.id)
      .run();
    changes = res.meta.changes;
  } catch (e) {
    if (isUniqueViolation(e)) throw duplicateKeyword();
    throw e;
  }
  if (changes === 0) throw limitReached("snippets");
  await publishOrgEvent(c.env, row.id, "org.snippets");
  return json(toSnippet(r), 201);
}

/** PATCH /v1/orgs/:id/snippets/:sid {name?, keyword?, body?} → Snippet (admin; `keyword: null` clears). */
export async function updateOrgSnippet(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const existing = await snippetRow(c.env, row.id, param(c, "sid"));
  const body = await readJson(c, SnippetPatch, SMALL_BODY);
  const r: SnippetRow = {
    ...existing,
    name: body.name ?? existing.name,
    body: body.body ?? existing.body,
    keyword: body.keyword === undefined ? existing.keyword : body.keyword,
    updated_at: Date.now(),
  };
  try {
    await c.env.DB.prepare("UPDATE org_snippets SET name = ?, keyword = ?, body = ?, updated_at = ? WHERE id = ?")
      .bind(r.name, r.keyword, r.body, r.updated_at, r.id)
      .run();
  } catch (e) {
    if (isUniqueViolation(e)) throw duplicateKeyword();
    throw e;
  }
  await publishOrgEvent(c.env, row.id, "org.snippets");
  return json(toSnippet(r));
}

/** DELETE /v1/orgs/:id/snippets/:sid → {} (admin). */
export async function deleteOrgSnippet(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const existing = await snippetRow(c.env, row.id, param(c, "sid"));
  await c.env.DB.prepare("DELETE FROM org_snippets WHERE id = ?").bind(existing.id).run();
  await publishOrgEvent(c.env, row.id, "org.snippets");
  return json({});
}

// ---- templates --------------------------------------------------------------------------

interface TemplateRow {
  id: string;
  org_id: string;
  name: string;
  description: string | null;
  r2_key: string;
  updated_at: number;
}

const toTemplate = (r: TemplateRow) => ({
  id: r.id,
  orgId: r.org_id,
  name: r.name,
  ...(r.description ? { description: r.description } : {}),
  updatedAt: r.updated_at,
});

const templateKey = (id: string) => `templates/${id}.html`;

async function templateRow(env: Env, orgId: string, tid: string): Promise<TemplateRow> {
  const r = await env.DB.prepare("SELECT * FROM org_templates WHERE id = ? AND org_id = ?").bind(tid, orgId).first<TemplateRow>();
  if (!r) throw notFound("No such template.", "TEMPLATE_NOT_FOUND");
  return r;
}

function checkTemplateSize(html: string): void {
  if (utf8Length(html) > MAX_TEMPLATE_BYTES) {
    throw new ApiError(413, "PAYLOAD_TOO_LARGE", `Templates are at most ${MAX_TEMPLATE_BYTES / 1024} KiB.`);
  }
}

/** GET /v1/orgs/:id/templates → {templates} (member; without HTML). */
export async function listOrgTemplates(c: AppContext): Promise<Response> {
  const row = await teamMembership(c);
  const { results } = await c.env.DB.prepare("SELECT * FROM org_templates WHERE org_id = ? ORDER BY name COLLATE NOCASE, id")
    .bind(row.id)
    .all<TemplateRow>();
  return json({ templates: results.map(toTemplate) });
}

/** POST /v1/orgs/:id/templates {name, description?, html} → ArtifactTemplate (admin; HTML ≤ 512 KiB → 413). */
export async function createOrgTemplate(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const { sub } = c.get("auth");
  const body = await readJson(c, TemplateBody, TEMPLATE_BODY);
  checkTemplateSize(body.html);
  if ((await countIn(c.env, "org_templates", row.id)) >= MAX_ITEMS_PER_ORG) throw limitReached("templates");
  const now = Date.now();
  const id = uuidv7(now);
  const r: TemplateRow = { id, org_id: row.id, name: body.name, description: body.description ?? null, r2_key: templateKey(id), updated_at: now };
  // D1 first (atomic cap check), then R2; a failed put removes the row so no
  // template points at missing HTML and no blob is left without a row.
  const res = await c.env.DB.prepare(
    `INSERT INTO org_templates (id, org_id, name, description, r2_key, created_by, updated_at)
       SELECT ?, ?, ?, ?, ?, ?, ? WHERE ${UNDER_CAP("org_templates")}`,
  )
    .bind(r.id, r.org_id, r.name, r.description, r.r2_key, sub, now, row.id)
    .run();
  if (res.meta.changes === 0) throw limitReached("templates");
  try {
    await c.env.BLOBS.put(r.r2_key, body.html, { httpMetadata: { contentType: "text/html; charset=utf-8" } });
  } catch (e) {
    await c.env.DB.prepare("DELETE FROM org_templates WHERE id = ?").bind(r.id).run();
    throw e;
  }
  await publishOrgEvent(c.env, row.id, "org.templates");
  return json(toTemplate(r), 201);
}

/** GET /v1/orgs/:id/templates/:tid → ArtifactTemplate & {html} (member). */
export async function getOrgTemplate(c: AppContext): Promise<Response> {
  const row = await teamMembership(c);
  const t = await templateRow(c.env, row.id, param(c, "tid"));
  const obj = await c.env.BLOBS.get(t.r2_key);
  if (!obj) throw notFound("This template's HTML is missing.", "TEMPLATE_NOT_FOUND");
  return json({ ...toTemplate(t), html: await obj.text() });
}

/** PATCH /v1/orgs/:id/templates/:tid {name?, description?, html?} → ArtifactTemplate (admin). */
export async function updateOrgTemplate(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const existing = await templateRow(c.env, row.id, param(c, "tid"));
  const body = await readJson(c, TemplatePatch, TEMPLATE_BODY);
  if (body.html !== undefined) {
    checkTemplateSize(body.html);
    await c.env.BLOBS.put(existing.r2_key, body.html, { httpMetadata: { contentType: "text/html; charset=utf-8" } });
  }
  const r: TemplateRow = {
    ...existing,
    name: body.name ?? existing.name,
    description: body.description === undefined ? existing.description : body.description,
    updated_at: Date.now(),
  };
  await c.env.DB.prepare("UPDATE org_templates SET name = ?, description = ?, updated_at = ? WHERE id = ?")
    .bind(r.name, r.description, r.updated_at, r.id)
    .run();
  await publishOrgEvent(c.env, row.id, "org.templates");
  return json(toTemplate(r));
}

/** DELETE /v1/orgs/:id/templates/:tid → {} (admin). */
export async function deleteOrgTemplate(c: AppContext): Promise<Response> {
  const row = await adminMembership(c);
  const existing = await templateRow(c.env, row.id, param(c, "tid"));
  await c.env.DB.prepare("DELETE FROM org_templates WHERE id = ?").bind(existing.id).run();
  await c.env.BLOBS.delete(existing.r2_key);
  await publishOrgEvent(c.env, row.id, "org.templates");
  return json({});
}
