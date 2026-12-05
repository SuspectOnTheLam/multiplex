/**
 * Organizations, members and invites (protocols.md §5.9).
 *
 * Roles: owner > admin > member. Owners can do everything; admins rename, invite, and manage
 * members (not owners); members read. Every org keeps at least one owner. A personal org (id =
 * its user's id) has exactly one member and can be neither deleted, left nor shared.
 *
 * Non-members get 404 for an org, so org ids never leak.
 */
import { z } from "zod";
import type { Env } from "../env";
import { json, type AppContext } from "../app";
import { ApiError, conflict, forbidden, notFound } from "../lib/errors";
import { randomToken, sha256Hex } from "../lib/crypto";
import { uuidv7 } from "../lib/ids";
import { readJson } from "../lib/validate";
import { unpublishArtifactsOf } from "./artifacts";
import { revokeSharesOf, revokeSharesOfOrg } from "./team";

export const INVITE_TTL_MS = 7 * 24 * 60 * 60 * 1000;
const INVITE_PREFIX = "mxi_";

export type Role = "owner" | "admin" | "member";
export type Plan = "free" | "pro" | "team" | "enterprise";

export interface Org {
  id: string;
  name: string;
  kind: "personal" | "team";
  plan: Plan;
  role: Role;
}

export interface OrgMember {
  userId: string;
  login: string;
  name?: string;
  avatarUrl?: string;
  role: Role;
  joinedAt: number;
}

const RANK: Record<Role, number> = { member: 0, admin: 1, owner: 2 };

const orgName = z
  .string()
  .trim()
  .min(1, "must not be empty")
  .max(80)
  .refine((s) => !/[\u0000-\u001f\u007f]/.test(s), "must not contain control characters");

const NameBody = z.strictObject({ name: orgName });
const InviteBody = z.strictObject({ role: z.enum(["admin", "member"]) });
const RoleBody = z.strictObject({ role: z.enum(["owner", "admin", "member"]) });
const idParam = z.string().min(1).max(128).regex(/^[A-Za-z0-9._:-]+$/);
const tokenParam = z.string().min(16).max(200).regex(/^[A-Za-z0-9_-]+$/);

export interface OrgRow {
  id: string;
  name: string;
  kind: "personal" | "team";
  plan: Plan;
  role: Role;
}

const toOrg = (r: OrgRow): Org => ({ id: r.id, name: r.name, kind: r.kind, plan: r.plan, role: r.role });

export function param(c: AppContext, name: string, schema: z.ZodType<string> = idParam): string {
  const r = schema.safeParse(c.req.param(name));
  if (!r.success) throw notFound();
  return r.data;
}

/** The caller's membership of `orgId`, or 404. */
export async function membership(env: Env, orgId: string, userId: string): Promise<OrgRow> {
  const row = await env.DB.prepare(
    `SELECT o.id, o.name, o.kind, o.plan, m.role FROM orgs o JOIN memberships m ON m.org_id = o.id
      WHERE o.id = ? AND m.user_id = ?`,
  )
    .bind(orgId, userId)
    .first<OrgRow>();
  if (!row) throw notFound("No such organization.", "ORG_NOT_FOUND");
  return row;
}

export function requireRole(row: OrgRow, min: Role): void {
  if (RANK[row.role] < RANK[min]) {
    throw forbidden(min === "owner" ? "Only an owner can do this." : "Only an owner or admin can do this.", "INSUFFICIENT_ROLE");
  }
}

export function requireTeam(row: OrgRow): void {
  if (row.kind === "personal") throw conflict("A personal organization can't be shared, left or deleted.", "PERSONAL_ORG");
}

async function ownerCount(env: Env, orgId: string): Promise<number> {
  const r = await env.DB.prepare("SELECT COUNT(*) AS n FROM memberships WHERE org_id = ? AND role = 'owner'")
    .bind(orgId)
    .first<{ n: number }>();
  return r?.n ?? 0;
}

const lastOwner = () => conflict("An organization needs at least one owner. Make someone else an owner first.", "LAST_OWNER");

