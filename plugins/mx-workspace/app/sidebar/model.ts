import type {
  PluginSidebarProject,
  PluginSidebarThread,
} from "@get-bb/plugin-sdk/app";

export interface Workspace {
  key: string;
  projectId: string;
  environmentId: string | null;
  branchName: string | null;
  primary: PluginSidebarThread;
  chats: readonly PluginSidebarThread[];
  threads: readonly PluginSidebarThread[];
  isPinned: boolean;
  createdAt: number;
  lastActivityAt: number;
  pinSortAt: number;
}

export interface ProjectGroup {
  project: PluginSidebarProject;
  workspaces: readonly Workspace[];
}

export interface WorkspaceSidebarModel {
  pinned: readonly Workspace[];
  projects: readonly ProjectGroup[];
}

export function workspaceKey(thread: PluginSidebarThread): string {
  const environmentId = thread.environment?.id ?? null;
  return environmentId === null
    ? `thread:${thread.id}`
    : `env:${environmentId}`;
}

function byCreatedAt(
  left: PluginSidebarThread,
  right: PluginSidebarThread,
): number {
  return left.createdAt - right.createdAt || left.id.localeCompare(right.id);
}

function buildWorkspace(
  key: string,
  threads: PluginSidebarThread[],
): Workspace | null {
  const visible = threads.filter((thread) => !thread.isHidden);
  const chats = visible
    .filter((thread) => thread.parentThreadId === null)
    .sort(byCreatedAt);
  const primary = chats[0] ?? visible.sort(byCreatedAt)[0];
  if (primary === undefined) return null;
  const pinnedAt = chats.reduce<number | null>(
    (latest, thread) =>
      thread.pinnedAt === null
        ? latest
        : Math.max(latest ?? 0, thread.pinnedAt),
    null,
  );
  return {
    key,
    projectId: primary.projectId,
    environmentId: primary.environment?.id ?? null,
    branchName:
      threads.find((thread) => thread.environment?.branchName)?.environment
        ?.branchName ?? null,
    primary,
    chats: chats.length > 0 ? chats : [primary],
    threads,
    isPinned: chats.some((thread) => thread.isPinned),
    createdAt: primary.createdAt,
    lastActivityAt: threads.reduce(
      (latest, thread) =>
        Math.max(latest, thread.updatedAt, thread.latestAttentionAt),
      primary.createdAt,
    ),
    pinSortAt: pinnedAt ?? primary.createdAt,
  };
}

export function buildWorkspaceSidebarModel(
  threads: readonly PluginSidebarThread[],
  projects: readonly PluginSidebarProject[],
): WorkspaceSidebarModel {
  const buckets = new Map<string, PluginSidebarThread[]>();
  for (const thread of threads) {
    if (thread.isArchived) continue;
    const key = workspaceKey(thread);
    const bucket = buckets.get(key);
    if (bucket === undefined) buckets.set(key, [thread]);
    else bucket.push(thread);
  }
  const workspaces: Workspace[] = [];
  for (const [key, bucket] of buckets) {
    const workspace = buildWorkspace(key, bucket);
    if (workspace !== null) workspaces.push(workspace);
  }
  const newestFirst = (left: Workspace, right: Workspace) =>
    right.createdAt - left.createdAt || left.key.localeCompare(right.key);
  const pinned = workspaces
    .filter((workspace) => workspace.isPinned)
    .sort(
      (left, right) =>
        right.pinSortAt - left.pinSortAt || left.key.localeCompare(right.key),
    );
  const byProject = new Map<string, Workspace[]>();
  for (const workspace of workspaces) {
    if (workspace.isPinned) continue;
    const list = byProject.get(workspace.projectId);
    if (list === undefined) byProject.set(workspace.projectId, [workspace]);
    else list.push(workspace);
  }
  const groups = projects.map<ProjectGroup>((project) => ({
    project,
    workspaces: (byProject.get(project.id) ?? []).sort(newestFirst),
  }));
  const ordered = [
    ...groups.filter((group) => !group.project.isPersonal),
    ...groups.filter(
      (group) => group.project.isPersonal && group.workspaces.length > 0,
    ),
  ];
  return { pinned, projects: ordered };
}

export function findWorkspaceKeyForThread(
  model: WorkspaceSidebarModel,
  threadId: string | null,
): string | null {
  if (threadId === null) return null;
  const all = [
    ...model.pinned,
    ...model.projects.flatMap((group) => group.workspaces),
  ];
  return (
    all.find((workspace) =>
      workspace.threads.some((thread) => thread.id === threadId),
    )?.key ?? null
  );
}

export function resolveOpenThread(
  workspace: Workspace,
  lastActiveThreadId: string | undefined,
): PluginSidebarThread {
  return (
    workspace.chats.find((thread) => thread.id === lastActiveThreadId) ??
    workspace.primary
  );
}

export function formatLineCount(count: number): string {
  if (count < 1000) return String(count);
  const thousands = count / 1000;
  return `${thousands >= 100 ? Math.round(thousands) : Number(thousands.toFixed(1))}k`;
}

export function lineCountText(
  insertions: number | null,
  deletions: number | null,
): string {
  return [
    insertions !== null && insertions > 0
      ? `+${formatLineCount(insertions)}`
      : null,
    deletions !== null && deletions > 0
      ? `-${formatLineCount(deletions)}`
      : null,
  ]
    .filter((part): part is string => part !== null)
    .join(" ");
}

