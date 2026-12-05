/**
 * THE route table. Every route of multiplex-api is declared here, once, with its access policy.
 * buildApp() asserts at startup that nothing is registered without a policy.
 */
import type { RouteDef } from "./app";
import { desktopStart, exchangeToken, githubCallback, refreshToken, signOut } from "./routes/auth";
import {
  archiveCloudWorkspace,
  cloudSessionItems,
  cloudWorkspaceChanges,
  containerConnect,
  createCloudWorkspace,
  getCloudWorkspace,
  listCloudWorkspaces,
  sendCloudMessage,
  sleepCloudWorkspace,
  wakeCloudWorkspace,
} from "./routes/cloud";
import { health, jwks, me, models } from "./routes/misc";
import { relayConnect, relayHost, uplink } from "./routes/realtime";
import { syncPull, syncPush } from "./routes/sync";
import { acceptInvite, createInvite, createOrg, deleteOrg, invitePage, orgMembers, removeMember, renameOrg, setMemberRole } from "./routes/orgs";
import { createShare, exportData, getShare, revokeDevice, sharePage } from "./routes/account";
import * as team from "./routes/team";
import * as orgAdmin from "./routes/org-admin";
import * as artifacts from "./routes/artifacts";
import { sendFeedback } from "./routes/feedback";
import { ingestTelemetry, TELEMETRY_BATCH_PATH } from "./routes/telemetry";
import { multiplexMarketplace } from "./routes/marketplace";
import { desktopReleaseFile } from "./routes/desktop";

const PUBLIC = { kind: "public" } as const;
const USER = { kind: "device", scope: "user" } as const;
const CLOUD = { kind: "device", scope: "cloud" } as const;
/** M4: public, but a bearer token (when sent) must be a valid user token (see app.ts). */
const PUBLIC_OR_USER = { kind: "optionalDevice", scope: "user" } as const;