/** POST /v1/orgs {name} → Org (a team org; the caller is its owner). */
export async function createOrg(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const body = await readJson(c, NameBody, 4096);
  const now = Date.now();
  const id = uuidv7(now);
  await c.env.DB.batch([
    c.env.DB.prepare("INSERT INTO orgs (id, name, kind, created_at) VALUES (?, ?, 'team', ?)").bind(id, body.name, now),
    c.env.DB.prepare("INSERT INTO memberships (org_id, user_id, role, joined_at) VALUES (?, ?, 'owner', ?)").bind(id, sub, now),
  ]);
  return json(toOrg({ id, name: body.name, kind: "team", plan: "free", role: "owner" }), 201);
}

/** PATCH /v1/orgs/:id {name} → Org (owner/admin). */
export async function renameOrg(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const id = param(c, "id");
  const row = await membership(c.env, id, sub);
  requireRole(row, "admin");
  const body = await readJson(c, NameBody, 4096);
  await c.env.DB.prepare("UPDATE orgs SET name = ? WHERE id = ?").bind(body.name, id).run();
  return json(toOrg({ ...row, name: body.name }));
}

/** DELETE /v1/orgs/:id → {} (owner; never a personal org). Unpublishes the org's artifacts. */
export async function deleteOrg(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const id = param(c, "id");
  const row = await membership(c.env, id, sub);
  requireTeam(row);
  requireRole(row, "owner");
  await revokeSharesOfOrg(c.env, id);
  await c.env.DB.prepare("DELETE FROM orgs WHERE id = ?").bind(id).run();
  await unpublishArtifactsOf(c.env, id);
  return json({});
}

async function listMembers(env: Env, orgId: string): Promise<OrgMember[]> {
  const { results } = await env.DB.prepare(
    `SELECT u.id, u.login, u.name, u.avatar_url, m.role, m.joined_at FROM memberships m JOIN users u ON u.id = m.user_id
      WHERE m.org_id = ? ORDER BY CASE m.role WHEN 'owner' THEN 0 WHEN 'admin' THEN 1 ELSE 2 END, u.login`,
  )
    .bind(orgId)
    .all<{ id: string; login: string; name: string | null; avatar_url: string | null; role: Role; joined_at: number }>();
  return results.map(memberOf);
}

function memberOf(r: { id: string; login: string; name: string | null; avatar_url: string | null; role: Role; joined_at: number }): OrgMember {
  return {
    userId: r.id,
    login: r.login,
    ...(r.name ? { name: r.name } : {}),
    ...(r.avatar_url ? { avatarUrl: r.avatar_url } : {}),
    role: r.role,
    joinedAt: r.joined_at,
  };
}

/** GET /v1/orgs/:id/members → {members} (any member). */
export async function orgMembers(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const id = param(c, "id");
  await membership(c.env, id, sub);
  return json({ members: await listMembers(c.env, id) });
}

/** The page an invite link opens: GET /i/:token. */
export const inviteUrl = (env: Env, token: string) => `${env.PUBLIC_ORIGIN}/i/${token}`;

/** POST /v1/orgs/:id/invites {role} → {token, url, expiresAt} (owner/admin; team orgs only). */
export async function createInvite(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const id = param(c, "id");
  const row = await membership(c.env, id, sub);
  requireTeam(row);
  requireRole(row, "admin");
  const body = await readJson(c, InviteBody, 4096);
  const now = Date.now();
  const token = randomToken(24, INVITE_PREFIX);
  const expiresAt = now + INVITE_TTL_MS;
  await c.env.DB.prepare(
    "INSERT INTO org_invites (token_hash, org_id, role, created_by, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?)",
  )
    .bind(await sha256Hex(token), id, body.role, sub, now, expiresAt)
    .run();
  return json({ token, url: inviteUrl(c.env, token), expiresAt }, 201);
}

