import { randomUUID } from "node:crypto";
import { promises as fs } from "node:fs";
import path from "node:path";
import {
  cliCommand,
  defineCli,
  PluginCliError,
  type BbPluginApi,
  type PluginMentionItem,
} from "@get-bb/plugin-sdk";
import { z } from "zod";
import {
  ISSUE_MENTION_PROVIDER_ID,
  ISSUES_TAG,
  LINKS_TAG,
  STATUS_TAG,
  issueScopeSchema,
  linearRpcContract,
  linkBackModeSchema,
  threadLinkSchema,
  threadTag,
  type ConnectionStatus,
  type IssueDetail,
  type IssueScope,
  type IssueSummary,
  type LinkBackMode,
  type LinkBackResult,
  type ThreadLink,
} from "./contract.js";
import {
  branchComment,
  issueFacts,
  issueMarkdown,
  issuePrompt,
  issueRef,
  pullRequestComment,
  pullRequestTitle,
  workspaceTitle,
} from "./issue-text.js";
import {
  createLinearClient,
  isLinearAuthError,
  LinearApiError,
  type LinearClient,
  type LinearViewer,
} from "./linear-api.js";

const GITHUB_PR_STATUS_PLUGIN_ID = "bb--github-pr-status";
const LINK_PREFIX = "thread:";
const METADATA_KEY = "linearIssue";
const VIEWER_TTL_MS = 10 * 60_000;
const MENTION_TTL_MS = 20_000;
const MENTION_LIMIT = 8;
const LIST_LIMIT = 50;
export const API_KEY_FILE = "linear-api-key";
const NOT_CONNECTED =
  "Linear is not connected. Paste a personal API key on the Linear plugin's settings page.";

const pullRequestRowsSchema = z.record(
  z.string(),
  z.union([
    z.object({
      outcome: z.literal("available"),
      pullRequest: z.object({
        url: z.string().min(1),
        number: z.number().optional(),
        title: z.string().optional(),
      }),
    }),
    z.object({ outcome: z.enum(["absent", "unavailable"]) }),
  ]),
);

interface ViewerCache {
  key: string;
  checkedAt: number;
  viewer: LinearViewer | null;
  error: string | null;
}

