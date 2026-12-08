import { defineRpcContract } from "@get-bb/plugin-sdk";
import { z } from "zod";

export const LINEAR_PLUGIN_ID = "mx-linear";
export const ISSUE_MENTION_PROVIDER_ID = "issue";
export const ISSUES_PANEL_PATH = "issues";
export const LINEAR_API_KEY_SETTINGS_URL =
  "https://linear.app/settings/account/security";

export const STATUS_TAG = "status";
export const ISSUES_TAG = "issues";
export const LINKS_TAG = "links";

export function threadTag(threadId: string): string {
  return `thread:${threadId}`;
}

export const issueScopeSchema = z.enum(["assigned", "active", "all"]);
export type IssueScope = z.infer<typeof issueScopeSchema>;

export const linkBackModeSchema = z.enum(["attachment", "comment", "off"]);
export type LinkBackMode = z.infer<typeof linkBackModeSchema>;

export const issueStateSchema = z
  .object({
    name: z.string(),
    type: z.string(),
    color: z.string().nullable(),
  })
  .strict();
export type IssueState = z.infer<typeof issueStateSchema>;

export const issueSummarySchema = z
  .object({
    id: z.string().min(1),
    identifier: z.string().min(1),
    title: z.string(),
    url: z.string(),
    branchName: z.string().nullable(),
    priority: z.number().nullable(),
    priorityLabel: z.string().nullable(),
    updatedAt: z.string(),
    state: issueStateSchema.nullable(),
    team: z.object({ key: z.string(), name: z.string() }).strict().nullable(),
    assignee: z.string().nullable(),
    labels: z.array(z.string()),
    project: z.string().nullable(),
  })
  .strict();
export type IssueSummary = z.infer<typeof issueSummarySchema>;

export const issueCommentSchema = z
  .object({
    author: z.string().nullable(),
    body: z.string(),
    createdAt: z.string(),
  })
  .strict();
export type IssueComment = z.infer<typeof issueCommentSchema>;

export const issueDetailSchema = issueSummarySchema
  .extend({
    description: z.string().nullable(),
    comments: z.array(issueCommentSchema),
  })
  .strict();
export type IssueDetail = z.infer<typeof issueDetailSchema>;

export const issueRefSchema = z
  .object({
    id: z.string().min(1),
    identifier: z.string().min(1),
    title: z.string(),
    url: z.string(),
  })
  .strict();
export type IssueRef = z.infer<typeof issueRefSchema>;

export const threadLinkSchema = z
  .object({
    threadId: z.string().min(1),
    issue: issueRefSchema,
    linkedAt: z.string(),
    branchPosted: z.string().nullable(),
    pullRequestPosted: z.string().nullable(),
  })
  .strict();
export type ThreadLink = z.infer<typeof threadLinkSchema>;

export const connectionStatusSchema = z
  .object({
    state: z.enum(["disconnected", "connected", "error"]),
    viewer: z
      .object({ name: z.string(), email: z.string().nullable() })
      .strict()
      .nullable(),
    organization: z
      .object({ name: z.string(), urlKey: z.string() })
      .strict()
      .nullable(),
    error: z.string().nullable(),
    linkBack: linkBackModeSchema,
  })
  .strict();
export type ConnectionStatus = z.infer<typeof connectionStatusSchema>;

const threadIdSchema = z.string().min(1);
const issueIdSchema = z.string().trim().min(1).max(200);

export const linkBackResultSchema = z
  .object({
    branch: z.enum(["posted", "already", "none", "off"]),
    pullRequest: z.enum(["posted", "already", "none", "off"]),
  })
  .strict();
export type LinkBackResult = z.infer<typeof linkBackResultSchema>;

export const linearRpcContract = defineRpcContract({
  status: {
    experimental_description:
      "Whether a Linear API key is stored and who it belongs to.",
    input: z.null(),
    output: connectionStatusSchema,
    tags: () => [STATUS_TAG],
  },
  connect: {
    experimental_description:
      "Check a personal Linear API key against Linear and store it in the plugin's secret storage.",
    input: z.object({ apiKey: z.string().trim().min(1).max(512) }).strict(),
    output: connectionStatusSchema,
  },
  test: {
    experimental_description:
      "Check the stored Linear API key again and report the connection.",
    input: z.null(),
    output: connectionStatusSchema,
  },
  disconnect: {
    experimental_description: "Remove the stored Linear API key.",
    input: z.null(),
    output: connectionStatusSchema,
  },
  issues: {
    experimental_description:
      "Linear issues: assigned to you and open, in progress, or anything matching a search.",
    input: z
      .object({
        scope: issueScopeSchema,
        query: z.string().max(200).optional(),
        first: z.number().int().min(1).max(100).optional(),
      })
      .strict(),
    output: z.object({ issues: z.array(issueSummarySchema) }).strict(),
    tags: () => [ISSUES_TAG],
  },
  issue: {
    experimental_description:
      "One Linear issue by id or identifier, with its description, comments, a ready-made prompt and a markdown summary.",
    input: z.object({ id: issueIdSchema }).strict(),
    output: z
      .object({
        issue: issueDetailSchema,
        markdown: z.string(),
        prompt: z.string(),
        workspaceTitle: z.string(),
      })
      .strict(),
    tags: () => [ISSUES_TAG],
  },
  startWorkspace: {
    experimental_description:
      "Start a workspace and chat for a Linear issue: the thread is titled from the issue identifier so its branch is too, and the issue is linked to it.",
    input: z
      .object({
        issueId: issueIdSchema,
        projectId: z.string().min(1),
        prompt: z.string().max(100_000).optional(),
      })
      .strict(),
    output: z.object({ threadId: z.string().min(1) }).strict(),
  },
  threadIssue: {
    experimental_description: "The Linear issue linked to a thread, if any.",
    input: z.object({ threadId: threadIdSchema }).strict(),
    output: z.object({ link: threadLinkSchema.nullable() }).strict(),
    tags: (input) => [threadTag(input.threadId)],
  },
  links: {
    experimental_description:
      "Every thread linked to a Linear issue, keyed by issue id.",
    input: z.null(),
    output: z
      .object({ links: z.record(z.string(), z.array(z.string())) })
      .strict(),
    tags: () => [LINKS_TAG],
  },
  linkThread: {
    experimental_description: "Link a Linear issue to an existing thread.",
    input: z
      .object({ threadId: threadIdSchema, issueId: issueIdSchema })
      .strict(),
    output: z.object({ link: threadLinkSchema }).strict(),
  },
  unlinkThread: {
    experimental_description: "Remove a thread's Linear issue link.",
    input: z.object({ threadId: threadIdSchema }).strict(),
    output: z.object({ ok: z.literal(true) }).strict(),
  },
  linkBack: {
    experimental_description:
      "Post the thread's branch and pull request to its linked Linear issue, once each.",
    input: z.object({ threadId: threadIdSchema }).strict(),
    output: linkBackResultSchema,
  },
});
