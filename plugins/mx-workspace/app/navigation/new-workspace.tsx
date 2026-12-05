import { useEffect, useSyncExternalStore } from "react";
import {
  experimental_useSidebarThreads as useSidebarThreads,
  useBbNavigate,
  useComposers,
  useSdk,
  type BbNavigate,
  type PluginSidebarProject,
  type PluginSidebarThread,
} from "@get-bb/plugin-sdk/app";

export const GIT_WORKTREE_PROVIDER_ID = "git-worktree";

const PRESELECT_TIMEOUT_MS = 15_000;

export function pickNewWorkspaceProject(args: {
  currentProjectId: string | null;
  threads: readonly PluginSidebarThread[];
  projects: readonly PluginSidebarProject[];
}): string | null {
  const real = new Set(
    args.projects
      .filter((project) => !project.isPersonal)
      .map((project) => project.id),
  );
  if (args.currentProjectId !== null && real.has(args.currentProjectId)) {
    return args.currentProjectId;
  }
  let recent: PluginSidebarThread | null = null;
  for (const thread of args.threads) {
    if (thread.isArchived || thread.isHidden || !real.has(thread.projectId)) {
      continue;
    }
    if (recent === null || activity(thread) > activity(recent)) recent = thread;
  }
  if (recent !== null) return recent.projectId;
  return args.projects.find((project) => real.has(project.id))?.id ?? null;
}

function activity(thread: PluginSidebarThread): number {
  return Math.max(thread.updatedAt, thread.latestAttentionAt, thread.createdAt);
}

interface PreselectRequest {
  projectId: string;
  expiresAt: number;
  claimed: boolean;
}

let pending: PreselectRequest | null = null;
const listeners = new Set<() => void>();

function setPending(next: PreselectRequest | null): void {
  pending = next;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function getPending(): PreselectRequest | null {
  return pending;
}

export function resetNewWorkspaceRequestForTest(): void {
  setPending(null);
}

export function openNewWorkspace(
  navigate: Pick<BbNavigate, "toCompose">,
  projectId: string,
): void {
  setPending({
    projectId,
    expiresAt: Date.now() + PRESELECT_TIMEOUT_MS,
    claimed: false,
  });
  navigate.toCompose({ projectId, focusPrompt: true });
}

export function useOpenNewWorkspace(): (projectId: string) => void {
  const navigate = useBbNavigate();
  return (projectId) => openNewWorkspace(navigate, projectId);
}

export function worktreeOffered(
  providers: readonly {
    id: string;
    availability: { status: string } | null;
    machineAvailability: Record<string, { status: string } | null>;
  }[],
  projectHasGit: boolean,
): boolean {
  const worktree = providers.find(
    (provider) => provider.id === GIT_WORKTREE_PROVIDER_ID,
  );
  if (worktree === undefined) return false;
  const statuses = [
    worktree.availability,
    ...Object.values(worktree.machineAvailability),
  ];
  if (statuses.some((status) => status?.status === "available")) return true;
  return projectHasGit && statuses.every((status) => status === null);
}

export function projectHasGit(
  threads: readonly PluginSidebarThread[],
  projectId: string,
): boolean {
  return threads.some(
    (thread) =>
      thread.projectId === projectId &&
      (thread.environment?.isWorktree === true ||
        (thread.environment?.branchName ?? null) !== null),
  );
}

function PreselectWorktree({ request }: { request: PreselectRequest }) {
  const sdk = useSdk();
  const composers = useComposers();
  const { threads } = useSidebarThreads();
  const hasGit = projectHasGit(threads, request.projectId);
  const composer =
    composers.find(
      (candidate) =>
        candidate.scope.kind === "new-thread" &&
        candidate.scope.projectId === request.projectId,
    ) ?? null;

  useEffect(() => {
    if (request.claimed) return;
    const timer = setTimeout(
      () => {
        if (getPending() === request) setPending(null);
      },
      Math.max(0, request.expiresAt - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [request]);

  useEffect(() => {
    if (composer === null || request.claimed || getPending() !== request) {
      return;
    }
    const claimed = { ...request, claimed: true };
    const finish = () => {
      if (getPending() === claimed) setPending(null);
    };
    setPending(claimed);
    const environment = composer.selection?.environment;
    if (
      environment?.type === "provider" &&
      environment.environmentProviderId === GIT_WORKTREE_PROVIDER_ID
    ) {
      finish();
      return;
    }
    void sdk.environments
      .listProviders({ projectId: request.projectId })
      .then((providers) =>
        worktreeOffered(providers, hasGit)
          ? composer.setSelection({
              environment: {
                type: "provider",
                environmentProviderId: GIT_WORKTREE_PROVIDER_ID,
                inputs: null,
              },
            })
          : undefined,
      )
      .catch(() => undefined)
      .finally(finish);
  }, [composer, hasGit, request, sdk]);

  return null;
}

export function NewWorkspacePreselect() {
  const request = useSyncExternalStore(subscribe, getPending, getPending);
  if (request === null) return null;
  return <PreselectWorktree request={request} />;
}
