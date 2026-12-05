import { useEffect, useRef, useSyncExternalStore } from "react";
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

export const NEW_WORKSPACE_COMMAND_ID = "new-workspace";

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
  source = null;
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

export interface NewWorkspaceSource {
  currentProjectId: string | null;
  threads: readonly PluginSidebarThread[];
  projects: readonly PluginSidebarProject[];
}

let source: NewWorkspaceSource | null = null;

export function setNewWorkspaceSource(next: NewWorkspaceSource | null): void {
  source = next;
}

export function newWorkspaceCommandAvailable(): boolean {
  return source !== null;
}

export function runNewWorkspaceCommand(
  navigate: Pick<BbNavigate, "toCompose">,
  contextProjectId: string | null,
): void {
  const projectId =
    source === null
      ? null
      : pickNewWorkspaceProject({
          currentProjectId: source.currentProjectId ?? contextProjectId,
          threads: source.threads,
          projects: source.projects,
        });
  if (projectId === null) {
    navigate.toCompose({ focusPrompt: true });
    return;
  }
  openNewWorkspace(navigate, projectId);
}

export function useOpenNewWorkspace(): (projectId: string) => void {
  const navigate = useBbNavigate();
  return (projectId) => openNewWorkspace(navigate, projectId);
}

interface ProviderAvailability {
  id: string;
  availability: { status: string } | null;
  machineAvailability: Record<string, { status: string } | null>;
}

type WorktreeState = "available" | "unavailable" | "unchecked" | "missing";

function worktreeState(providers: readonly ProviderAvailability[]): {
  state: WorktreeState;
  hosts: number;
} {
  const worktree = providers.find(
    (provider) => provider.id === GIT_WORKTREE_PROVIDER_ID,
  );
  if (worktree === undefined) return { state: "missing", hosts: 0 };
  const statuses = [
    worktree.availability,
    ...Object.values(worktree.machineAvailability),
  ];
  const hosts = Object.keys(worktree.machineAvailability).length;
  if (statuses.some((status) => status?.status === "available")) {
    return { state: "available", hosts };
  }
  if (statuses.every((status) => status === null)) {
    return { state: "unchecked", hosts };
  }
  return { state: "unavailable", hosts };
}

export function worktreeOffered(
  providers: readonly ProviderAvailability[],
  projectHasGit: boolean,
): boolean {
  const { state } = worktreeState(providers);
  return state === "available" || (state === "unchecked" && projectHasGit);
}

const FIRST_RECHECK_MS = 250;
const MAX_RECHECK_MS = 2_000;

export async function resolveWorktreeOffer(args: {
  listProviders(): Promise<readonly ProviderAvailability[]>;
  projectHasGit: boolean;
  deadline: number;
  isCurrent(): boolean;
  now?(): number;
  wait?(ms: number): Promise<void>;
}): Promise<boolean> {
  const now = args.now ?? Date.now;
  const wait =
    args.wait ??
    ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)));
  let delay = FIRST_RECHECK_MS;
  for (;;) {
    const { state, hosts } = worktreeState(await args.listProviders());
    if (state !== "unchecked") return state === "available";
    if (hosts === 0 || !args.isCurrent() || now() + delay > args.deadline) {
      return args.projectHasGit;
    }
    await wait(delay);
    if (!args.isCurrent()) return false;
    delay = Math.min(delay * 2, MAX_RECHECK_MS);
  }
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
  const latestComposer = useRef(composer);
  latestComposer.current = composer;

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
    const chosen = JSON.stringify(environment ?? null);
    void resolveWorktreeOffer({
      listProviders: () =>
        sdk.environments.listProviders({ projectId: request.projectId }),
      projectHasGit: hasGit,
      deadline: request.expiresAt,
      isCurrent: () => getPending() === claimed,
    })
      .then((offered) => {
        const current = latestComposer.current;
        if (!offered || current === null || getPending() !== claimed) return;
        if (
          chosen !== "null" &&
          JSON.stringify(current.selection?.environment ?? null) !== chosen
        ) {
          return;
        }
        return current.setSelection({
          environment: {
            type: "provider",
            environmentProviderId: GIT_WORKTREE_PROVIDER_ID,
            inputs: null,
          },
        });
      })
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
