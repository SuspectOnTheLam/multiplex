import { useMemo } from "react";
import {
  experimental_useSidebarThreads as useSidebarThreads,
  ThreadTitle,
} from "@get-bb/plugin-sdk/app";
import { Icon } from "@/components/ui/icon";
import { cn } from "@/lib/utils";
import { ProjectAvatar } from "../project-avatar.js";
import { findWorkspace, projectDisplayName } from "../workspace.js";

export interface WorkspaceBreadcrumbProps {
  projectId: string;
  environmentId: string | null;
  threadId: string | null;
  compact?: boolean;
}

export function WorkspaceBreadcrumb({
  projectId,
  environmentId,
  threadId,
  compact = false,
}: WorkspaceBreadcrumbProps) {
  const { threads, projects } = useSidebarThreads();
  const workspace = useMemo(
    () =>
      environmentId === null
        ? null
        : findWorkspace(threads, projects, environmentId, threadId),
    [environmentId, projects, threadId, threads],
  );
  const project = projects.find((entry) => entry.id === projectId);
  const projectName =
    workspace?.projectName ??
    (project === undefined ? null : projectDisplayName(project));

  return (
    <span
      data-mx-workspace-breadcrumb=""
      className="flex min-w-0 items-center gap-1.5 text-sm"
    >
      {projectName === null ? null : compact ? (
        <>
          <span title={projectName} className="inline-flex shrink-0">
            <ProjectAvatar name={projectName} />
          </span>
          <span className="sr-only">{projectName} › </span>
        </>
      ) : (
        <>
          <ProjectAvatar name={projectName} />
          <span className="shrink-0 truncate text-muted-foreground">
            {projectName}
          </span>
          <Icon
            name="ChevronRight"
            aria-hidden="true"
            className="size-3.5 shrink-0 text-subtle-foreground"
          />
        </>
      )}
      <span
        className={cn(
          "min-w-0 truncate",
          compact ? "max-w-72 font-medium text-foreground" : "text-foreground",
        )}
        title={workspace?.branchName ?? undefined}
      >
        {workspace !== null ? (
          workspace.label
        ) : threadId === null ? null : (
          <ThreadTitle threadId={threadId} />
        )}
      </span>
    </span>
  );
}