/** POST /v1/invites/:token/accept → Org. Single use; 7 days. Accepting your own org's invite is a no-op. */
export async function acceptInvite(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const token = param(c, "token", tokenParam);
  const hash = await sha256Hex(token);
  const now = Date.now();
  const inv = await c.env.DB.prepare("SELECT org_id, role, expires_at, accepted_at FROM org_invites WHERE token_hash = ?")
    .bind(hash)
    .first<{ org_id: string; role: Role; expires_at: number; accepted_at: number | null }>();
  if (!inv) throw notFound("This invite link is not valid.", "INVITE_NOT_FOUND");
  const already = await c.env.DB.prepare("SELECT 1 AS x FROM memberships WHERE org_id = ? AND user_id = ?")
    .bind(inv.org_id, sub)
    .first();
  if (already) return json(toOrg(await membership(c.env, inv.org_id, sub)));
  if (inv.accepted_at !== null) throw conflict("This invite link was already used.", "INVITE_USED");
  if (inv.expires_at <= now) throw new ApiError(410, "INVITE_EXPIRED", "This invite link has expired. Ask for a new one.");
  // Claim and join in one transaction (a batch commits or rolls back as a
  // whole): only one caller can flip accepted_at, the membership is added
  // only for that claim, and a failed insert leaves the invite unused.
  const [claimed] = await c.env.DB.batch([
    c.env.DB.prepare(
      "UPDATE org_invites SET accepted_by = ?, accepted_at = ? WHERE token_hash = ? AND accepted_at IS NULL AND expires_at > ?",
    ).bind(sub, now, hash, now),
    c.env.DB.prepare(
      `INSERT INTO memberships (org_id, user_id, role, joined_at)
         SELECT ?, ?, ?, ? WHERE EXISTS (
           SELECT 1 FROM org_invites WHERE token_hash = ? AND accepted_by = ? AND accepted_at = ?)
         ON CONFLICT DO NOTHING`,
    ).bind(inv.org_id, sub, inv.role, now, hash, sub, now),
  ]);
  if (claimed!.meta.changes !== 1) throw conflict("This invite link was already used.", "INVITE_USED");
  return json(toOrg(await membership(c.env, inv.org_id, sub)));
}

async function targetMember(env: Env, orgId: string, userId: string) {
  const r = await env.DB.prepare(
    `SELECT u.id, u.login, u.name, u.avatar_url, m.role, m.joined_at FROM memberships m JOIN users u ON u.id = m.user_id
      WHERE m.org_id = ? AND m.user_id = ?`,
  )
    .bind(orgId, userId)
    .first<{ id: string; login: string; name: string | null; avatar_url: string | null; role: Role; joined_at: number }>();
  if (!r) throw notFound("No such member.", "MEMBER_NOT_FOUND");
  return r;
}

/** PATCH /v1/orgs/:id/members/:userId {role} → OrgMember. */
export async function setMemberRole(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const id = param(c, "id");
  const userId = param(c, "userId");
  const me = await membership(c.env, id, sub);
  requireTeam(me);
  requireRole(me, "admin");
  const body = await readJson(c, RoleBody, 4096);
  const target = await targetMember(c.env, id, userId);
  // Admins manage admins and members; only owners touch owners or make owners.
  if (me.role !== "owner" && (target.role === "owner" || body.role === "owner")) {
    throw forbidden("Only an owner can change an owner, or make someone an owner.", "INSUFFICIENT_ROLE");
  }
  if (target.role === "owner" && body.role !== "owner" && (await ownerCount(c.env, id)) <= 1) throw lastOwner();
  if (target.role !== body.role) {
    // The guard re-checks atomically: no concurrent demotion can leave the org without an owner.
    const r = await c.env.DB.prepare(
      `UPDATE memberships SET role = ?1 WHERE org_id = ?2 AND user_id = ?3
         AND (role != 'owner' OR ?1 = 'owner' OR (SELECT COUNT(*) FROM memberships WHERE org_id = ?2 AND role = 'owner') > 1)`,
    )
      .bind(body.role, id, userId)
      .run();
    if (r.meta.changes !== 1) throw lastOwner();
  }
  return json(memberOf({ ...target, role: body.role }));
}

/**
 * DELETE /v1/orgs/:id/members/:userId → {}. Yourself = leave. The person's published artifacts
 * and shared workspaces in the org are unpublished and revoked: owning one depends on being a member.
 */
