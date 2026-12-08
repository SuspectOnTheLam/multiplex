import { describe, expect, it } from "vitest";
import type { IssueDetail } from "./contract";
import {
  issueFacts,
  issueMarkdown,
  issuePrompt,
  pullRequestTitle,
  workspaceTitle,
} from "./issue-text";

const issue: IssueDetail = {
  id: "iss-1",
  identifier: "ENG-42",
  title: "Cache invalidation on logout",
  url: "https://linear.app/acme/issue/ENG-42",
  branchName: null,
  priority: 1,
  priorityLabel: "Urgent",
  updatedAt: "2026-12-01T00:00:00Z",
  state: { name: "Todo", type: "unstarted", color: null },
  team: { key: "ENG", name: "Engineering" },
  assignee: "wil",
  labels: ["bug", "auth"],
  project: "Login",
  description: "Clear the session cache.",
  comments: [
    { author: null, body: "Seen on staging", createdAt: "2026-12-02" },
  ],
};

describe("issue text", () => {
  it("titles the workspace with the identifier first", () => {
    expect(workspaceTitle(issue)).toBe("ENG-42 Cache invalidation on logout");
    expect(workspaceTitle({ ...issue, title: "  " })).toBe("ENG-42");
    expect(workspaceTitle({ ...issue, title: "x".repeat(300) })).toHaveLength(
      121,
    );
  });

  it("summarizes facts and markdown", () => {
    expect(issueFacts(issue)).toBe(
      "Todo · Engineering · assigned to wil · priority Urgent · Login · labels: bug, auth",
    );
    const markdown = issueMarkdown(issue);
    expect(markdown).toContain("URL: https://linear.app/acme/issue/ENG-42");
    expect(markdown).toContain("## Comments");
    expect(markdown).toContain("**Someone** (2026-12-02):");
  });

  it("builds a prompt with the description and link", () => {
    const prompt = issuePrompt({ ...issue, description: null });
    expect(prompt).toContain("Work on Linear issue ENG-42");
    expect(prompt).toContain(
      "Issue link: https://linear.app/acme/issue/ENG-42",
    );
    expect(prompt).toContain("(no description)");
  });

  it("names pull request attachments", () => {
    expect(pullRequestTitle(7, "Fix")).toBe("Pull request #7: Fix");
    expect(pullRequestTitle(null, null)).toBe("Pull request");
  });
});
