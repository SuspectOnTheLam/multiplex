import {
  hostPullRequestCheckDetailsSchema,
  type HostPullRequestCheckDetails,
  type PullRequestCheckDetail,
  type PullRequestDeployment,
} from "../contract.js";
import {
  asObject,
  getNullableDateTime,
  getNullableUrl,
  getString,
  normalizeCheckConclusion,
  normalizeCheckName,
  normalizeCheckStatus,
} from "./git-host.js";

export const CHECK_DETAILS_PAGE = 100;
export const DEPLOYMENTS_PAGE = 20;

type JsonObject = Record<string, unknown>;

export function pullRequestNumberFromUrl(url: string): number | null {
  const match = /\/pull\/([1-9][0-9]*)\/?$/u.exec(new URL(url).pathname);
  return match === null ? null : Number(match[1]);
}

export function buildCheckDetailsQuery(url: string): string | null {
  const number = pullRequestNumberFromUrl(url);
  if (number === null) return null;
  return `query { pullRequest: resource(url: ${JSON.stringify(url)}) { ... on PullRequest {
    headRefOid
    commits(last: 1) { nodes { commit { oid
      statusCheckRollup { contexts(first: ${CHECK_DETAILS_PAGE}) {
        nodes {
          __typename
          ... on CheckRun { name status conclusion detailsUrl startedAt completedAt
            isRequired(pullRequestNumber: ${number})
            checkSuite { workflowRun { workflow { name } } } }
          ... on StatusContext { context state targetUrl createdAt
            isRequired(pullRequestNumber: ${number}) }
        }
        pageInfo { hasNextPage }
      } }
      deployments(last: ${DEPLOYMENTS_PAGE}) { nodes { environment state createdAt updatedAt
        latestStatus { state environmentUrl logUrl createdAt } } }
    } } }
  } } }`;
}

function nodesOf(value: unknown): JsonObject[] {
  const nodes = asObject(value)?.nodes;
  return Array.isArray(nodes)
    ? nodes.flatMap((node) => {
        const object = asObject(node);
        return object === null ? [] : [object];
      })
    : [];
}

function durationMs(
  startedAt: string | null,
  completedAt: string | null,
): number | null {
  if (startedAt === null || completedAt === null) return null;
  const duration = Date.parse(completedAt) - Date.parse(startedAt);
  return Number.isFinite(duration) && duration >= 0 ? duration : null;
}

function decodeCheck(node: JsonObject): PullRequestCheckDetail {
  const isStatusContext = node.__typename === "StatusContext";
  const startedAt =
    getNullableDateTime(node, "startedAt") ??
    getNullableDateTime(node, "createdAt");
  const status = normalizeCheckStatus(node.status ?? node.state);
  const completedAt = isStatusContext
    ? status === "completed"
      ? startedAt
      : null
    : getNullableDateTime(node, "completedAt");
  const workflow = asObject(
    asObject(asObject(node.checkSuite)?.workflowRun)?.workflow,
  );
  return {
    name: normalizeCheckName(node),
    kind: isStatusContext ? "status_context" : "check_run",
    workflowName: workflow === null ? null : getString(workflow, "name"),
    status,
    conclusion:
      normalizeCheckConclusion(node.conclusion) ??
      normalizeCheckConclusion(node.state),
    required: node.isRequired === true,
    url:
      getNullableUrl(node, "detailsUrl") ?? getNullableUrl(node, "targetUrl"),
    startedAt,
    completedAt,
    durationMs: isStatusContext ? null : durationMs(startedAt, completedAt),
  };
}

function normalizeDeploymentState(
  value: unknown,
): PullRequestDeployment["state"] {
  switch (typeof value === "string" ? value.toUpperCase() : null) {
    case "SUCCESS":
    case "ACTIVE":
      return "success";
    case "FAILURE":
      return "failure";
    case "ERROR":
      return "error";
    case "INACTIVE":
    case "DESTROYED":
    case "ABANDONED":
      return "inactive";
    case "PENDING":
    case "WAITING":
      return "pending";
    case "QUEUED":
      return "queued";
    case "IN_PROGRESS":
      return "in_progress";
    default:
      return "unknown";
  }
}

function decodeDeployment(node: JsonObject): PullRequestDeployment | null {
  const environment = getString(node, "environment");
  const createdAt = getNullableDateTime(node, "createdAt");
  if (environment === null || environment.length === 0 || createdAt === null)
    return null;
  const latest = asObject(node.latestStatus);
  return {
    environment,
    state: normalizeDeploymentState(latest?.state ?? node.state),
    url: latest === null ? null : getNullableUrl(latest, "environmentUrl"),
    logUrl: latest === null ? null : getNullableUrl(latest, "logUrl"),
    createdAt,
    updatedAt:
      (latest === null ? null : getNullableDateTime(latest, "createdAt")) ??
      getNullableDateTime(node, "updatedAt"),
  };
}

export function decodeCheckDetails(
  response: unknown,
): HostPullRequestCheckDetails {
  const root = asObject(response);
  const errors = Array.isArray(root?.errors) ? root.errors : [];
  const pullRequest = asObject(asObject(root?.data)?.pullRequest);
  if (pullRequest === null) {
    const message =
      getString(asObject(errors[0]) ?? {}, "message") ??
      "GitHub returned no pull request for this URL";
    return { outcome: "unavailable", message };
  }
  const commit = asObject(nodesOf(pullRequest.commits)[0]?.commit);
  const contexts = asObject(asObject(commit?.statusCheckRollup)?.contexts);
  const candidate = {
    outcome: "found" as const,
    headRefOid:
      getString(pullRequest, "headRefOid") ??
      (commit === null ? null : getString(commit, "oid")),
    checks: nodesOf(contexts).map(decodeCheck),
    deployments: nodesOf(commit?.deployments)
      .flatMap((node) => {
        const deployment = decodeDeployment(node);
        return deployment === null ? [] : [deployment];
      })
      .reverse(),
    truncated: asObject(contexts?.pageInfo)?.hasNextPage === true,
  };
  const parsed = hostPullRequestCheckDetailsSchema.safeParse(candidate);
  return parsed.success
    ? parsed.data
    : {
        outcome: "unavailable",
        message: "GitHub returned checks this version cannot read",
      };
}

export async function readPullRequestCheckDetails({
  url,
  run,
}: {
  url: string;
  run: (query: string) => Promise<unknown>;
}): Promise<HostPullRequestCheckDetails> {
  const query = buildCheckDetailsQuery(url);
  if (query === null)
    return {
      outcome: "unavailable",
      message: `Not a pull request URL: ${url}`,
    };
  return decodeCheckDetails(await run(query));
}
