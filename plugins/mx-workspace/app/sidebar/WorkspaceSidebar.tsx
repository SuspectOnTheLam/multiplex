import { useEffect, useMemo, useState, type ReactNode } from "react";
import { toast } from "sonner";
import {
  experimental_resolveThreadStatus as resolveThreadStatus,
  experimental_ThreadActionsContextMenu as ThreadActionsContextMenu,
  experimental_ThreadStatusGlyph as ThreadStatusGlyph,
  experimental_useArchiveEnvironmentThreads as useArchiveEnvironmentThreads,
  experimental_usePluginId as usePluginId,
  experimental_useSidebarThreads as useSidebarThreads,
  useBbContext,
  useSdk,
  useSidebarThreadDraftIds,
  useSidebarThreadRowStatuses,
  type PluginSidebarProject,
  type PluginSidebarThread,
  type PluginThreadListProps,
} from "@get-bb/plugin-sdk/app";
import { Icon } from "@/components/ui/icon";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import {
  COARSE_POINTER_ICON_SIZE_CLASS,
  COARSE_POINTER_ROW_HEIGHT_CLASS,
} from "@/components/ui/coarse-pointer-sizing";
import {
  SIDEBAR_CONTROL_BUTTON_CLASS,
  SIDEBAR_GROUP_TEXT_CLASS,
  SIDEBAR_ROW_BASE_CLASS,
  SIDEBAR_ROW_INTERACTIVE_STATE_CLASS,
  SIDEBAR_ROW_SELECTED_STATE_CLASS,
} from "@/components/ui/sidebar-row-classes";
import { cn } from "@/lib/utils";
import {
  NewWorkspacePreselect,
  useOpenNewWorkspace,
} from "../navigation/new-workspace.js";
import { openNewChatEnvironmentId } from "../new-chat/route.js";
import { ProjectAvatar } from "../project-avatar.js";
import {
  buildWorkspaceSidebarModel,
  findWorkspaceKeyForThread,
  formatAge,
  formatLineCount,
  pinnedChatIds,
  resolveOpenThread,
  splitForMiddleTruncation,
  visibleWorkspaces,
  workspaceRowLabel,
  workspaceStatusLabel,
  workspaceTone,
  workspaceUnread,
  type Workspace,
  type WorkspaceTone,
} from "./model.js";
import { useWorkspaceListShown } from "../layout/preferences.js";
import { useNow } from "./now.js";
import {
  rememberActiveThread,
  setProjectExpanded,
  useLastActiveThreads,
  useProjectExpansion,
} from "./prefs.js";
import {
  useWorkspaceChanges,
  useWorkspacePullRequests,
  type WorkspaceChanges,
  type WorkspacePullRequest,
} from "./reads.js";

const SECTION_LABEL_CLASS =
  "text-xs font-normal leading-5 text-muted-foreground";

function SectionLabel({
  label,
  children,
}: {
  label: string;
  children?: ReactNode;
}) {
  return (
    <div
      className={cn(
        "flex h-7 items-center gap-1 pl-2 pr-0.5",
        SECTION_LABEL_CLASS,
      )}
    >
      <span className="min-w-0 flex-1 truncate">{label}</span>
      {children}
    </div>
  );
}

function IconButton({
  label,
  icon,
  onClick,
  className,
}: {
  label: string;
  icon: string;
  onClick(): void;
  className?: string;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          aria-label={label}
          className={cn(
            SIDEBAR_CONTROL_BUTTON_CLASS,
            "inline-flex items-center justify-center",
            className,
          )}
          onClick={(event) => {
            event.preventDefault();
            event.stopPropagation();
            onClick();
          }}
        >
          <Icon name={icon} className={COARSE_POINTER_ICON_SIZE_CLASS} />
        </button>
      </TooltipTrigger>
      <TooltipContent side="top">{label}</TooltipContent>
    </Tooltip>
  );
}

const PULL_REQUEST_GLYPHS: Record<
  WorkspacePullRequest["state"],
  { icon: string; className: string; label: string }
> = {
  open: {
    icon: "GitPullRequest",
    className: "text-success-foreground",
    label: "Pull request open",
  },
  draft: {
    icon: "GitPullRequestDraft",
    className: "text-muted-foreground",
    label: "Draft pull request",
  },
  merged: {
    icon: "GitMerge",
    className: "text-pr-merged",
    label: "Pull request merged",
  },
  closed: {
    icon: "GitPullRequestClosed",
    className: "text-destructive",
    label: "Pull request closed",
  },
};

