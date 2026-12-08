import { describe, expect, it } from "vitest";
import {
  buildCheckDetailsQuery,
  decodeCheckDetails,
  pullRequestNumberFromUrl,
  readPullRequestCheckDetails,
} from "./check-details.js";

const URL_7 = "https://github.com/acme/bb/pull/7";

function response(commit: Record<string, unknown>) {
  return {
    data: {
      pullRequest: {
        headRefOid: "abc123",
        commits: { nodes: [{ commit: { oid: "abc123", ...commit } }] },
      },
    },
  };
}

describe("pull request check details", () => {
  it("asks whether each check is required for this pull request's number", () => {
    expect(pullRequestNumberFromUrl(URL_7)).toBe(7);
    expect(buildCheckDetailsQuery(URL_7)).toContain(
      "isRequired(pullRequestNumber: 7)",
    );
    expect(
      buildCheckDetailsQuery("https://github.com/acme/bb/issues/7"),
    ).toBeNull();
  });

  it("decodes check runs, status contexts and deployments with durations", () => {
    const decoded = decodeCheckDetails(
      response({
        statusCheckRollup: {
          contexts: {
            nodes: [
              {
                __typename: "CheckRun",
                name: "test",
                status: "COMPLETED",
                conclusion: "FAILURE",
                detailsUrl: "https://github.com/acme/bb/actions/runs/1",
                startedAt: "2026-10-01T00:00:00Z",
                completedAt: "2026-10-01T00:02:05Z",
                isRequired: true,
                checkSuite: { workflowRun: { workflow: { name: "CI" } } },
              },
              {
                __typename: "StatusContext",
                context: "deploy/preview",
                state: "PENDING",
                targetUrl: null,
                createdAt: "2026-10-01T00:01:00Z",
                isRequired: false,
              },
            ],
            pageInfo: { hasNextPage: true },
          },
        },
        deployments: {
          nodes: [
            {
              environment: "staging",
              state: "INACTIVE",
              createdAt: "2026-09-30T00:00:00Z",
              updatedAt: "2026-09-30T00:05:00Z",
              latestStatus: null,
            },
            {
              environment: "preview",
              state: "ACTIVE",
              createdAt: "2026-10-01T00:03:00Z",
              updatedAt: null,
              latestStatus: {
                state: "SUCCESS",
                environmentUrl: "https://preview.example.com",
                logUrl: "https://github.com/acme/bb/actions/runs/2",
                createdAt: "2026-10-01T00:04:00Z",
              },
            },
          ],
        },
      }),
    );
    expect(decoded).toEqual({
      outcome: "found",
      headRefOid: "abc123",
      checks: [
        {
          name: "test",
          kind: "check_run",
          workflowName: "CI",
          status: "completed",
          conclusion: "failure",
          required: true,
          url: "https://github.com/acme/bb/actions/runs/1",
          startedAt: "2026-10-01T00:00:00Z",
          completedAt: "2026-10-01T00:02:05Z",
          durationMs: 125_000,
        },
        {
          name: "deploy/preview",
          kind: "status_context",
          workflowName: null,
          status: "in_progress",
          conclusion: null,
          required: false,
          url: null,
          startedAt: "2026-10-01T00:01:00Z",
          completedAt: null,
          durationMs: null,
        },
      ],
      deployments: [
        {
          environment: "preview",
          state: "success",
          url: "https://preview.example.com/",
          logUrl: "https://github.com/acme/bb/actions/runs/2",
          createdAt: "2026-10-01T00:03:00Z",
          updatedAt: "2026-10-01T00:04:00Z",
        },
        {
          environment: "staging",
          state: "inactive",
          url: null,
          logUrl: null,
          createdAt: "2026-09-30T00:00:00Z",
          updatedAt: "2026-09-30T00:05:00Z",
        },
      ],
      truncated: true,
    });
  });

  it("reports GitHub's error when the pull request cannot be read", async () => {
    await expect(
      readPullRequestCheckDetails({
        url: URL_7,
        run: async () => ({
          data: { pullRequest: null },
          errors: [{ message: "Could not resolve to a PullRequest" }],
        }),
      }),
    ).resolves.toEqual({
      outcome: "unavailable",
      message: "Could not resolve to a PullRequest",
    });
  });
});