export async function removeMember(c: AppContext): Promise<Response> {
  const { sub } = c.get("auth");
  const id = param(c, "id");
  const userId = param(c, "userId");
  const me = await membership(c.env, id, sub);
  requireTeam(me);
  const target = userId === sub ? { role: me.role } : await targetMember(c.env, id, userId);
  if (userId !== sub) {
    requireRole(me, "admin");
    if (me.role !== "owner" && target.role !== "member") {
      throw forbidden("Only an owner can remove an owner or admin.", "INSUFFICIENT_ROLE");
    }
  }
  if (target.role === "owner" && (await ownerCount(c.env, id)) <= 1) throw lastOwner();
  const r = await c.env.DB.prepare(
    `DELETE FROM memberships WHERE org_id = ?1 AND user_id = ?2
       AND (role != 'owner' OR (SELECT COUNT(*) FROM memberships WHERE org_id = ?1 AND role = 'owner') > 1)`,
  )
    .bind(id, userId)
    .run();
  if (r.meta.changes !== 1) throw lastOwner();
  await unpublishArtifactsOf(c.env, id, userId);
  await revokeSharesOf(c.env, id, userId);
  return json({});
}

/** The invite landing page (GET /i/:token, public): tells the reader how to join in the app. */
export async function invitePage(c: AppContext): Promise<Response> {
  const parsed = tokenParam.safeParse(c.req.param("token"));
  const now = Date.now();
  let org: string | null = null;
  let state: "ok" | "invalid" | "used" | "expired" = "invalid";
  if (parsed.success) {
    const row = await c.env.DB.prepare(
      `SELECT o.name, i.expires_at, i.accepted_at FROM org_invites i JOIN orgs o ON o.id = i.org_id WHERE i.token_hash = ?`,
    )
      .bind(await sha256Hex(parsed.data))
      .first<{ name: string; expires_at: number; accepted_at: number | null }>();
    if (row) {
      org = row.name;
      state = row.accepted_at !== null ? "used" : row.expires_at <= now ? "expired" : "ok";
    }
  }
  const title = state === "ok" ? `Join ${org} on Multiplex` : "Multiplex invite";
  const body =
    state === "ok"
      ? `<p>You've been invited to <strong>${escapeHtml(org!)}</strong>.</p>
         <p>In Multiplex, open the organization menu at the top of the sidebar, choose <em>Join with invite link…</em> and paste this page's address.</p>`
      : state === "used"
        ? "<p>This invite link was already used. Ask for a new one.</p>"
        : state === "expired"
          ? "<p>This invite link has expired. Ask for a new one.</p>"
          : "<p>This invite link is not valid.</p>";
  return htmlPage(title, body, state === "ok" ? 200 : state === "invalid" ? 404 : 410);
}

export function escapeHtml(s: string): string {
  return s.replace(/[&<>"']/g, (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[ch]!);
}

/** A tiny self-contained HTML page (no scripts, no external resources). */
export function htmlPage(title: string, bodyHtml: string, status = 200): Response {
  const html = `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="robots" content="noindex"><title>${escapeHtml(title)}</title>
<style>
:root{color-scheme:light dark;--bg:#fafaf9;--fg:#2c2826;--muted:#8e8885;--line:#eae8e6;--ink:#2c2826;--ink-fg:#f3f2f1}
@media (prefers-color-scheme:dark){:root{--bg:#141110;--fg:#eae8e6;--muted:#a5a09c;--line:rgba(255,255,255,.1);--ink:#f3f2f1;--ink-fg:#2c2826}}
body{margin:0;background:var(--bg);color:var(--fg);font:15px/1.55 -apple-system,BlinkMacSystemFont,"Helvetica Neue",sans-serif}
main{max-width:480px;margin:18vh auto 0;padding:0 24px}
h1{font-size:20px;font-weight:600;margin:0 0 12px}
p{color:var(--muted);margin:0 0 12px}strong{color:var(--fg)}
a.button{display:inline-block;margin-top:8px;padding:6px 14px;border-radius:6px;background:var(--ink);color:var(--ink-fg);text-decoration:none;font-weight:500;font-size:13px}
footer{margin-top:32px;padding-top:12px;border-top:1px solid var(--line);color:var(--muted);font-size:12px}
</style></head>
<body><main><h1>${escapeHtml(title)}</h1>${bodyHtml}<footer>Multiplex</footer></main></body></html>`;
  return new Response(html, {
    status,
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-store",
      "Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
      "Referrer-Policy": "no-referrer",
    },
  });
}
