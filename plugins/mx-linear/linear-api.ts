import type {
  IssueComment,
  IssueDetail,
  IssueScope,
  IssueSummary,
} from "./contract.js";

export const LINEAR_GRAPHQL_URL = "https://api.linear.app/graphql";
const REQUEST_TIMEOUT_MS = 15_000;
const MAX_ERROR_TEXT = 300;
const IDENTIFIER_PATTERN = /^[A-Za-z][A-Za-z0-9_]{0,9}-\d{1,9}$/u;

export type LinearErrorKind =
  | "auth"
  | "rate-limited"
  | "not-found"
  | "network"
  | "graphql";

export class LinearApiError extends Error {
  readonly kind: LinearErrorKind;

  constructor(kind: LinearErrorKind, message: string) {
    super(message);
    this.name = "LinearApiError";
    this.kind = kind;
  }
}

export function isLinearAuthError(error: unknown): boolean {
  return error instanceof LinearApiError && error.kind === "auth";
}

export function isIssueIdentifier(value: string): boolean {
  return IDENTIFIER_PATTERN.test(value.trim());
}

export interface LinearViewer {
  name: string;
  email: string | null;
  organization: { name: string; urlKey: string } | null;
}

const ISSUE_FIELDS = `
  id
  identifier
  title
  url
  branchName
  priority
  priorityLabel
  updatedAt
  state { name type color }
  team { key name }
  assignee { name displayName }
  labels(first: 10) { nodes { name } }
  project { name }
`;

const VIEWER_QUERY = `query MxLinearViewer {
  viewer { name displayName email }
  organization { name urlKey }
}`;

const ISSUES_QUERY = `query MxLinearIssues($filter: IssueFilter, $first: Int!) {
  issues(filter: $filter, first: $first, orderBy: updatedAt) {
    nodes { ${ISSUE_FIELDS} }
  }
}`;

const ISSUE_QUERY = `query MxLinearIssue($id: String!) {
  issue(id: $id) {
    ${ISSUE_FIELDS}
    description
    comments(first: 25) {
      nodes { body createdAt user { name displayName } }
    }
  }
}`;

const COMMENT_MUTATION = `mutation MxLinearComment($input: CommentCreateInput!) {
  commentCreate(input: $input) { success }
}`;

const ATTACH_URL_MUTATION = `mutation MxLinearAttachUrl($issueId: String!, $url: String!, $title: String) {
  attachmentLinkURL(issueId: $issueId, url: $url, title: $title) { success }
}`;

type Json = Record<string, unknown>;

function asRecord(value: unknown): Json | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Json)
    : null;
}

function asString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function asNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function nodes(value: unknown): unknown[] {
  const record = asRecord(value);
  const list = record?.nodes;
  return Array.isArray(list) ? list : [];
}

function personName(value: unknown): string | null {
  const record = asRecord(value);
  if (record === null) return null;
  return asString(record.displayName) ?? asString(record.name);
}

function clip(text: string): string {
  const flat = text.replace(/\s+/gu, " ").trim();
  return flat.length > MAX_ERROR_TEXT
    ? `${flat.slice(0, MAX_ERROR_TEXT)}…`
    : flat;
}

export function normalizeIssueSummary(value: unknown): IssueSummary | null {
  const record = asRecord(value);
  if (record === null) return null;
  const id = asString(record.id);
  const identifier = asString(record.identifier);
  if (id === null || identifier === null) return null;
  const state = asRecord(record.state);
  const team = asRecord(record.team);
  const project = asRecord(record.project);
  return {
    id,
    identifier,
    title: asString(record.title) ?? "",
    url: asString(record.url) ?? "",
    branchName: asString(record.branchName),
    priority: asNumber(record.priority),
    priorityLabel: asString(record.priorityLabel),
    updatedAt: asString(record.updatedAt) ?? "",
    state:
      state === null
        ? null
        : {
            name: asString(state.name) ?? "",
            type: asString(state.type) ?? "",
            color: asString(state.color),
          },
    team:
      team === null
        ? null
        : { key: asString(team.key) ?? "", name: asString(team.name) ?? "" },
    assignee: personName(record.assignee),
    labels: nodes(record.labels)
      .map((label) => asString(asRecord(label)?.name))
      .filter((name): name is string => name !== null && name.length > 0),
    project: project === null ? null : asString(project.name),
  };
}

