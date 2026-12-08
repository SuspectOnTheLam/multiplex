import type { IssueDetail, IssueRef, IssueSummary } from "./contract.js";

const MAX_TITLE = 120;
const MAX_DESCRIPTION = 40_000;
const MAX_COMMENT = 4_000;

function sliceText(text: string, max: number): string {
  if (text.length <= max) return text;
  const head = text.slice(0, max);
  const last = head.charCodeAt(head.length - 1);
  const safe = last >= 0xd800 && last <= 0xdbff ? head.slice(0, -1) : head;
  return `${safe}…`;
}

export function issueRef(issue: IssueSummary): IssueRef {
  return {
    id: issue.id,
    identifier: issue.identifier,
    title: issue.title,
    url: issue.url,
  };
}

export function workspaceTitle(issue: IssueSummary): string {
  const title = issue.title.trim();
  return sliceText(
    title.length > 0 ? `${issue.identifier} ${title}` : issue.identifier,
    MAX_TITLE,
  );
}

export function issueFacts(issue: IssueSummary): string {
  return [
    issue.state?.name,
    issue.team?.name,
    issue.assignee === null ? null : `assigned to ${issue.assignee}`,
    issue.priorityLabel !== null && issue.priority !== 0
      ? `priority ${issue.priorityLabel}`
      : null,
    issue.project,
    issue.labels.length > 0 ? `labels: ${issue.labels.join(", ")}` : null,
  ]
    .filter((part): part is string => typeof part === "string" && part !== "")
    .join(" · ");
}

function descriptionText(issue: IssueDetail): string {
  const description = issue.description?.trim() ?? "";
  return description.length > 0
    ? sliceText(description, MAX_DESCRIPTION)
    : "(no description)";
}

export function issueMarkdown(issue: IssueDetail): string {
  const lines = [
    `# Linear issue ${issue.identifier}: ${issue.title}`,
    "",
    issueFacts(issue),
    `URL: ${issue.url}`,
    "",
    descriptionText(issue),
  ];
  if (issue.comments.length > 0) {
    lines.push("", "## Comments");
    for (const comment of issue.comments) {
      lines.push(
        "",
        `**${comment.author ?? "Someone"}** (${comment.createdAt}):`,
        sliceText(comment.body.trim(), MAX_COMMENT),
      );
    }
  }
  return lines.join("\n");
}

export function issuePrompt(issue: IssueDetail): string {
  return [
    `Work on Linear issue ${issue.identifier}: ${issue.title}`,
    "",
    `Issue link: ${issue.url}`,
    "",
    "Description:",
    "",
    descriptionText(issue),
    "",
    `Make the change this issue asks for in this checkout. Mention ${issue.identifier} in commit messages and in any pull request so Linear connects them to the issue.`,
  ].join("\n");
}

export function branchComment(branch: string): string {
  return `Work on this issue started in a Multiplex workspace on branch \`${branch}\`.`;
}

export function pullRequestComment(url: string): string {
  return `Pull request for this issue: ${url}`;
}

export function pullRequestTitle(
  number: number | null,
  title: string | null,
): string {
  const head = number === null ? "Pull request" : `Pull request #${number}`;
  return title === null || title.trim() === "" ? head : `${head}: ${title}`;
}