function pullRequestGlyph(pullRequest: WorkspacePullRequest): {
  icon: string;
  className: string;
  label: string;
} {
  return pullRequest.needsAttention && pullRequest.state === "open"
    ? {
        icon: "CircleX",
        className: "text-destructive",
        label: "Pull request needs attention",
      }
    : PULL_REQUEST_GLYPHS[pullRequest.state];
}

function useWorkspaceStatus(workspace: Workspace) {
  const draftIds = useSidebarThreadDraftIds();
  const rowStatuses = useSidebarThreadRowStatuses();
  return useMemo(() => {
    const others = workspace.threads.filter(
      (thread) => thread.id !== workspace.primary.id,
    );
    return resolveThreadStatus({
      thread: workspace.primary,
      hiddenThreads: others,
      hasUnsubmittedDraft: workspace.threads.some((thread) =>
        draftIds.has(thread.id),
      ),
      rowStatus:
        workspace.threads
          .map((thread) => rowStatuses.get(thread.id))
          .find((rowStatus) => rowStatus !== undefined) ?? null,
    });
  }, [draftIds, rowStatuses, workspace]);
}

function WorkspaceGlyph({
  workspace,
  status,
  tone,
  pullRequest,
}: {
  workspace: Workspace;
  status: ReturnType<typeof useWorkspaceStatus>;
  tone: WorkspaceTone;
  pullRequest: WorkspacePullRequest | undefined;
}) {
  if (tone === "failed") {
    return (
      <Icon
        name="CircleX"
        aria-hidden="true"
        data-mx-workspace-failed=""
        className="size-3.5 shrink-0 text-destructive"
      />
    );
  }
  if (status.isWorking || status.indicator === "waiting-for-input") {
    return (
      <span className="inline-flex size-4 shrink-0 items-center justify-center">
        <ThreadStatusGlyph
          indicator={status.indicator}
          rowStatus={status.rowStatus}
          size="compact"
        />
      </span>
    );
  }
  if (pullRequest !== undefined) {
    const glyph = pullRequestGlyph(pullRequest);
    return (
      <Icon
        name={glyph.icon}
        aria-hidden="true"
        className={cn("size-3.5 shrink-0", glyph.className)}
      />
    );
  }
  return (
    <Icon
      name={workspace.environmentId === null ? "MessageSquare" : "GitBranch"}
      aria-hidden="true"
      className="size-3.5 shrink-0 text-subtle-foreground"
    />
  );
}

const TONE_BAR_CLASS: Record<WorkspaceTone, string | null> = {
  working: "bg-success motion-safe:animate-pulse",
  "needs-you": "bg-attention",
  failed: "bg-destructive",
  unread: null,
  idle: null,
};

const TONE_TITLE_CLASS: Record<WorkspaceTone, string> = {
  working: "text-foreground",
  "needs-you": "font-semibold text-foreground",
  failed: "text-muted-foreground",
  unread: "font-semibold text-foreground",
  idle: "text-muted-foreground",
};

function titleClass(tone: WorkspaceTone, unread: boolean): string {
  return tone === "failed" && unread
    ? "font-semibold text-foreground"
    : TONE_TITLE_CLASS[tone];
}

function ToneBar({ tone }: { tone: WorkspaceTone }) {
  const className = TONE_BAR_CLASS[tone];
  if (className === null) return null;
  return (
    <span
      aria-hidden="true"
      data-mx-workspace-tone={tone}
      className={cn(
        "pointer-events-none absolute inset-y-1.5 left-0 w-0.5 rounded-full",
        className,
      )}
    />
  );
}

function ChangeCounts({ changes }: { changes: WorkspaceChanges | undefined }) {
  if (
    changes === undefined ||
    (changes.insertions === 0 && changes.deletions === 0)
  ) {
    return null;
  }
  return (
    <span className="flex shrink-0 items-center gap-1 text-xs tabular-nums">
      {changes.insertions > 0 ? (
        <span className="text-diff-added">
          +{formatLineCount(changes.insertions)}
        </span>
      ) : null}
      {changes.deletions > 0 ? (
        <span className="text-diff-removed">
          -{formatLineCount(changes.deletions)}
        </span>
      ) : null}
    </span>
  );
}

