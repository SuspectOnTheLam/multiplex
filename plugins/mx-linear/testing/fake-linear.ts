export const GOOD_KEY = "lin_api_test_good_0001";
export const BAD_KEY = "lin_api_test_bad_0002";

export interface FakeLinearCall {
  url: string;
  authorization: string | null;
  operation: string;
  variables: Record<string, unknown>;
}

export interface FakeIssue {
  id: string;
  identifier: string;
  title: string;
  description?: string | null;
  url?: string;
  stateType?: string;
  stateName?: string;
  teamKey?: string;
  teamName?: string;
  assignee?: string | null;
  labels?: string[];
  comments?: { body: string; createdAt: string; user: string }[];
}

export interface FakeLinear {
  fetch: typeof fetch;
  calls: FakeLinearCall[];
  issues: FakeIssue[];
  validKeys: Set<string>;
  failNext(response: { status: number; body: unknown }): void;
  operations(name: string): FakeLinearCall[];
}

function issueNode(issue: FakeIssue, detail: boolean): Record<string, unknown> {
  const base: Record<string, unknown> = {
    id: issue.id,
    identifier: issue.identifier,
    title: issue.title,
    url: issue.url ?? `https://linear.app/acme/issue/${issue.identifier}`,
    branchName: `wilson/${issue.identifier.toLowerCase()}`,
    priority: 2,
    priorityLabel: "High",
    updatedAt: "2026-12-01T10:00:00.000Z",
    state: {
      name: issue.stateName ?? "Todo",
      type: issue.stateType ?? "unstarted",
      color: "#e2e2e2",
    },
    team: {
      key: issue.teamKey ?? "ENG",
      name: issue.teamName ?? "Engineering",
    },
    assignee:
      issue.assignee === null
        ? null
        : {
            name: issue.assignee ?? "Wil",
            displayName: issue.assignee ?? "wil",
          },
    labels: { nodes: (issue.labels ?? []).map((name) => ({ name })) },
    project: null,
  };
  if (!detail) return base;
  return {
    ...base,
    description: issue.description ?? null,
    comments: {
      nodes: (issue.comments ?? []).map((comment) => ({
        body: comment.body,
        createdAt: comment.createdAt,
        user: { name: comment.user, displayName: comment.user },
      })),
    },
  };
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

export function createFakeLinear(issues: FakeIssue[] = []): FakeLinear {
  const calls: FakeLinearCall[] = [];
  const validKeys = new Set([GOOD_KEY]);
  const queued: { status: number; body: unknown }[] = [];

  async function handle(
    input: string | URL | Request,
    init?: RequestInit,
  ): Promise<Response> {
    const url = typeof input === "string" ? input : input.toString();
    const headers = new Headers(init?.headers);
    const payload = JSON.parse(String(init?.body ?? "{}")) as {
      query?: string;
      variables?: Record<string, unknown>;
    };
    const operation =
      /(?:query|mutation)\s+(\w+)/u.exec(payload.query ?? "")?.[1] ?? "";
    const variables = payload.variables ?? {};
    calls.push({
      url,
      authorization: headers.get("authorization"),
      operation,
      variables,
    });
    const next = queued.shift();
    if (next !== undefined) return json(next.status, next.body);
    if (!validKeys.has(headers.get("authorization") ?? "")) {
      return json(400, {
        errors: [
          {
            message: "Authentication required, not authenticated",
            extensions: { code: "AUTHENTICATION_ERROR" },
          },
        ],
      });
    }
    switch (operation) {
      case "MxLinearViewer":
        return json(200, {
          data: {
            viewer: {
              name: "Wil Lam",
              displayName: "wil",
              email: "wil@example.com",
            },
            organization: { name: "Acme", urlKey: "acme" },
          },
        });
      case "MxLinearIssues": {
        const filter = JSON.stringify(variables.filter ?? {});
        const text = /"containsIgnoreCase":"([^"]*)"/u.exec(filter)?.[1];
        const matching = issues.filter((issue) => {
          if (filter.includes('"isMe"') && issue.assignee === null)
            return false;
          if (
            filter.includes('"nin"') &&
            ["completed", "canceled"].includes(issue.stateType ?? "")
          ) {
            return false;
          }
          if (
            filter.includes('"eq":"started"') &&
            issue.stateType !== "started"
          ) {
            return false;
          }
          if (text !== undefined) {
            const needle = text.toLowerCase();
            return (
              issue.title.toLowerCase().includes(needle) ||
              (issue.description ?? "").toLowerCase().includes(needle)
            );
          }
          return true;
        });
        return json(200, {
          data: {
            issues: {
              nodes: matching
                .slice(0, Number(variables.first ?? 50))
                .map((issue) => issueNode(issue, false)),
            },
          },
        });
      }
      case "MxLinearIssue": {
        const id = String(variables.id ?? "");
        const issue = issues.find(
          (entry) =>
            entry.id === id ||
            entry.identifier.toLowerCase() === id.toLowerCase(),
        );
        if (issue === undefined) {
          return json(200, {
            data: null,
            errors: [
              {
                message: "Entity not found: Issue",
                extensions: { code: "INVALID_INPUT" },
              },
            ],
          });
        }
        return json(200, { data: { issue: issueNode(issue, true) } });
      }
      case "MxLinearComment":
        return json(200, { data: { commentCreate: { success: true } } });
      case "MxLinearAttachUrl":
        return json(200, { data: { attachmentLinkURL: { success: true } } });
      default:
        return json(400, {
          errors: [{ message: `unknown operation ${operation}` }],
        });
    }
  }

  return {
    fetch: handle as typeof fetch,
    calls,
    issues,
    validKeys,
    failNext(response) {
      queued.push(response);
    },
    operations(name) {
      return calls.filter((call) => call.operation === name);
    },
  };
}
