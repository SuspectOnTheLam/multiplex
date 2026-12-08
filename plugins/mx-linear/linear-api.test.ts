import { describe, expect, it } from "vitest";
import {
  createLinearClient,
  isIssueIdentifier,
  issueFilter,
  LINEAR_GRAPHQL_URL,
  LinearApiError,
} from "./linear-api";
import { BAD_KEY, GOOD_KEY, createFakeLinear } from "./testing/fake-linear";

const issues = [
  {
    id: "iss-1",
    identifier: "ENG-1",
    title: "Fix login redirect",
    description: "Users land on a blank page.",
    stateType: "started",
    stateName: "In Progress",
    labels: ["bug"],
    comments: [
      { body: "Second", createdAt: "2026-12-02T00:00:00Z", user: "bo" },
      { body: "First", createdAt: "2026-12-01T00:00:00Z", user: "al" },
    ],
  },
  {
    id: "iss-2",
    identifier: "ENG-2",
    title: "Old task",
    stateType: "completed",
  },
  { id: "iss-3", identifier: "ENG-3", title: "Unassigned", assignee: null },
];

describe("createLinearClient", () => {
  it("posts GraphQL to api.linear.app with the raw key as authorization", async () => {
    const linear = createFakeLinear(issues);
    const client = createLinearClient({
      apiKey: GOOD_KEY,
      fetch: linear.fetch,
    });
    const viewer = await client.viewer();
    expect(viewer).toEqual({
      name: "wil",
      email: "wil@example.com",
      organization: { name: "Acme", urlKey: "acme" },
    });
    expect(linear.calls[0]).toMatchObject({
      url: LINEAR_GRAPHQL_URL,
      authorization: GOOD_KEY,
      operation: "MxLinearViewer",
    });
  });

  it("maps authentication failures without echoing the key", async () => {
    const linear = createFakeLinear(issues);
    const client = createLinearClient({ apiKey: BAD_KEY, fetch: linear.fetch });
    const failure = await client.viewer().catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(LinearApiError);
    expect((failure as LinearApiError).kind).toBe("auth");
    expect((failure as Error).message).not.toContain(BAD_KEY);
  });

  it("maps HTTP 401 and rate limits", async () => {
    const linear = createFakeLinear(issues);
    const client = createLinearClient({
      apiKey: GOOD_KEY,
      fetch: linear.fetch,
    });
    linear.failNext({ status: 401, body: {} });
    await expect(client.viewer()).rejects.toMatchObject({ kind: "auth" });
    linear.failNext({
      status: 400,
      body: {
        errors: [{ message: "slow down", extensions: { code: "RATELIMITED" } }],
      },
    });
    await expect(client.viewer()).rejects.toMatchObject({
      kind: "rate-limited",
    });
    linear.failNext({ status: 429, body: {} });
    await expect(client.viewer()).rejects.toMatchObject({
      kind: "rate-limited",
    });
  });

  it("reports network failures as their own kind", async () => {
    const client = createLinearClient({
      apiKey: GOOD_KEY,
      fetch: (async () => {
        throw new TypeError("connect ECONNREFUSED");
      }) as typeof fetch,
    });
    const failure = await client.viewer().catch((error: unknown) => error);
    expect(failure).toMatchObject({ kind: "network" });
    expect((failure as Error).message).toContain("ECONNREFUSED");
  });

  it("lists open assigned issues with the isMe and state filters", async () => {
    const linear = createFakeLinear(issues);
    const client = createLinearClient({
      apiKey: GOOD_KEY,
      fetch: linear.fetch,
    });
    const listed = await client.issues({
      scope: "assigned",
      query: "",
      first: 20,
    });
    expect(listed.map((issue) => issue.identifier)).toEqual(["ENG-1"]);
    expect(linear.operations("MxLinearIssues")[0]?.variables).toEqual({
      filter: {
        and: [
          { assignee: { isMe: { eq: true } } },
          { state: { type: { nin: ["completed", "canceled"] } } },
        ],
      },
      first: 20,
    });
    expect(listed[0]).toMatchObject({
      state: { name: "In Progress", type: "started" },
      team: { key: "ENG", name: "Engineering" },
      labels: ["bug"],
      assignee: "wil",
    });
  });

  it("looks an identifier up directly before searching text", async () => {
    const linear = createFakeLinear(issues);
    const client = createLinearClient({
      apiKey: GOOD_KEY,
      fetch: linear.fetch,
    });
    const listed = await client.issues({
      scope: "all",
      query: "eng-3",
      first: 5,
    });
    expect(listed.map((issue) => issue.identifier)).toEqual(["ENG-3"]);
    expect(linear.operations("MxLinearIssues")).toHaveLength(0);
  });

  it("falls back to text search when an identifier is unknown", async () => {
    const linear = createFakeLinear(issues);
    const client = createLinearClient({
      apiKey: GOOD_KEY,
      fetch: linear.fetch,
    });
    const listed = await client.issues({
      scope: "all",
      query: "ENG-99",
      first: 5,
    });
    expect(listed).toEqual([]);
    expect(linear.operations("MxLinearIssues")).toHaveLength(1);
  });

  it("reads one issue with comments in time order", async () => {
    const linear = createFakeLinear(issues);
    const client = createLinearClient({
      apiKey: GOOD_KEY,
      fetch: linear.fetch,
    });
    const issue = await client.issue("ENG-1");
    expect(issue.description).toBe("Users land on a blank page.");
    expect(issue.comments.map((comment) => comment.body)).toEqual([
      "First",
      "Second",
    ]);
    await expect(client.issue("ENG-404")).rejects.toMatchObject({
      kind: "not-found",
    });
    await expect(client.findIssue("ENG-404")).resolves.toBeNull();
  });

  it("sends comment and attachment mutations", async () => {
    const linear = createFakeLinear(issues);
    const client = createLinearClient({
      apiKey: GOOD_KEY,
      fetch: linear.fetch,
    });
    await client.comment("iss-1", "hello");
    await client.attachUrl("iss-1", "https://github.com/a/b/pull/1", "PR #1");
    expect(linear.operations("MxLinearComment")[0]?.variables).toEqual({
      input: { issueId: "iss-1", body: "hello" },
    });
    expect(linear.operations("MxLinearAttachUrl")[0]?.variables).toEqual({
      issueId: "iss-1",
      url: "https://github.com/a/b/pull/1",
      title: "PR #1",
    });
  });
});

describe("issueFilter", () => {
  it("builds the scope and text filters", () => {
    expect(issueFilter("all", "")).toEqual({});
    expect(issueFilter("all", " login ")).toEqual({
      or: [
        { title: { containsIgnoreCase: "login" } },
        { description: { containsIgnoreCase: "login" } },
      ],
    });
    expect(issueFilter("active", "")).toEqual({
      and: [
        { assignee: { isMe: { eq: true } } },
        { state: { type: { eq: "started" } } },
      ],
    });
  });

  it("recognizes issue identifiers", () => {
    expect(isIssueIdentifier("ENG-123")).toBe(true);
    expect(isIssueIdentifier(" web2-7 ")).toBe(true);
    expect(isIssueIdentifier("login bug")).toBe(false);
    expect(isIssueIdentifier("123")).toBe(false);
  });
});