export function MiddleTruncatedTitle({
  title,
  className,
}: {
  title: string;
  className: string;
}) {
  const [head, tail] = splitForMiddleTruncation(title);
  return (
    <span
      data-mx-workspace-title=""
      title={title}
      className={cn("flex min-w-0 flex-1 whitespace-pre", className)}
    >
      <span className="min-w-0 truncate">{head}</span>
      {tail.length === 0 ? null : <span className="shrink-0">{tail}</span>}
    </span>
  );
}

function WorkspaceRow({
  workspace,
  isActive,
  lastActiveThreadId,
  changes,
  pullRequest,
  now,
  onNavigate,
}: {
  workspace: Workspace;
  isActive: boolean;
  lastActiveThreadId: string | undefined;
  changes: WorkspaceChanges | undefined;
  pullRequest: WorkspacePullRequest | undefined;
  now: number;
  onNavigate(): void;
}) {
  const sdk = useSdk();
  const archiveEnvironmentThreads = useArchiveEnvironmentThreads();
  const [archiving, setArchiving] = useState(false);
  const [pinning, setPinning] = useState(false);
  const status = useWorkspaceStatus(workspace);
  const tone = workspaceTone(status, workspace.threads);
  const unread = workspaceUnread(status, workspace.threads);
  const statusLabel = workspaceStatusLabel(tone, status.label);
  const target = resolveOpenThread(workspace, lastActiveThreadId);
  const chatCount = workspace.chats.length;
  const hasChanges =
    changes !== undefined && (changes.insertions > 0 || changes.deletions > 0);
  const togglePin = () => {
    if (pinning) return;
    setPinning(true);
    const pinned = pinnedChatIds(workspace);
    const work =
      pinned.length > 0
        ? Promise.all(pinned.map((threadId) => sdk.threads.unpin({ threadId })))
        : sdk.threads.pin({ threadId: workspace.primary.id });
    void work
      .catch((error: unknown) =>
        toast.error(
          error instanceof Error
            ? `Could not update the pin: ${error.message}`
            : "Could not update the pin.",
        ),
      )
      .finally(() => setPinning(false));
  };
  return (
    <ThreadActionsContextMenu thread={workspace.primary}>
      <div
        data-mx-workspace={workspace.key}
        data-active={isActive ? "true" : undefined}
        data-tone={tone}
        className={cn(
          SIDEBAR_ROW_BASE_CLASS,
          COARSE_POINTER_ROW_HEIGHT_CLASS,
          "group/workspace relative pl-2 pr-1",
          isActive
            ? SIDEBAR_ROW_SELECTED_STATE_CLASS
            : SIDEBAR_ROW_INTERACTIVE_STATE_CLASS,
        )}
      >
        <ToneBar tone={tone} />
        <a
          href={target.href}
          draggable={false}
          aria-label={workspaceRowLabel({
            title: workspace.primary.displayTitle,
            branchName: workspace.branchName,
            statusLabel,
            pullRequestLabel:
              pullRequest === undefined
                ? null
                : `${pullRequestGlyph(pullRequest).label}: #${pullRequest.number}`,
            chatCount,
            insertions: changes?.insertions ?? 0,
            deletions: changes?.deletions ?? 0,
            lastActivityAt: workspace.lastActivityAt,
            now,
          })}
          aria-current={isActive ? "page" : undefined}
          className="absolute inset-0 rounded-md outline-none focus-visible:ring-2 focus-visible:ring-sidebar-ring"
          onClick={onNavigate}
        />
        <span
          aria-hidden="true"
          className="pointer-events-none relative flex min-w-0 flex-1 items-center gap-2"
        >
          <WorkspaceGlyph
            workspace={workspace}
            status={status}
            tone={tone}
            pullRequest={pullRequest}
          />
          <MiddleTruncatedTitle
            title={workspace.primary.displayTitle}
            className={titleClass(tone, unread)}
          />
        </span>
        <span className="relative flex shrink-0 items-center justify-end group-hover/workspace:min-w-12 group-focus-within/workspace:min-w-12">
          <span
            aria-hidden="true"
            className="pointer-events-none flex items-center gap-2 pr-1 group-hover/workspace:invisible group-focus-within/workspace:invisible"
          >
            {chatCount > 1 ? (
              <span className="shrink-0 text-xs tabular-nums text-subtle-foreground">
                {chatCount}
              </span>
            ) : null}
            {hasChanges ? (
              <ChangeCounts changes={changes} />
            ) : (
              <span className="shrink-0 text-2xs tabular-nums text-subtle-foreground">
                {formatAge(workspace.lastActivityAt, now)}
              </span>
            )}
          </span>
          <span className="absolute right-0 hidden items-center gap-0.5 group-hover/workspace:flex group-focus-within/workspace:flex">
            <IconButton
              label={workspace.isPinned ? "Unpin workspace" : "Pin workspace"}
              icon={workspace.isPinned ? "PinOff" : "Pin"}
              onClick={togglePin}
            />
            {workspace.environmentId === null ? null : (
              <IconButton
                label={archiving ? "Archiving…" : "Archive workspace"}
                icon="Archive"
                onClick={() => {
                  const environmentId = workspace.environmentId;
                  if (environmentId === null || archiving) return;
                  setArchiving(true);
                  void archiveEnvironmentThreads(environmentId)
                    .catch(() => undefined)
                    .finally(() => setArchiving(false));
                }}
              />
            )}
          </span>
        </span>
      </div>
    </ThreadActionsContextMenu>
  );
}