export function toSummary(issue: IssueDetail): IssueSummary {
  const { description: _description, comments: _comments, ...summary } = issue;
  return summary;
}

export function normalizeIssueDetail(value: unknown): IssueDetail | null {
  const summary = normalizeIssueSummary(value);
  const record = asRecord(value);
  if (summary === null || record === null) return null;
  const comments: IssueComment[] = nodes(record.comments)
    .map((comment): IssueComment | null => {
      const entry = asRecord(comment);
      if (entry === null) return null;
      return {
        author: personName(entry.user),
        body: asString(entry.body) ?? "",
        createdAt: asString(entry.createdAt) ?? "",
      };
    })
    .filter((comment): comment is IssueComment => comment !== null)
    .sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  return {
    ...summary,
    description: asString(record.description),
    comments,
  };
}

export function issueFilter(scope: IssueScope, query: string): Json {
  const filters: Json[] = [];
  if (scope === "assigned") {
    filters.push({ assignee: { isMe: { eq: true } } });
    filters.push({ state: { type: { nin: ["completed", "canceled"] } } });
  } else if (scope === "active") {
    filters.push({ assignee: { isMe: { eq: true } } });
    filters.push({ state: { type: { eq: "started" } } });
  }
  const text = query.trim();
  if (text.length > 0) {
    filters.push({
      or: [
        { title: { containsIgnoreCase: text } },
        { description: { containsIgnoreCase: text } },
      ],
    });
  }
  if (filters.length === 0) return {};
  if (filters.length === 1) return filters[0]!;
  return { and: filters };
}

function errorCodes(errors: unknown[]): string[] {
  return errors
    .map((entry) => asString(asRecord(asRecord(entry)?.extensions)?.code))
    .filter((code): code is string => code !== null);
}

function errorText(errors: unknown[]): string {
  const messages = errors
    .map((entry) => asString(asRecord(entry)?.message))
    .filter((message): message is string => message !== null);
  return clip(messages.join("; ") || "unknown error");
}

const AUTH_MESSAGE =
  "Linear rejected the API key. Create a new personal API key in Linear and connect again.";
const RATE_LIMIT_MESSAGE =
  "Linear's rate limit was reached. Try again in a minute.";

export interface LinearClientOptions {
  apiKey: string;
  fetch?: typeof fetch;
  url?: string;
}

export interface LinearClient {
  viewer(signal?: AbortSignal): Promise<LinearViewer>;
  issues(
    args: { scope: IssueScope; query: string; first: number },
    signal?: AbortSignal,
  ): Promise<IssueSummary[]>;
  issue(id: string, signal?: AbortSignal): Promise<IssueDetail>;
  findIssue(id: string, signal?: AbortSignal): Promise<IssueDetail | null>;
  comment(issueId: string, body: string): Promise<void>;
  attachUrl(issueId: string, url: string, title: string): Promise<void>;
}