export const PROJECT_WORKSPACE_LIMIT = 8;

export function visibleWorkspaces<T>(
  workspaces: readonly T[],
  showAll: boolean,
  activeIndex: number,
): { shown: readonly T[]; hidden: number } {
  if (showAll || workspaces.length <= PROJECT_WORKSPACE_LIMIT) {
    return { shown: workspaces, hidden: 0 };
  }
  const shown = workspaces.slice(0, PROJECT_WORKSPACE_LIMIT);
  const active =
    activeIndex >= PROJECT_WORKSPACE_LIMIT
      ? workspaces[activeIndex]
      : undefined;
  return {
    shown: active === undefined ? shown : [...shown, active],
    hidden:
      workspaces.length -
      PROJECT_WORKSPACE_LIMIT -
      (active === undefined ? 0 : 1),
  };
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const WEEK = 7 * DAY;

export function formatAge(timestamp: number, now: number): string {
  const elapsed = Math.max(0, now - timestamp);
  if (elapsed < MINUTE) return "now";
  if (elapsed < HOUR) return `${Math.floor(elapsed / MINUTE)}m`;
  if (elapsed < DAY) return `${Math.floor(elapsed / HOUR)}h`;
  if (elapsed < WEEK) return `${Math.floor(elapsed / DAY)}d`;
  return `${Math.floor(elapsed / WEEK)}w`;
}

function plural(count: number, unit: string): string {
  return `${count} ${unit}${count === 1 ? "" : "s"}`;
}

export function describeAge(timestamp: number, now: number): string {
  const elapsed = Math.max(0, now - timestamp);
  if (elapsed < MINUTE) return "active just now";
  if (elapsed < HOUR)
    return `active ${plural(Math.floor(elapsed / MINUTE), "minute")} ago`;
  if (elapsed < DAY)
    return `active ${plural(Math.floor(elapsed / HOUR), "hour")} ago`;
  if (elapsed < WEEK)
    return `active ${plural(Math.floor(elapsed / DAY), "day")} ago`;
  return `active ${plural(Math.floor(elapsed / WEEK), "week")} ago`;
}

export function workspaceRowLabel(args: {
  title: string;
  branchName: string | null;
  statusLabel: string | null;
  pullRequestLabel: string | null;
  chatCount: number;
  insertions: number;
  deletions: number;
  lastActivityAt: number;
  now: number;
}): string {
  const changes = [
    args.insertions > 0
      ? `${formatLineCount(args.insertions)} ${args.insertions === 1 ? "line" : "lines"} added`
      : null,
    args.deletions > 0
      ? `${formatLineCount(args.deletions)} ${args.deletions === 1 ? "line" : "lines"} removed`
      : null,
  ].filter((part): part is string => part !== null);
  return [
    args.title,
    args.branchName === null ? null : `branch ${args.branchName}`,
    args.statusLabel,
    args.pullRequestLabel,
    args.chatCount > 1 ? `${args.chatCount} chats` : null,
    ...(changes.length > 0
      ? changes
      : [describeAge(args.lastActivityAt, args.now)]),
  ]
    .filter((part): part is string => part !== null)
    .join(", ");
}

export type WorkspaceTone =
  | "working"
  | "needs-you"
  | "failed"
  | "unread"
  | "idle";

type ToneThread = Pick<
  PluginSidebarThread,
  "isUnread" | "status" | "parentThreadId"
>;

const FAILED_INDICATORS: ReadonlySet<string> = new Set([
  "unread-error",
  "queued-failed",
]);

export function workspaceFailed(
  status: { indicator: string },
  threads: readonly ToneThread[],
): boolean {
  return (
    FAILED_INDICATORS.has(status.indicator) ||
    threads.some(
      (thread) => thread.parentThreadId === null && thread.status === "error",
    )
  );
}

export function workspaceUnread(
  status: { indicator: string },
  threads: readonly ToneThread[],
): boolean {
  return (
    status.indicator === "unread-error" ||
    status.indicator === "unread-success" ||
    threads.some((thread) => thread.isUnread)
  );
}

export function workspaceTone(
  status: { isWorking: boolean; indicator: string },
  threads: readonly ToneThread[],
): WorkspaceTone {
  if (status.indicator === "waiting-for-input") return "needs-you";
  if (status.isWorking) return "working";
  if (workspaceFailed(status, threads)) return "failed";
  if (workspaceUnread(status, threads)) return "unread";
  return "idle";
}

export function workspaceStatusLabel(
  tone: WorkspaceTone,
  hostLabel: string | null,
): string | null {
  if (hostLabel !== null) return hostLabel;
  return tone === "failed" ? "Last turn failed" : null;
}

export function pinnedChatIds(workspace: Workspace): string[] {
  return workspace.chats
    .filter((thread) => thread.isPinned)
    .map((thread) => thread.id);
}

export const MIDDLE_TRUNCATION_TAIL = 8;

export function splitForMiddleTruncation(
  title: string,
  tailLength: number = MIDDLE_TRUNCATION_TAIL,
): [string, string] {
  const characters = Array.from(title);
  if (characters.length <= tailLength * 2) return [title, ""];
  return [
    characters.slice(0, -tailLength).join(""),
    characters.slice(-tailLength).join(""),
  ];
}