function ProjectBlock({
  project,
  workspaces,
  expanded,
  activeWorkspaceKey,
  lastActive,
  changes,
  pullRequests,
  now,
  onNavigate,
}: {
  project: PluginSidebarProject;
  workspaces: readonly Workspace[];
  expanded: boolean;
  activeWorkspaceKey: string | null;
  lastActive: Readonly<Record<string, string>>;
  changes: ReadonlyMap<string, WorkspaceChanges>;
  pullRequests: ReadonlyMap<string, WorkspacePullRequest>;
  now: number;
  onNavigate(): void;
}) {
  const openNewWorkspace = useOpenNewWorkspace();
  const [showAll, setShowAll] = useState(false);
  const name = project.isPersonal ? "Personal" : project.name;
  const { shown, hidden } = visibleWorkspaces(
    workspaces,
    showAll,
    workspaces.findIndex((workspace) => workspace.key === activeWorkspaceKey),
  );
  return (
    <div
      data-mx-workspace-project={project.id}
      className="flex flex-col gap-px"
    >
      <div
        className={cn(
          SIDEBAR_ROW_BASE_CLASS,
          COARSE_POINTER_ROW_HEIGHT_CLASS,
          "group/project relative pl-2 pr-1",
        )}
      >
        <button
          type="button"
          aria-expanded={expanded}
          aria-label={
            !expanded && workspaces.length > 0
              ? `Expand ${name}, ${workspaces.length} ${workspaces.length === 1 ? "workspace" : "workspaces"}`
              : `${expanded ? "Collapse" : "Expand"} ${name}`
          }
          className="absolute inset-0 rounded-md outline-none focus-visible:ring-2 focus-visible:ring-sidebar-ring"
          onClick={() => setProjectExpanded(project.id, !expanded)}
        />
        <span
          aria-hidden="true"
          className="pointer-events-none relative flex min-w-0 flex-1 items-center gap-2"
        >
          <ProjectAvatar name={name} />
          <span className="min-w-0 truncate font-medium">{name}</span>
          {!expanded && workspaces.length > 0 ? (
            <span
              className={cn(
                "shrink-0 text-xs tabular-nums",
                SIDEBAR_GROUP_TEXT_CLASS,
              )}
            >
              {workspaces.length}
            </span>
          ) : null}
        </span>
        <span className="relative flex shrink-0 items-center opacity-0 transition-opacity group-hover/project:opacity-100 group-focus-within/project:opacity-100 [@media(hover:none)]:opacity-100">
          <IconButton
            label={`New workspace in ${name}`}
            icon="Plus"
            onClick={() => {
              setProjectExpanded(project.id, true);
              openNewWorkspace(project.id);
              onNavigate();
            }}
          />
        </span>
      </div>
      {expanded
        ? shown.map((workspace) => (
            <div key={workspace.key} className="pl-3">
              <WorkspaceRow
                workspace={workspace}
                isActive={workspace.key === activeWorkspaceKey}
                lastActiveThreadId={lastActive[workspace.key]}
                changes={
                  workspace.environmentId === null
                    ? undefined
                    : changes.get(workspace.environmentId)
                }
                pullRequest={
                  workspace.environmentId === null
                    ? undefined
                    : pullRequests.get(workspace.environmentId)
                }
                now={now}
                onNavigate={onNavigate}
              />
            </div>
          ))
        : null}
      {expanded && (hidden > 0 || showAll) ? (
        <button
          type="button"
          className="ml-3 flex h-7 items-center gap-1 rounded-md px-2 text-left text-xs text-muted-foreground outline-none hover:bg-state-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring"
          aria-expanded={showAll}
          onClick={() => setShowAll((value) => !value)}
        >
          {showAll ? "Show fewer" : `View all ${workspaces.length}`}
          <Icon
            name={showAll ? "ChevronUp" : "ChevronRight"}
            aria-hidden="true"
            className="size-3"
          />
        </button>
      ) : null}
    </div>
  );
}