export function createLinearClient(options: LinearClientOptions): LinearClient {
  const url = options.url ?? LINEAR_GRAPHQL_URL;

  async function request(
    query: string,
    variables: Json,
    signal?: AbortSignal,
  ): Promise<Json> {
    const doFetch = options.fetch ?? globalThis.fetch;
    const timeout = AbortSignal.timeout(REQUEST_TIMEOUT_MS);
    const combined =
      signal === undefined ? timeout : AbortSignal.any([signal, timeout]);
    let response: Response;
    try {
      response = await doFetch(url, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          authorization: options.apiKey,
        },
        body: JSON.stringify({ query, variables }),
        signal: combined,
      });
    } catch (error) {
      if (signal?.aborted === true) throw error;
      const reason =
        timeout.aborted === true
          ? "the request timed out"
          : error instanceof Error
            ? error.message
            : String(error);
      throw new LinearApiError("network", `Could not reach Linear: ${reason}`);
    }
    let body: Json | null = null;
    try {
      body = asRecord(await response.json());
    } catch {
      body = null;
    }
    const errors = Array.isArray(body?.errors) ? body.errors : [];
    const codes = errorCodes(errors);
    if (
      response.status === 401 ||
      response.status === 403 ||
      codes.includes("AUTHENTICATION_ERROR")
    ) {
      throw new LinearApiError("auth", AUTH_MESSAGE);
    }
    if (response.status === 429 || codes.includes("RATELIMITED")) {
      throw new LinearApiError("rate-limited", RATE_LIMIT_MESSAGE);
    }
    if (errors.length > 0) {
      const text = errorText(errors);
      const notFound =
        codes.includes("ENTITY_NOT_FOUND") || /not found/iu.test(text);
      throw new LinearApiError(
        notFound ? "not-found" : "graphql",
        notFound ? "Linear could not find that issue." : `Linear: ${text}`,
      );
    }
    if (!response.ok) {
      throw new LinearApiError(
        "graphql",
        `Linear answered HTTP ${response.status}.`,
      );
    }
    const data = asRecord(body?.data);
    if (data === null) {
      throw new LinearApiError("graphql", "Linear sent no data.");
    }
    return data;
  }

  async function findIssue(
    id: string,
    signal?: AbortSignal,
  ): Promise<IssueDetail | null> {
    try {
      const data = await request(ISSUE_QUERY, { id: id.trim() }, signal);
      return normalizeIssueDetail(data.issue);
    } catch (error) {
      if (error instanceof LinearApiError && error.kind === "not-found") {
        return null;
      }
      throw error;
    }
  }

  return {
    async viewer(signal) {
      const data = await request(VIEWER_QUERY, {}, signal);
      const viewer = asRecord(data.viewer);
      if (viewer === null) {
        throw new LinearApiError("graphql", "Linear sent no viewer.");
      }
      const organization = asRecord(data.organization);
      return {
        name: personName(viewer) ?? "Linear user",
        email: asString(viewer.email),
        organization:
          organization === null
            ? null
            : {
                name: asString(organization.name) ?? "",
                urlKey: asString(organization.urlKey) ?? "",
              },
      };
    },
    async issues({ scope, query, first }, signal) {
      const text = query.trim();
      if (text.length > 0 && isIssueIdentifier(text)) {
        const exact = await findIssue(text, signal);
        if (exact !== null) return [toSummary(exact)];
      }
      const data = await request(
        ISSUES_QUERY,
        { filter: issueFilter(scope, text), first },
        signal,
      );
      return nodes(asRecord(data.issues))
        .map(normalizeIssueSummary)
        .filter((issue): issue is IssueSummary => issue !== null);
    },
    async issue(id, signal) {
      const issue = await findIssue(id, signal);
      if (issue === null) {
        throw new LinearApiError(
          "not-found",
          `Linear could not find issue ${clip(id)}.`,
        );
      }
      return issue;
    },
    findIssue,
    async comment(issueId, body) {
      const data = await request(COMMENT_MUTATION, {
        input: { issueId, body },
      });
      if (asRecord(data.commentCreate)?.success !== true) {
        throw new LinearApiError("graphql", "Linear did not add the comment.");
      }
    },
    async attachUrl(issueId, attachmentUrl, title) {
      const data = await request(ATTACH_URL_MUTATION, {
        issueId,
        url: attachmentUrl,
        title,
      });
      if (asRecord(data.attachmentLinkURL)?.success !== true) {
        throw new LinearApiError("graphql", "Linear did not add the link.");
      }
    },
  };
}