interface PullRequestFacts {
  url: string;
  number: number | null;
  title: string | null;
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function linkKey(threadId: string): string {
  return `${LINK_PREFIX}${threadId}`;
}

function parseLinkBackMode(value: unknown): LinkBackMode {
  const parsed = linkBackModeSchema.safeParse(value);
  return parsed.success ? parsed.data : "attachment";
}

export default function plugin(bb: BbPluginApi): void {
  const settings = bb.settings.define({
    linkBack: {
      type: "select",
      label: "Link work back to the issue",
      description:
        "What Multiplex adds to a linked Linear issue once its workspace has a pull request (and, for comments, a branch).",
      options: ["attachment", "comment", "off"],
      experimental_optionLabels: {
        attachment: "Attach the pull request",
        comment: "Comment with the branch and pull request",
        off: "Nothing",
      },
      default: "attachment",
    },
    defaultProject: {
      type: "project",
      label: "Default project",
      description:
        "Where workspaces started from an issue go when no project is chosen.",
    },
  });

  let viewerCache: ViewerCache | null = null;
  const mentionCache = new Map<
    string,
    { at: number; items: PluginMentionItem[] }
  >();
  const linkBackRuns = new Map<string, Promise<LinkBackResult>>();

  function keyPath(): string {
    return path.join(bb.storage.experimental_directory(), API_KEY_FILE);
  }

  let keyRead: Promise<string | null> | null = null;

  async function readKeyFile(): Promise<string | null> {
    try {
      const key = (await fs.readFile(keyPath(), "utf8")).trim();
      return key.length > 0 ? key : null;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") return null;
      throw error;
    }
  }

  async function storedKey(): Promise<string | null> {
    keyRead ??= readKeyFile().catch((error: unknown) => {
      keyRead = null;
      throw error;
    });
    return keyRead;
  }

  async function writeKey(key: string | null): Promise<void> {
    const destination = keyPath();
    if (key === null) {
      await fs.rm(destination, { force: true });
    } else {
      const temporary = `${destination}.${randomUUID()}.tmp`;
      try {
        await fs.writeFile(temporary, key, { encoding: "utf8", mode: 0o600 });
        await fs.rename(temporary, destination);
      } finally {
        await fs.rm(temporary, { force: true });
      }
      await fs.chmod(destination, 0o600);
    }
    keyRead = Promise.resolve(key);
    viewerCache = null;
    mentionCache.clear();
    invalidate([STATUS_TAG, ISSUES_TAG]);
  }

  async function linkBackMode(): Promise<LinkBackMode> {
    return parseLinkBackMode((await settings.get()).linkBack);
  }

  async function requireClient(): Promise<LinearClient> {
    const key = await storedKey();
    if (key === null) throw new Error(NOT_CONNECTED);
    return createLinearClient({ apiKey: key });
  }

  async function optionalClient(): Promise<LinearClient | null> {
    const key = await storedKey();
    return key === null ? null : createLinearClient({ apiKey: key });
  }

  function invalidate(tags: string[]): void {
    bb.rpc.experimental_invalidate(tags);
  }

  settings.onChange((next, prev) => {
    if (next.linkBack !== prev.linkBack) invalidate([STATUS_TAG]);
  });

  async function checkKey(key: string): Promise<ViewerCache> {
    try {
      const viewer = await createLinearClient({ apiKey: key }).viewer();
      return { key, checkedAt: Date.now(), viewer, error: null };
    } catch (error) {
      return {
        key,
        checkedAt: Date.now(),
        viewer: null,
        error: errorMessage(error),
      };
    }
  }

  function statusFrom(
    cache: ViewerCache | null,
    linkBack: LinkBackMode,
  ): ConnectionStatus {
    if (cache === null) {
      return {
        state: "disconnected",
        viewer: null,
        organization: null,
        error: null,
        linkBack,
      };
    }
    if (cache.viewer === null) {
      return {
        state: "error",
        viewer: null,
        organization: null,
        error: cache.error,
        linkBack,
      };
    }
    return {
      state: "connected",
      viewer: { name: cache.viewer.name, email: cache.viewer.email },
      organization: cache.viewer.organization,
      error: null,
      linkBack,
    };
  }

  async function status(force: boolean): Promise<ConnectionStatus> {
    const key = await storedKey();
    const linkBack = await linkBackMode();
    if (key === null) return statusFrom(null, linkBack);
    const fresh =
      viewerCache !== null &&
      viewerCache.key === key &&
      Date.now() - viewerCache.checkedAt < VIEWER_TTL_MS;
    if (force || !fresh) viewerCache = await checkKey(key);
    return statusFrom(viewerCache, linkBack);
  }

  async function listIssues(args: {
    scope: IssueScope;
    query: string;
    first: number;
    signal?: AbortSignal;
  }): Promise<IssueSummary[]> {
    const client = await requireClient();
    return await client.issues(
      { scope: args.scope, query: args.query, first: args.first },
      args.signal,
    );
  }

  async function readIssue(id: string): Promise<IssueDetail> {
    return await (await requireClient()).issue(id);
  }

  async function getLink(threadId: string): Promise<ThreadLink | null> {
    const raw = await bb.storage.kv.get<unknown>(linkKey(threadId));
    if (raw === undefined) return null;
    const parsed = threadLinkSchema.safeParse(raw);
    return parsed.success ? parsed.data : null;
  }

  async function saveLink(link: ThreadLink): Promise<void> {
    await bb.storage.kv.set(linkKey(link.threadId), link);
    invalidate([threadTag(link.threadId), LINKS_TAG]);
  }

  async function removeLink(threadId: string): Promise<void> {
    await bb.storage.kv.delete(linkKey(threadId));
    invalidate([threadTag(threadId), LINKS_TAG]);
  }

  async function listLinks(): Promise<ThreadLink[]> {
    const keys = await bb.storage.kv.list(LINK_PREFIX);
    const links: ThreadLink[] = [];
    for (const key of keys) {
      const link = await getLink(key.slice(LINK_PREFIX.length));
      if (link !== null) links.push(link);
    }
    return links;
  }

  async function setThreadMetadata(
    threadId: string,
    issue: ThreadLink["issue"] | null,
  ): Promise<void> {
    try {
      await bb.sdk.threads.updatePluginMetadata(
        issue === null
          ? { threadId, remove: [METADATA_KEY] }
          : { threadId, set: { [METADATA_KEY]: issue } },
      );
    } catch (error) {
      bb.log.warn(
        `could not update thread ${threadId} metadata: ${errorMessage(error)}`,
      );
    }
  }

  async function linkThread(
    threadId: string,
    issue: IssueSummary,
  ): Promise<ThreadLink> {
    const previous = await getLink(threadId);
    const ref = issueRef(issue);
    const link: ThreadLink =
      previous !== null && previous.issue.id === ref.id
        ? { ...previous, issue: ref }
        : {
            threadId,
            issue: ref,
            linkedAt: new Date().toISOString(),
            branchPosted: null,
            pullRequestPosted: null,
          };
    await saveLink(link);
    await setThreadMetadata(threadId, ref);
    return link;
  }

  async function resolveProjectId(
    projectId: string | undefined,
  ): Promise<string> {
    if (projectId !== undefined && projectId.length > 0) return projectId;
    const { defaultProject } = await settings.get();
    if (typeof defaultProject === "string" && defaultProject.length > 0) {
      return defaultProject;
    }
    throw new Error(
      "Choose a project for the workspace, or set the Linear plugin's default project.",
    );
  }

  async function startWorkspace(args: {
    issueId: string;
    projectId?: string;
    prompt?: string;
  }): Promise<{ threadId: string; issue: IssueDetail }> {
    const projectId = await resolveProjectId(args.projectId);
    const issue = await readIssue(args.issueId);
    const prompt =
      args.prompt !== undefined && args.prompt.trim().length > 0
        ? args.prompt
        : issuePrompt(issue);
    const ref = issueRef(issue);
    const thread = await bb.sdk.threads.spawn({
      projectId,
      environment: { type: "project-default" },
      title: workspaceTitle(issue),
      prompt,
      pluginMetadata: { [METADATA_KEY]: ref },
    });
    await saveLink({
      threadId: thread.id,
      issue: ref,
      linkedAt: new Date().toISOString(),
      branchPosted: null,
      pullRequestPosted: null,
    });
    bb.log.info(`started thread ${thread.id} for ${issue.identifier}`);
    return { threadId: thread.id, issue };
  }

  async function pullRequestFor(
    environmentId: string,
  ): Promise<PullRequestFacts | null> {
    try {
      const rows = await bb.sdk.plugins.callRpc({
        pluginId: GITHUB_PR_STATUS_PLUGIN_ID,
        method: "pullRequests",
        input: { keys: [environmentId] },
        outputSchema: pullRequestRowsSchema,
      });
      const row = rows[environmentId];
      if (row?.outcome !== "available") return null;
      return {
        url: row.pullRequest.url,
        number: row.pullRequest.number ?? null,
        title: row.pullRequest.title ?? null,
      };
    } catch {
      return null;
    }
  }

  async function branchOf(environmentId: string): Promise<string | null> {
    try {
      const environment = await bb.sdk.environments.get({ environmentId });
      return environment.branchName ?? null;
    } catch {
      return null;
    }
  }

  async function runLinkBack(threadId: string): Promise<LinkBackResult> {
    const link = await getLink(threadId);
    if (link === null) return { branch: "none", pullRequest: "none" };
    const mode = await linkBackMode();
    if (mode === "off") return { branch: "off", pullRequest: "off" };
    const client = await requireClient();
    const thread = await bb.sdk.threads.get({ threadId });
    const environmentId = thread.environmentId ?? null;
    const branch =
      environmentId === null ? null : await branchOf(environmentId);
    const next: ThreadLink = { ...link };
    let branchResult: LinkBackResult["branch"] = "off";
    if (mode === "comment") {
      if (branch === null) branchResult = "none";
      else if (link.branchPosted === branch) branchResult = "already";
      else {
        await client.comment(link.issue.id, branchComment(branch));
        next.branchPosted = branch;
        branchResult = "posted";
      }
    }
    let pullRequestResult: LinkBackResult["pullRequest"] = "none";
    const pullRequest =
      environmentId === null ? null : await pullRequestFor(environmentId);
    if (pullRequest !== null) {
      if (link.pullRequestPosted === pullRequest.url) {
        pullRequestResult = "already";
      } else {
        if (mode === "attachment") {
          await client.attachUrl(
            link.issue.id,
            pullRequest.url,
            pullRequestTitle(pullRequest.number, pullRequest.title),
          );
        } else {
          await client.comment(
            link.issue.id,
            pullRequestComment(pullRequest.url),
          );
        }
        next.pullRequestPosted = pullRequest.url;
        pullRequestResult = "posted";
      }
    }
    if (branchResult === "posted" || pullRequestResult === "posted") {
      await saveLink(next);
    }
    return { branch: branchResult, pullRequest: pullRequestResult };
  }

  function linkBack(threadId: string): Promise<LinkBackResult> {
    const running = linkBackRuns.get(threadId);
    if (running !== undefined) return running;
    const run = runLinkBack(threadId).finally(() => {
      linkBackRuns.delete(threadId);
    });
    linkBackRuns.set(threadId, run);
    return run;
  }

  bb.events.on("thread.idle", async ({ thread }) => {
    if ((await getLink(thread.id)) === null) return;
    if ((await storedKey()) === null) return;
    try {
      await linkBack(thread.id);
    } catch (error) {
      bb.log.warn(
        `could not link thread ${thread.id} back to Linear: ${errorMessage(error)}`,
      );
    }
  });

  bb.events.on("thread.deleted", async ({ thread }) => {
    if ((await getLink(thread.id)) !== null) await removeLink(thread.id);
  });

  bb.rpc.register(linearRpcContract, {
    status: () => status(false),
    test: () => status(true),
    async connect({ apiKey }) {
      if (/\s/u.test(apiKey)) {
        throw new Error("A Linear API key has no spaces. Paste the key alone.");
      }
      const checked = await checkKey(apiKey);
      if (checked.viewer === null) {
        throw new Error(checked.error ?? "Linear did not accept the key.");
      }
      await writeKey(apiKey);
      viewerCache = checked;
      return statusFrom(checked, await linkBackMode());
    },
    async disconnect() {
      await writeKey(null);
      return statusFrom(null, await linkBackMode());
    },
    async issues({ scope, query, first }, context) {
      return {
        issues: await listIssues({
          scope,
          query: query ?? "",
          first: first ?? LIST_LIMIT,
          signal: context.experimental_signal,
        }),
      };
    },
    async issue({ id }) {
      const issue = await readIssue(id);
      return {
        issue,
        markdown: issueMarkdown(issue),
        prompt: issuePrompt(issue),
        workspaceTitle: workspaceTitle(issue),
      };
    },
    async startWorkspace({ issueId, projectId, prompt }) {
      const { threadId } = await startWorkspace({
        issueId,
        projectId,
        ...(prompt === undefined ? {} : { prompt }),
      });
      return { threadId };
    },
    async threadIssue({ threadId }) {
      return { link: await getLink(threadId) };
    },
    async links() {
      const byIssue: Record<string, string[]> = {};
      for (const link of await listLinks()) {
        (byIssue[link.issue.id] ??= []).push(link.threadId);
      }
      return { links: byIssue };
    },
    async linkThread({ threadId, issueId }) {
      const issue = await readIssue(issueId);
      return { link: await linkThread(threadId, issue) };
    },
    async unlinkThread({ threadId }) {
      await removeLink(threadId);
      await setThreadMetadata(threadId, null);
      return { ok: true as const };
    },
    linkBack: ({ threadId }) => linkBack(threadId),
  });

  bb.ui.registerMentionProvider({
    id: ISSUE_MENTION_PROVIDER_ID,
    label: "Linear issues",
    triggers: ["#", "@"],
    async search({ trigger, query, experimental_signal }) {
      const text = query.trim();
      if (trigger === "@" && text.length < 2) return [];
      const client = await optionalClient();
      if (client === null) return [];
      const cacheKey = text.toLowerCase();
      const cached = mentionCache.get(cacheKey);
      if (cached !== undefined && Date.now() - cached.at < MENTION_TTL_MS) {
        return cached.items;
      }
      let issues: IssueSummary[];
      try {
        issues = await client.issues(
          {
            scope: text.length === 0 ? "assigned" : "all",
            query: text,
            first: MENTION_LIMIT,
          },
          experimental_signal,
        );
      } catch (error) {
        if (error instanceof LinearApiError) return [];
        throw error;
      }
      const items = issues.map((issue): PluginMentionItem => ({
        id: issue.identifier,
        title: `${issue.identifier} ${issue.title}`,
        subtitle:
          [issue.state?.name, issue.team?.name]
            .filter(
              (part): part is string =>
                typeof part === "string" && part.length > 0,
            )
            .join(" · ") || "Linear",
      }));
      mentionCache.set(cacheKey, { at: Date.now(), items });
      return items;
    },
    async resolve(itemId) {
      return { context: issueMarkdown(await readIssue(itemId)) };
    },
  });

  function cliFailure(error: unknown): never {
    if (isLinearAuthError(error)) {
      throw new PluginCliError(errorMessage(error), {
        code: "linear_auth",
        hint: "Connect again from the Linear plugin's settings page.",
      });
    }
    throw new PluginCliError(errorMessage(error), { code: "linear_failed" });
  }

  function issueLine(issue: IssueSummary): string {
    const facts = issueFacts(issue);
    return `${issue.identifier}\t${issue.title}${facts.length > 0 ? `\t(${facts})` : ""}`;
  }

  bb.cli.register(
    defineCli({
      name: "linear",
      summary: "Read Linear issues and start workspaces from them",
      description:
        "Uses the personal API key stored on the Linear plugin's settings page.",
      commands: {
        status: cliCommand({
          summary: "Show whether Linear is connected and as whom",
          options: {
            json: { type: "boolean", description: "Emit the status as JSON" },
          },
          async run(input) {
            const current = await status(true);
            if (input.options.json) {
              return { exitCode: 0, stdout: JSON.stringify(current) };
            }
            if (current.state === "disconnected") {
              return { exitCode: 0, stdout: NOT_CONNECTED };
            }
            if (current.state === "error") {
              return { exitCode: 1, stderr: current.error ?? "Unknown error" };
            }
            const org = current.organization?.name;
            return {
              exitCode: 0,
              stdout: `Connected as ${current.viewer?.name ?? "unknown"}${org ? ` (${org})` : ""}.`,
            };
          },
        }),
        issues: cliCommand({
          summary: "List your open Linear issues, or search them",
          options: {
            scope: {
              type: "enum",
              values: issueScopeSchema.options,
              default: "assigned",
              description:
                "assigned: open and assigned to you; active: in progress and assigned to you; all: any issue",
            },
            query: {
              type: "string",
              description:
                "Text to find in titles and descriptions, or an identifier such as ENG-123",
            },
            limit: {
              type: "integer",
              min: 1,
              max: 100,
              default: 25,
              description: "Most issues to list (1-100)",
            },
            json: { type: "boolean", description: "Emit the issues as JSON" },
          },
          async run(input) {
            let issues: IssueSummary[];
            try {
              issues = await listIssues({
                scope: issueScopeSchema.parse(input.options.scope),
                query: input.options.query ?? "",
                first: input.options.limit,
              });
            } catch (error) {
              cliFailure(error);
            }
            if (input.options.json) {
              return { exitCode: 0, stdout: JSON.stringify({ issues }) };
            }
            return {
              exitCode: 0,
              stdout:
                issues.length === 0
                  ? "No issues found."
                  : issues.map(issueLine).join("\n"),
            };
          },
        }),
        issue: cliCommand({
          summary: "Print one issue as markdown",
          positionals: [
            {
              name: "id",
              description: "Issue identifier such as ENG-123",
              required: true,
            },
          ],
          options: {
            json: { type: "boolean", description: "Emit the issue as JSON" },
          },
          async run(input) {
            let issue: IssueDetail;
            try {
              issue = await readIssue(input.positionals.id);
            } catch (error) {
              cliFailure(error);
            }
            return {
              exitCode: 0,
              stdout: input.options.json
                ? JSON.stringify({ issue })
                : issueMarkdown(issue),
            };
          },
        }),
        start: cliCommand({
          summary:
            "Start a workspace for an issue; its branch is named from the identifier",
          positionals: [
            {
              name: "id",
              description: "Issue identifier such as ENG-123",
              required: true,
            },
          ],
          options: {
            project: {
              type: "string",
              description:
                "Project id for the workspace; defaults to the plugin's default project",
            },
            json: {
              type: "boolean",
              description: "Emit the new thread id as JSON",
            },
          },
          async run(input) {
            let started: { threadId: string; issue: IssueDetail };
            try {
              started = await startWorkspace({
                issueId: input.positionals.id,
                ...(input.options.project === undefined
                  ? {}
                  : { projectId: input.options.project }),
              });
            } catch (error) {
              cliFailure(error);
            }
            return {
              exitCode: 0,
              stdout: input.options.json
                ? JSON.stringify({ threadId: started.threadId })
                : `Started thread ${started.threadId} for ${started.issue.identifier}.`,
            };
          },
        }),
      },
    }),
  );
}