export const ROUTES: readonly RouteDef[] = [
  { method: "GET", path: "/v1/health", access: PUBLIC, handler: health, summary: "Liveness probe." },
  { method: "GET", path: "/.well-known/jwks.json", access: PUBLIC, handler: jwks, summary: "Public keys for access tokens." },
  { method: "GET", path: "/v1/models", access: PUBLIC, handler: models, summary: "Model catalog (static, cacheable)." },

  // bb-compatible public endpoints (Multiplex fork, Wave F1).
  { method: "POST", path: TELEMETRY_BATCH_PATH, access: PUBLIC, handler: ingestTelemetry, summary: "Anonymous telemetry batch (bb wire format v1) into Analytics Engine." },
  { method: "GET", path: "/marketplace/v2/multiplex-official.json", access: PUBLIC, handler: multiplexMarketplace, summary: "multiplex-official plugin catalog (bb marketplace v2 schema)." },
  { method: "GET", path: "/api/desktop/v1/releases/download/:tag/:file", access: PUBLIC, handler: desktopReleaseFile, summary: "Desktop update feed and release files (bb feed shape); \"no update\" until a release is published." },

  { method: "GET", path: "/v1/auth/desktop/start", access: PUBLIC, handler: desktopStart, summary: "Begin desktop PKCE sign-in; redirects to GitHub." },
  { method: "GET", path: "/v1/auth/github/callback", access: PUBLIC, handler: githubCallback, summary: "GitHub OAuth callback; redirects to the app." },
  { method: "POST", path: "/v1/auth/token", access: PUBLIC, handler: exchangeToken, summary: "Exchange one-time code + PKCE verifier for tokens." },
  { method: "POST", path: "/v1/auth/refresh", access: PUBLIC, handler: refreshToken, summary: "Rotate a refresh token." },
  { method: "POST", path: "/v1/auth/signout", access: { kind: "device", scope: "user" }, handler: signOut, summary: "Revoke this device session." },

  { method: "GET", path: "/v1/me", access: { kind: "device", scope: "user" }, handler: me, summary: "User, orgs and devices." },
  { method: "DELETE", path: "/v1/devices/:id", access: { kind: "device", scope: "user" }, handler: revokeDevice, summary: "Revoke another device session." },
  { method: "GET", path: "/v1/export", access: { kind: "device", scope: "user" }, handler: exportData, summary: "Everything the cloud keeps about the user." },

  { method: "POST", path: "/v1/orgs", access: { kind: "device", scope: "user" }, handler: createOrg, summary: "Create a team organization." },
  { method: "PATCH", path: "/v1/orgs/:id", access: { kind: "device", scope: "user" }, handler: renameOrg, summary: "Rename an organization (owner/admin)." },
  { method: "DELETE", path: "/v1/orgs/:id", access: { kind: "device", scope: "user" }, handler: deleteOrg, summary: "Delete a team organization (owner)." },
  { method: "GET", path: "/v1/orgs/:id/members", access: { kind: "device", scope: "user" }, handler: orgMembers, summary: "Members and roles." },
  { method: "POST", path: "/v1/orgs/:id/invites", access: { kind: "device", scope: "user" }, handler: createInvite, summary: "Create a 7-day single-use invite (owner/admin)." },
  { method: "PATCH", path: "/v1/orgs/:id/members/:userId", access: { kind: "device", scope: "user" }, handler: setMemberRole, summary: "Change a member's role." },
  { method: "DELETE", path: "/v1/orgs/:id/members/:userId", access: { kind: "device", scope: "user" }, handler: removeMember, summary: "Remove a member, or leave (self)." },
  { method: "POST", path: "/v1/invites/:token/accept", access: { kind: "device", scope: "user" }, handler: acceptInvite, summary: "Join an organization with an invite." },
  { method: "GET", path: "/i/:token", access: PUBLIC, handler: invitePage, summary: "Invite landing page (HTML)." },

  { method: "POST", path: "/v1/shares", access: { kind: "device", scope: "user" }, handler: createShare, summary: "Create a share link (loadout or theme)." },
  { method: "GET", path: "/v1/shares/:id", access: PUBLIC, handler: getShare, summary: "Read a share link." },
  { method: "GET", path: "/s/:id", access: PUBLIC, handler: sharePage, summary: "Share landing page (HTML)." },

  { method: "POST", path: "/v1/sync/push", access: { kind: "device", scope: "sync" }, handler: syncPush, summary: "Push revisioned metadata changes." },
  { method: "GET", path: "/v1/sync/pull", access: { kind: "device", scope: "sync" }, handler: syncPull, summary: "Pull changes after a server revision." },
  { method: "GET", path: "/v1/uplink", access: { kind: "device", scope: "sync" }, handler: uplink, summary: "Uplink WebSocket (UserHub)." },

  { method: "GET", path: "/v1/relay/host", access: { kind: "device", scope: "relay" }, handler: relayHost, summary: "Relay host WebSocket (RelayHost)." },
  { method: "GET", path: "/v1/relay/connect", access: { kind: "device", scope: "relay" }, handler: relayConnect, summary: "Relay client WebSocket (RelayHost)." },

  { method: "POST", path: "/v1/cloud/workspaces", access: { kind: "device", scope: "cloud" }, handler: createCloudWorkspace, summary: "Create a cloud workspace (flagged)." },
  { method: "GET", path: "/v1/cloud/workspaces/:id", access: { kind: "device", scope: "cloud" }, handler: getCloudWorkspace, summary: "Read a cloud workspace (flagged)." },
  { method: "GET", path: "/v1/cloud/sessions/:id/connect", access: { kind: "workspace-secret" }, handler: containerConnect, summary: "Container connect-back WebSocket (flagged)." },

  // ---- M4 (protocols.md §6.9). Org routes: members = any role, admins = owner or admin; non-members
  // get 404 ORG_NOT_FOUND; personal orgs refuse team routes with 409 PERSONAL_ORG (in the handlers).

  // team
  { method: "POST", path: "/v1/orgs/:id/presence", access: USER, handler: team.postPresence, summary: "Heartbeat; returns the org's presence (member)." },
  { method: "GET", path: "/v1/orgs/:id/presence", access: USER, handler: team.getPresence, summary: "The org's presence (member)." },
  { method: "POST", path: "/v1/orgs/:id/pokes", access: USER, handler: team.createPoke, summary: "Poke a teammate; 1/min per pair (member)." },
  { method: "POST", path: "/v1/orgs/:id/shared-workspaces", access: USER, handler: team.createSharedWorkspace, summary: "Share a workspace (member)." },
  { method: "GET", path: "/v1/orgs/:id/shared-workspaces", access: USER, handler: team.listSharedWorkspaces, summary: "Shares visible to the caller (member)." },
  { method: "GET", path: "/v1/shared-workspaces/:id", access: USER, handler: team.getSharedWorkspace, summary: "A shared workspace (viewer)." },
  { method: "PATCH", path: "/v1/shared-workspaces/:id", access: USER, handler: team.updateSharedWorkspace, summary: "Update a share's metadata or access (owner)." },
  { method: "DELETE", path: "/v1/shared-workspaces/:id", access: USER, handler: team.deleteSharedWorkspace, summary: "Stop sharing (owner)." },
  { method: "PUT", path: "/v1/shared-workspaces/:id/snapshot", access: USER, handler: team.putSnapshot, summary: "Upload the transcript snapshot, gzip ≤ 5 MiB (owner)." },
  { method: "GET", path: "/v1/shared-workspaces/:id/snapshot", access: USER, handler: team.getSnapshot, summary: "Read the transcript snapshot (viewer)." },
  { method: "POST", path: "/v1/shared-workspaces/:id/activity", access: USER, handler: team.postActivity, summary: "Post activity for watchers (owner)." },
  { method: "PUT", path: "/v1/shared-workspaces/:id/watch", access: USER, handler: team.watchSharedWorkspace, summary: "Watch a shared workspace (viewer)." },
  { method: "DELETE", path: "/v1/shared-workspaces/:id/watch", access: USER, handler: team.unwatchSharedWorkspace, summary: "Stop watching (viewer)." },
  { method: "GET", path: "/v1/shared-workspaces/:id/comments", access: USER, handler: team.listShareComments, summary: "Comments on a share (viewer)." },
  { method: "POST", path: "/v1/shared-workspaces/:id/comments", access: USER, handler: team.createShareComment, summary: "Comment with @mentions (viewer)." },
  { method: "GET", path: "/v1/notifications", access: USER, handler: team.listNotifications, summary: "Team notifications (user)." },
  { method: "POST", path: "/v1/notifications/read", access: USER, handler: team.markNotificationsRead, summary: "Mark team notifications read (user)." },

  // cloud: org admin
  { method: "GET", path: "/v1/orgs/:id/settings", access: USER, handler: orgAdmin.getOrgSettings, summary: "Managed settings and prompts (member)." },
  { method: "PATCH", path: "/v1/orgs/:id/settings", access: USER, handler: orgAdmin.updateOrgSettings, summary: "Update managed settings and prompts (admin)." },
  { method: "GET", path: "/v1/orgs/:id/mcp-servers", access: USER, handler: orgAdmin.listOrgMcpServers, summary: "Org MCP servers (member)." },
  { method: "POST", path: "/v1/orgs/:id/mcp-servers", access: USER, handler: orgAdmin.createOrgMcpServer, summary: "Add an org MCP server (admin)." },
  { method: "PATCH", path: "/v1/orgs/:id/mcp-servers/:sid", access: USER, handler: orgAdmin.updateOrgMcpServer, summary: "Update an org MCP server (admin)." },
  { method: "DELETE", path: "/v1/orgs/:id/mcp-servers/:sid", access: USER, handler: orgAdmin.deleteOrgMcpServer, summary: "Remove an org MCP server (admin)." },
  { method: "GET", path: "/v1/orgs/:id/snippets", access: USER, handler: orgAdmin.listOrgSnippets, summary: "Org snippets (member)." },
  { method: "POST", path: "/v1/orgs/:id/snippets", access: USER, handler: orgAdmin.createOrgSnippet, summary: "Add an org snippet (admin)." },
  { method: "PATCH", path: "/v1/orgs/:id/snippets/:sid", access: USER, handler: orgAdmin.updateOrgSnippet, summary: "Update an org snippet (admin)." },
  { method: "DELETE", path: "/v1/orgs/:id/snippets/:sid", access: USER, handler: orgAdmin.deleteOrgSnippet, summary: "Remove an org snippet (admin)." },
  { method: "GET", path: "/v1/orgs/:id/templates", access: USER, handler: orgAdmin.listOrgTemplates, summary: "Org artifact templates (member)." },
  { method: "POST", path: "/v1/orgs/:id/templates", access: USER, handler: orgAdmin.createOrgTemplate, summary: "Add an artifact template (admin)." },
  { method: "GET", path: "/v1/orgs/:id/templates/:tid", access: USER, handler: orgAdmin.getOrgTemplate, summary: "One template with its HTML (member)." },
  { method: "PATCH", path: "/v1/orgs/:id/templates/:tid", access: USER, handler: orgAdmin.updateOrgTemplate, summary: "Update a template (admin)." },
  { method: "DELETE", path: "/v1/orgs/:id/templates/:tid", access: USER, handler: orgAdmin.deleteOrgTemplate, summary: "Remove a template (admin)." },

  // cloud: published artifacts
  { method: "POST", path: "/v1/artifacts", access: USER, handler: artifacts.createArtifact, summary: "Publish an HTML artifact." },
  { method: "GET", path: "/v1/artifacts", access: USER, handler: artifacts.listArtifacts, summary: "My or my org's published artifacts." },
  { method: "GET", path: "/v1/artifacts/:id", access: USER, handler: artifacts.getArtifact, summary: "A published artifact (viewer)." },
  { method: "PATCH", path: "/v1/artifacts/:id", access: USER, handler: artifacts.updateArtifact, summary: "Rename or change visibility (owner)." },
  { method: "DELETE", path: "/v1/artifacts/:id", access: USER, handler: artifacts.deleteArtifact, summary: "Unpublish (owner)." },
  { method: "POST", path: "/v1/artifacts/:id/versions", access: USER, handler: artifacts.createArtifactVersion, summary: "Publish a new version (owner)." },
  { method: "GET", path: "/v1/artifacts/:id/versions", access: USER, handler: artifacts.listArtifactVersions, summary: "Versions of an artifact (viewer)." },
  { method: "GET", path: "/v1/artifacts/:id/content", access: PUBLIC_OR_USER, handler: artifacts.getArtifactContent, summary: "Artifact HTML (owner / org / anyone for public)." },
  { method: "GET", path: "/v1/artifacts/:id/comments", access: PUBLIC_OR_USER, handler: artifacts.listArtifactComments, summary: "Comments (viewers; public artifacts: anyone)." },
  { method: "POST", path: "/v1/artifacts/:id/comments", access: USER, handler: artifacts.createArtifactComment, summary: "Comment (viewers; public: signed-in users)." },
  { method: "PATCH", path: "/v1/artifacts/:id/comments/:cid", access: USER, handler: artifacts.updateArtifactComment, summary: "Resolve or reopen a comment." },
  { method: "GET", path: "/a/:id", access: PUBLIC, handler: artifacts.artifactPage, summary: "Public artifact page with the sandbox CSP." },
  { method: "GET", path: "/a/:id/v/:version", access: PUBLIC, handler: artifacts.artifactVersionPage, summary: "One version of a public artifact." },

  // shell
  { method: "POST", path: "/v1/feedback", access: PUBLIC_OR_USER, handler: sendFeedback, summary: "Send feedback or a prompt idea (anonymous or signed in)." },

  // cloudws
  { method: "GET", path: "/v1/cloud/workspaces", access: CLOUD, handler: listCloudWorkspaces, summary: "Cloud workspaces of the caller's orgs (flagged)." },
  { method: "POST", path: "/v1/cloud/workspaces/:id/sleep", access: CLOUD, handler: sleepCloudWorkspace, summary: "Sleep a cloud workspace (flagged)." },
  { method: "POST", path: "/v1/cloud/workspaces/:id/wake", access: CLOUD, handler: wakeCloudWorkspace, summary: "Wake a cloud workspace (flagged)." },
  { method: "POST", path: "/v1/cloud/workspaces/:id/archive", access: CLOUD, handler: archiveCloudWorkspace, summary: "Archive a cloud workspace (flagged)." },
  { method: "POST", path: "/v1/cloud/workspaces/:id/messages", access: CLOUD, handler: sendCloudMessage, summary: "Queue or steer a message (flagged)." },
  { method: "GET", path: "/v1/cloud/sessions/:id/items", access: CLOUD, handler: cloudSessionItems, summary: "Chat items of a cloud session (flagged)." },
  { method: "GET", path: "/v1/cloud/workspaces/:id/changes", access: CLOUD, handler: cloudWorkspaceChanges, summary: "A cloud workspace's changes as patches (flagged)." },
];
