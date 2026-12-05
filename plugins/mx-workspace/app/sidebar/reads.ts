import { defineRpcContract } from "@get-bb/plugin-sdk";
import { experimental_useRpcKeyedQuery } from "@get-bb/plugin-sdk/app";
import { z } from "zod";

const GIT_PLUGIN_ID = "bb--git";
const PULL_REQUEST_PLUGIN_ID = "bb--github-pr-status";
const MAX_KEYS = 200;

const keysInput = z.object({ keys: z.array(z.string().min(1)) });

const changeTotalsSchema = z.looseObject({
  insertions: z.number(),
  deletions: z.number(),
});

const fileStatusSchema = z.looseObject({
  path: z.string(),
  status: z.string(),
  insertions: z.number().nullable(),
  deletions: z.number().nullable(),
});

const changeListSchema = z.looseObject({
  files: z.array(fileStatusSchema),
});

const gitStatusRowSchema = z.looseObject({
  outcome: z.string(),
  workspace: z
    .looseObject({
      allChanges: changeTotalsSchema,
      branch: z.looseObject({ currentBranch: z.string().nullable() }),
      workingTree: changeListSchema.optional(),
      mergeBase: changeListSchema
        .extend({ mergeBaseBranch: z.string().optional() })
        .nullable()
        .optional(),
    })
    .optional(),
});

const gitReadContract = defineRpcContract({
  status: {
    input: keysInput,
    output: z.record(z.string(), gitStatusRowSchema),
  },
});

const pullRequestRowSchema = z.looseObject({
  outcome: z.string(),
  pullRequest: z
    .looseObject({
      number: z.number(),
      title: z.string(),
      state: z.string(),
      url: z.string(),
      attention: z.string(),
    })
    .optional(),
});

const pullRequestReadContract = defineRpcContract({
  pullRequests: {
    input: keysInput,
    output: z.record(z.string(), pullRequestRowSchema),
  },
});

export interface ChangedFile {
  path: string;
  status: string;
  insertions: number | null;
  deletions: number | null;
}

export interface WorkspaceChanges {
  insertions: number;
  deletions: number;
  branch: string | null;
  mergeBaseBranch: string | null;
  files: readonly ChangedFile[];
}

export function mergeChangedFiles(
  committed: readonly ChangedFile[],
  uncommitted: readonly ChangedFile[],
): ChangedFile[] {
  const byPath = new Map<string, ChangedFile>();
  for (const file of committed) byPath.set(file.path, file);
  for (const file of uncommitted) {
    const earlier = byPath.get(file.path);
    byPath.set(
      file.path,
      earlier === undefined
        ? file
        : {
            path: file.path,
            status: file.status,
            insertions: sumCounts(earlier.insertions, file.insertions),
            deletions: sumCounts(earlier.deletions, file.deletions),
          },
    );
  }
  return [...byPath.values()].sort((left, right) =>
    left.path.localeCompare(right.path),
  );
}

function sumCounts(left: number | null, right: number | null): number | null {
  if (left === null && right === null) return null;
  return (left ?? 0) + (right ?? 0);
}

export type PullRequestState = "open" | "draft" | "merged" | "closed";

export interface WorkspacePullRequest {
  number: number;
  title: string;
  url: string;
  state: PullRequestState;
  needsAttention: boolean;
}

function toPullRequestState(state: string): PullRequestState {
  const normalized = state.toLowerCase();
  if (normalized === "merged") return "merged";
  if (normalized === "closed") return "closed";
  if (normalized === "draft") return "draft";
  return "open";
}

const ATTENTION_STATES = new Set([
  "checks_failed",
  "changes_requested",
  "conflicts",
]);

export function useWorkspaceChanges(
  environmentIds: readonly string[],
): ReadonlyMap<string, WorkspaceChanges> {
  const keys = environmentIds.slice(0, MAX_KEYS);
  const query = experimental_useRpcKeyedQuery({
    pluginId: GIT_PLUGIN_ID,
    contract: gitReadContract,
    method: "status",
    keys,
    enabled: keys.length > 0,
  });
  const rows = new Map<string, WorkspaceChanges>();
  for (const [environmentId, row] of Object.entries(query.data ?? {})) {
    if (row.outcome !== "available" || row.workspace === undefined) continue;
    const mergeBase = row.workspace.mergeBase ?? null;
    rows.set(environmentId, {
      insertions: row.workspace.allChanges.insertions,
      deletions: row.workspace.allChanges.deletions,
      branch: row.workspace.branch.currentBranch,
      mergeBaseBranch: mergeBase?.mergeBaseBranch ?? null,
      files: mergeChangedFiles(
        mergeBase?.files ?? [],
        row.workspace.workingTree?.files ?? [],
      ),
    });
  }
  return rows;
}

export function useWorkspacePullRequests(
  environmentIds: readonly string[],
): ReadonlyMap<string, WorkspacePullRequest> {
  const keys = environmentIds.slice(0, MAX_KEYS);
  const query = experimental_useRpcKeyedQuery({
    pluginId: PULL_REQUEST_PLUGIN_ID,
    contract: pullRequestReadContract,
    method: "pullRequests",
    keys,
    enabled: keys.length > 0,
  });
  const rows = new Map<string, WorkspacePullRequest>();
  for (const [environmentId, row] of Object.entries(query.data ?? {})) {
    if (row.outcome !== "available" || row.pullRequest === undefined) continue;
    const pullRequest = row.pullRequest;
    rows.set(environmentId, {
      number: pullRequest.number,
      title: pullRequest.title,
      url: pullRequest.url,
      state: toPullRequestState(pullRequest.state),
      needsAttention: ATTENTION_STATES.has(pullRequest.attention),
    });
  }
  return rows;
}