export function WorkspaceSidebar({
  activeThreadId,
  onNavigate,
}: PluginThreadListProps) {
  useWorkspaceListShown();
  const state = useSidebarThreads();
  const model = useMemo(
    () => buildWorkspaceSidebarModel(state.threads, state.projects),
    [state.threads, state.projects],
  );
  const newChatEnvironmentId = openNewChatEnvironmentId(
    useBbContext().experimental_pluginPanel,
    usePluginId(),
  );
  const activeWorkspaceKey =
    activeThreadId === null && newChatEnvironmentId !== null
      ? `env:${newChatEnvironmentId}`
      : findWorkspaceKeyForThread(model, activeThreadId);
  const lastActive = useLastActiveThreads();
  const expansion = useProjectExpansion();
  const now = useNow();

  useEffect(() => {
    if (activeWorkspaceKey !== null && activeThreadId !== null) {
      rememberActiveThread(activeWorkspaceKey, activeThreadId);
    }
  }, [activeThreadId, activeWorkspaceKey]);

  const environmentIds = useMemo(
    () =>
      [...model.pinned, ...model.projects.flatMap((group) => group.workspaces)]
        .map((workspace) => workspace.environmentId)
        .filter((id): id is string => id !== null),
    [model],
  );
  const changes = useWorkspaceChanges(environmentIds);
  const pullRequests = useWorkspacePullRequests(environmentIds);

  function isExpanded(projectId: string): boolean {
    const stored = expansion[projectId];
    if (stored !== undefined) return stored === "open";
    return true;
  }

  if (state.status === "loading" && state.threads.length === 0) {
    return (
      <div className="flex flex-col gap-1 px-2 py-2" aria-busy="true">
        {[0, 1, 2, 3].map((index) => (
          <div
            key={index}
            className="h-7 animate-pulse rounded-md bg-foreground/5"
          />
        ))}
      </div>
    );
  }

  return (
    <nav
      aria-label="Workspaces"
      data-mx-workspace-sidebar=""
      className="flex flex-col gap-3 px-2 pb-4 pt-1 text-sm"
    >
      <NewWorkspacePreselect />
      {model.pinned.length > 0 ? (
        <section className="flex flex-col gap-px">
          <SectionLabel label="Pinned" />
          {model.pinned.map((workspace) => (
            <WorkspaceRow
              key={workspace.key}
              workspace={workspace}
              isActive={workspace.key === activeWorkspaceKey}
              lastActiveThreadId={lastActive[workspace.key]}
              changes={
                workspace.environmentId === null
                  ? undefined
                  : changes.get(workspace.environmentId)
              }
              pullRequest={
                workspace.environmentId === null
                  ? undefined
                  : pullRequests.get(workspace.environmentId)
              }
              now={now}
              onNavigate={onNavigate}
            />
          ))}
        </section>
      ) : null}
      <section className="flex flex-col gap-0.5">
        <SectionLabel label="Projects" />
        {model.projects.map((group) => (
          <ProjectBlock
            key={group.project.id}
            project={group.project}
            workspaces={group.workspaces}
            expanded={isExpanded(group.project.id)}
            activeWorkspaceKey={activeWorkspaceKey}
            lastActive={lastActive}
            changes={changes}
            pullRequests={pullRequests}
            now={now}
            onNavigate={onNavigate}
          />
        ))}
      </section>
    </nav>
  );
}
