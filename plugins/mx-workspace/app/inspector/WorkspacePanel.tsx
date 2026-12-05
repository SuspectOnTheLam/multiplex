import { useMemo, useState, type ReactNode } from "react";
import { toast } from "sonner";
import {
  experimental_useAppPanel as useAppPanel,
  experimental_useCommandShortcut as useCommandShortcut,
  experimental_useEnvironment as useEnvironment,
  experimental_usePanelTabs as usePanelTabs,
  experimental_useSidebarThreads as useSidebarThreads,
  UrlLink,
  useBbNavigate,
  useRpc,
  useSdk,
  type ExperimentalThreadTabProps,
  type PluginBrowserBbSdk,
} from "@get-bb/plugin-sdk/app";
import { Icon } from "@/components/ui/icon";
import { cn } from "@/lib/utils";
import type { workspaceRpcContract, ListeningPort } from "../../contract.js";
import {
  hasBbSetupScript,
  readWorkspaceScripts,
  RUN_TERMINAL_TITLE,
  runSetupScript,
  runWorkspaceScript,
  setupCommand,
  SETUP_TERMINAL_TITLE,
} from "../scripts/run.js";
import { MULTIPLEX_SETTINGS_FILE } from "../scripts/settings.js";
import { formatLineCount, lineCountText } from "../sidebar/model.js";
import {
  useWorkspaceChanges,
  useWorkspacePullRequests,
  type ChangedFile,
  type WorkspacePullRequest,
} from "../sidebar/reads.js";
import { findDiffTabKey, workspaceChats } from "../tabs/model.js";
import { shortBranchName } from "../workspace.js";
import {
  FILE_CHANGE_LABELS,
  fileChangeKind,
  splitPath,
  type FileChangeKind,
} from "./files.js";
import { usePolling } from "./polling.js";
import {
  isLive,
  latestSession,
  sessionLabel,
  type TerminalSessionView,
} from "./sessions.js";
import {
  foldSetupState,
  formatDuration,
  SETUP_STATUS_LABELS,
  type SetupState,
} from "./setup.js";
import {
  decodeChunks,
  detectLocalUrls,
  tailLines,
  type LocalUrl,
} from "./terminal-output.js";

const TERMINAL_POLL_MS = 2_000;
const OUTPUT_POLL_MS = 1_500;
const SETUP_POLL_MS = 2_000;
const PORTS_POLL_MS = 5_000;
const OUTPUT_TAIL_BYTES = 32 * 1024;
const OUTPUT_LINES = 200;
const MAX_FILE_ROWS = 300;

type BottomTab = "run" | "setup" | "ports";

const SECTION_LABEL_CLASS =
  "text-2xs font-medium text-muted-foreground tracking-normal";
const QUIET_BUTTON_CLASS =
  "inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs text-muted-foreground outline-none hover:bg-state-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-40";
const OUTLINE_BUTTON_CLASS =
  "inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md border border-input px-2 text-xs text-foreground outline-none hover:bg-state-hover focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-40";
const PRIMARY_BUTTON_CLASS =
  "inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md bg-primary px-2.5 text-xs font-medium text-primary-foreground outline-none hover:bg-primary/90 focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-40";
const OUTPUT_CLASS =
  "-mx-3 min-h-0 flex-1 overflow-auto whitespace-pre-wrap break-words border-y border-border-hairline bg-background px-3 py-2 font-mono text-2xs leading-relaxed text-foreground";

function reportFailure(action: string, error: unknown): void {
  toast.error(
    error instanceof Error ? `${action}: ${error.message}` : `${action}.`,
  );
}

function Note({ children }: { children: ReactNode }) {
  return (
    <p className="px-3 py-3 text-xs leading-relaxed text-muted-foreground">
      {children}
    </p>
  );
}

export function WorkspacePanel({
  threadId,
  environment,
}: ExperimentalThreadTabProps) {
  if (environment === null) {
    return (
      <Note>
        This chat has no workspace. Start one in a worktree to see its changes,
        run output, setup and ports here.
      </Note>
    );
  }
  return (
    <WorkspaceInspector threadId={threadId} environmentId={environment.id} />
  );
}

function WorkspaceInspector({
  threadId,
  environmentId,
}: {
  threadId: string;
  environmentId: string;
}) {
  const environmentState = useEnvironment(environmentId);
  const environment = environmentState.environment;
  const { threads } = useSidebarThreads();
  const chats = useMemo(
    () => workspaceChats(threads, environmentId, threadId),
    [environmentId, threadId, threads],
  );
  const changes = useWorkspaceChanges([environmentId]).get(environmentId);
  const pullRequest = useWorkspacePullRequests([environmentId]).get(
    environmentId,
  );
  const branch = changes?.branch ?? environment?.branchName ?? null;
  const base =
    changes?.mergeBaseBranch ??
    environment?.mergeBaseBranch ??
    environment?.baseBranch ??
    null;
  return (
    <div
      data-mx-workspace-inspector={environmentId}
      className="flex h-full min-h-0 flex-col bg-sidebar text-sm"
    >
      <InspectorHeader
        branch={branch}
        base={base}
        pullRequest={pullRequest}
        statusMessage={
          environment?.status === "error" ? environment.statusMessage : null
        }
      />
      <ChangesSection
        files={changes?.files ?? []}
        insertions={changes?.insertions ?? 0}
        deletions={changes?.deletions ?? 0}
      />
      <BottomPanel
        threadId={threadId}
        environmentId={environmentId}
        chatIds={chats.map((chat) => chat.id)}
        firstChatId={chats[0]?.id ?? threadId}
        hostId={environment?.hostId ?? null}
        path={environment?.path ?? null}
      />
    </div>
  );
}

const PULL_REQUEST_LABELS: Record<WorkspacePullRequest["state"], string> = {
  open: "Open",
  draft: "Draft",
  merged: "Merged",
  closed: "Closed",
};

const PULL_REQUEST_TONES: Record<WorkspacePullRequest["state"], string> = {
  open: "text-success-foreground",
  draft: "text-muted-foreground",
  merged: "text-pr-merged",
  closed: "text-destructive-text",
};

function InspectorHeader({
  branch,
  base,
  pullRequest,
  statusMessage,
}: {
  branch: string | null;
  base: string | null;
  pullRequest: WorkspacePullRequest | undefined;
  statusMessage: string | null;
}) {
  return (
    <div className="flex shrink-0 flex-col gap-1.5 border-b border-border-hairline px-3 py-2.5">
      <div className="flex min-w-0 items-center gap-1.5 text-xs">
        <Icon
          name="GitBranch"
          aria-hidden="true"
          className="size-3.5 shrink-0 text-muted-foreground"
        />
        <span
          className="min-w-0 truncate font-mono text-foreground"
          data-mx-workspace-branch=""
        >
          {branch === null ? "No branch" : shortBranchName(branch)}
        </span>
        {base === null ? null : (
          <>
            <Icon
              name="ArrowRight"
              aria-label="into"
              className="size-3 shrink-0 text-subtle-foreground"
            />
            <span className="min-w-0 truncate font-mono text-muted-foreground">
              {base}
            </span>
          </>
        )}
      </div>
      {pullRequest === undefined ? null : (
        <div className="flex min-w-0 items-center gap-2 text-xs">
          <UrlLink
            href={pullRequest.url}
            className="inline-flex shrink-0 items-center gap-1 rounded-md border border-input px-1.5 py-0.5 tabular-nums text-foreground hover:bg-state-hover"
          >
            #{pullRequest.number}
            <Icon
              name="ArrowUpRight"
              aria-hidden="true"
              className="size-3 text-muted-foreground"
            />
          </UrlLink>
          <span
            className={cn(
              "shrink-0",
              pullRequest.needsAttention && pullRequest.state === "open"
                ? "text-destructive-text"
                : PULL_REQUEST_TONES[pullRequest.state],
            )}
          >
            {pullRequest.needsAttention && pullRequest.state === "open"
              ? "Needs attention"
              : PULL_REQUEST_LABELS[pullRequest.state]}
          </span>
          <span className="min-w-0 truncate text-muted-foreground">
            {pullRequest.title}
          </span>
        </div>
      )}
      {statusMessage === null ? null : (
        <p className="text-xs text-destructive-text">{statusMessage}</p>
      )}
    </div>
  );
}

const CHANGE_MARK_CLASS: Record<FileChangeKind, string> = {
  added: "bg-success/15 text-diff-added",
  deleted: "bg-destructive/15 text-diff-removed",
  renamed: "bg-warning/20 text-warning-text",
  modified: "bg-warning/20 text-warning-text",
};

const CHANGE_MARK_GLYPH: Record<FileChangeKind, string> = {
  added: "+",
  deleted: "−",
  renamed: "→",
  modified: "•",
};

function ChangeMark({ status }: { status: string }) {
  const kind = fileChangeKind(status);
  return (
    <span
      role="img"
      aria-label={FILE_CHANGE_LABELS[kind]}
      className={cn(
        "inline-flex size-3.5 shrink-0 items-center justify-center rounded-[3px] font-mono text-2xs leading-none",
        CHANGE_MARK_CLASS[kind],
      )}
    >
      {CHANGE_MARK_GLYPH[kind]}
    </span>
  );
}

function LineCounts({
  insertions,
  deletions,
}: {
  insertions: number | null;
  deletions: number | null;
}) {
  return (
    <span className="flex shrink-0 items-center gap-1 font-mono text-2xs tabular-nums">
      {insertions !== null && insertions > 0 ? (
        <span className="text-diff-added">+{formatLineCount(insertions)}</span>
      ) : null}
      {deletions !== null && deletions > 0 ? (
        <span className="text-diff-removed">-{formatLineCount(deletions)}</span>
      ) : null}
    </span>
  );
}

function ChangesSection({
  files,
  insertions,
  deletions,
}: {
  files: readonly ChangedFile[];
  insertions: number;
  deletions: number;
}) {
  const panel = useAppPanel();
  const panelTabs = usePanelTabs();
  const diffTabKey = findDiffTabKey(panelTabs.tabs);
  const openDiff = () => {
    if (diffTabKey !== null) panel.selectTab(diffTabKey);
  };
  return (
    <section
      aria-label="Changes"
      className="flex min-h-24 flex-1 flex-col overflow-hidden"
    >
      <div className="flex h-8 shrink-0 items-center gap-2 px-3">
        <h3 className={SECTION_LABEL_CLASS}>
          Changes{" "}
          <span className="tabular-nums text-subtle-foreground">
            {files.length}
          </span>
        </h3>
        <LineCounts insertions={insertions} deletions={deletions} />
        <span className="flex-1" />
        <button
          type="button"
          className={QUIET_BUTTON_CLASS}
          disabled={diffTabKey === null}
          onClick={openDiff}
        >
          <Icon name="FileDiff" aria-hidden="true" className="size-3.5" />
          Open diff
        </button>
      </div>
      {files.length === 0 ? (
        <Note>No changes in this workspace yet.</Note>
      ) : (
        <ul className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-2">
          {files.slice(0, MAX_FILE_ROWS).map((file) => {
            const { directory, name } = splitPath(file.path);
            return (
              <li key={file.path}>
                <button
                  type="button"
                  aria-label={[
                    FILE_CHANGE_LABELS[fileChangeKind(file.status)],
                    file.path,
                    lineCountText(file.insertions, file.deletions),
                  ]
                    .filter((part) => part !== "")
                    .join(" ")}
                  className="flex h-[26px] w-full min-w-0 items-center gap-2 rounded-md px-1.5 text-left text-xs outline-none hover:bg-state-hover focus-visible:ring-2 focus-visible:ring-ring"
                  onClick={openDiff}
                >
                  <span className="flex min-w-0 flex-1 items-baseline">
                    <span
                      className="min-w-0 shrink truncate text-muted-foreground [direction:rtl]"
                      aria-hidden="true"
                    >
                      <bdi>{directory}</bdi>
                    </span>
                    <span className="shrink-0 text-foreground">{name}</span>
                  </span>
                  <LineCounts
                    insertions={file.insertions}
                    deletions={file.deletions}
                  />
                  <ChangeMark status={file.status} />
                </button>
              </li>
            );
          })}
          {files.length > MAX_FILE_ROWS ? (
            <li className="px-1.5 py-1 text-2xs text-muted-foreground">
              {files.length - MAX_FILE_ROWS} more in the diff
            </li>
          ) : null}
        </ul>
      )}
    </section>
  );
}

async function listWorkspaceTerminals(
  sdk: PluginBrowserBbSdk,
  environmentId: string,
  chatIds: readonly string[],
  signal: AbortSignal,
): Promise<TerminalSessionView[]> {
  const lists = await Promise.all([
    sdk.terminals.list({
      scope: { kind: "environment", environmentId },
      signal,
    }),
    ...chatIds.map((threadId) =>
      sdk.terminals.list({ scope: { kind: "thread", threadId }, signal }),
    ),
  ]);
  const byId = new Map<string, TerminalSessionView>();
  for (const session of lists.flatMap((list) => list.sessions)) {
    byId.set(session.id, session);
  }
  return [...byId.values()];
}

function BottomPanel({
  threadId,
  environmentId,
  chatIds,
  firstChatId,
  hostId,
  path,
}: {
  threadId: string;
  environmentId: string;
  chatIds: readonly string[];
  firstChatId: string;
  hostId: string | null;
  path: string | null;
}) {
  const sdk = useSdk();
  const [tab, setTab] = useState<BottomTab>("run");
  const chatKey = chatIds.join(",");
  const terminals = usePolling(
    `terminals:${environmentId}:${chatKey}`,
    (signal) => listWorkspaceTerminals(sdk, environmentId, chatIds, signal),
    TERMINAL_POLL_MS,
  );
  const runSession = latestSession(terminals.data ?? [], RUN_TERMINAL_TITLE);
  const setupSession = latestSession(
    terminals.data ?? [],
    SETUP_TERMINAL_TITLE,
  );
  const runOutput = usePolling(
    runSession === null ? null : `output:${runSession.id}`,
    async (signal) => {
      if (runSession === null) return "";
      const output = await sdk.terminals.output({
        terminalId: runSession.id,
        tailBytes: OUTPUT_TAIL_BYTES,
        signal,
      });
      return decodeChunks(output.chunks);
    },
    isLive(runSession) ? OUTPUT_POLL_MS : null,
  );
  const localUrls = useMemo(
    () => detectLocalUrls(runOutput.data ?? ""),
    [runOutput.data],
  );
  const tabs: { id: BottomTab; label: string; badge: string | null }[] = [
    { id: "run", label: "Run", badge: isLive(runSession) ? "●" : null },
    { id: "setup", label: "Setup", badge: null },
    { id: "ports", label: "Ports", badge: null },
  ];
  return (
    <section
      aria-label="Run, setup and ports"
      className="flex h-[46%] min-h-40 shrink-0 flex-col border-t border-border-hairline"
    >
      <div
        role="tablist"
        aria-label="Workspace processes"
        className="flex h-8 shrink-0 items-stretch gap-3 border-b border-border-hairline px-3"
      >
        {tabs.map((entry) => {
          const selected = entry.id === tab;
          return (
            <button
              key={entry.id}
              type="button"
              role="tab"
              aria-selected={selected}
              className={cn(
                "relative flex items-center gap-1 text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring",
                selected
                  ? "text-foreground after:absolute after:inset-x-0 after:bottom-0 after:h-0.5 after:rounded-full after:bg-timeline-accent"
                  : "text-muted-foreground hover:text-foreground",
              )}
              onClick={() => setTab(entry.id)}
            >
              {entry.label}
              {entry.badge === null ? null : (
                <span
                  aria-label="running"
                  className="text-2xs leading-none text-success-foreground"
                >
                  {entry.badge}
                </span>
              )}
            </button>
          );
        })}
      </div>
      <div className="flex min-h-0 flex-1 flex-col">
        {tab === "run" ? (
          <RunTab
            threadId={threadId}
            chatIds={chatIds}
            environmentId={environmentId}
            hostId={hostId}
            path={path}
            session={runSession}
            output={runOutput.data}
            onChanged={terminals.refresh}
          />
        ) : tab === "setup" ? (
          <SetupTab
            threadId={threadId}
            chatIds={chatIds}
            firstChatId={firstChatId}
            environmentId={environmentId}
            hostId={hostId}
            path={path}
            session={setupSession}
            onChanged={terminals.refresh}
          />
        ) : (
          <PortsTab hostId={hostId} path={path} localUrls={localUrls} />
        )}
      </div>
    </section>
  );
}

function useScripts(
  environmentId: string,
  hostId: string | null,
  path: string | null,
) {
  const sdk = useSdk();
  return usePolling(
    hostId === null || path === null
      ? null
      : `scripts:${environmentId}:${hostId}:${path}`,
    async () => {
      if (hostId === null || path === null) return null;
      const checkout = { environmentId, hostId, path };
      const [scripts, hasBbScript] = await Promise.all([
        readWorkspaceScripts(sdk, checkout),
        hasBbSetupScript(sdk, checkout),
      ]);
      return { ...scripts, setupCommand: setupCommand(scripts, hasBbScript) };
    },
    null,
  );
}

function RunTab({
  threadId,
  chatIds,
  environmentId,
  hostId,
  path,
  session,
  output,
  onChanged,
}: {
  threadId: string;
  chatIds: readonly string[];
  environmentId: string;
  hostId: string | null;
  path: string | null;
  session: TerminalSessionView | null;
  output: string | null;
  onChanged(): void;
}) {
  const sdk = useSdk();
  const navigate = useBbNavigate();
  const panel = useAppPanel();
  const shortcut = useCommandShortcut("run");
  const scripts = useScripts(environmentId, hostId, path);
  const [busy, setBusy] = useState(false);
  const lines = useMemo(
    () => (output === null ? [] : tailLines(output, OUTPUT_LINES)),
    [output],
  );
  const live = isLive(session);
  const run = () => {
    if (busy) return;
    setBusy(true);
    void runWorkspaceScript({ sdk, navigate, panel }, threadId, chatIds)
      .catch((error: unknown) =>
        reportFailure("Could not run the workspace script", error),
      )
      .finally(() => {
        setBusy(false);
        onChanged();
      });
  };
  const stop = () => {
    if (session === null) return;
    void sdk.terminals
      .close({ terminalId: session.id, mode: "force" })
      .catch((error: unknown) => reportFailure("Could not stop the run", error))
      .finally(onChanged);
  };
  const command = scripts.data?.run ?? null;
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 px-3 py-2.5">
      <div className="flex min-w-0 items-center gap-2">
        <code className="min-w-0 flex-1 truncate font-mono text-2xs text-muted-foreground">
          {command ??
            (scripts.loading ? "Reading run script…" : "No run script")}
        </code>
        {session === null ? null : (
          <span
            className={cn(
              "shrink-0 text-2xs",
              live ? "text-success-foreground" : "text-muted-foreground",
            )}
          >
            {sessionLabel(session)}
          </span>
        )}
        {live ? (
          <button type="button" className={OUTLINE_BUTTON_CLASS} onClick={stop}>
            <Icon name="Square" aria-hidden="true" className="size-3" />
            Stop
          </button>
        ) : null}
        <button
          type="button"
          className={PRIMARY_BUTTON_CLASS}
          disabled={busy || (command === null && !scripts.loading)}
          aria-keyshortcuts={shortcut?.label}
          onClick={run}
        >
          <Icon name="Play" aria-hidden="true" className="size-3" />
          {live ? "Restart" : "Run"}
          {shortcut === null ? null : (
            <span className="font-normal">{shortcut.label}</span>
          )}
        </button>
      </div>
      {command === null && !scripts.loading ? (
        <p className="text-xs leading-relaxed text-muted-foreground">
          Add a run script to{" "}
          <code className="font-mono text-foreground">
            {MULTIPLEX_SETTINGS_FILE}
          </code>{" "}
          in the repository:{" "}
          <code className="font-mono text-foreground">
            [scripts] run = &quot;pnpm dev&quot;
          </code>
        </p>
      ) : session === null ? (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 rounded-md border border-dashed border-border bg-background text-muted-foreground">
          <Icon name="Play" aria-hidden="true" className="size-6 opacity-40" />
          <span className="text-xs">Run output shows here.</span>
        </div>
      ) : (
        <>
          <pre
            className={OUTPUT_CLASS}
            aria-label="Run output"
            data-mx-workspace-run-output=""
          >
            {lines.length === 0 ? "Waiting for output…" : lines.join("\n")}
          </pre>
          <div className="flex shrink-0 justify-end">
            <button
              type="button"
              className={QUIET_BUTTON_CLASS}
              onClick={() =>
                void navigate.experimental_openTerminal({
                  terminalId: session.id,
                })
              }
            >
              <Icon name="Terminal" aria-hidden="true" className="size-3.5" />
              Open terminal
            </button>
          </div>
        </>
      )}
    </div>
  );
}

function SetupTab({
  threadId,
  chatIds,
  firstChatId,
  environmentId,
  hostId,
  path,
  session,
  onChanged,
}: {
  threadId: string;
  chatIds: readonly string[];
  firstChatId: string;
  environmentId: string;
  hostId: string | null;
  path: string | null;
  session: TerminalSessionView | null;
  onChanged(): void;
}) {
  const sdk = useSdk();
  const navigate = useBbNavigate();
  const scripts = useScripts(environmentId, hostId, path);
  const [polling, setPolling] = useState(true);
  const events = usePolling<SetupState>(
    `setup:${firstChatId}`,
    async (signal) => {
      const rows = await sdk.threads.events.list({
        threadId: firstChatId,
        types: ["system/thread-provisioning"],
        order: "asc",
        limit: "100",
        signal,
      });
      const state = foldSetupState(rows);
      setPolling(state.status === "running" || state.status === "pending");
      return state;
    },
    polling ? SETUP_POLL_MS : null,
  );
  const [busy, setBusy] = useState(false);
  const state = events.data;
  const command = scripts.data?.setupCommand ?? null;
  const rerun = () => {
    if (busy) return;
    setBusy(true);
    void runSetupScript({ sdk, navigate }, threadId, chatIds)
      .catch((error: unknown) =>
        reportFailure("Could not run the setup script", error),
      )
      .finally(() => {
        setBusy(false);
        onChanged();
      });
  };
  const tone =
    state?.status === "failed" || state?.status === "cancelled"
      ? "text-destructive-text"
      : state?.status === "running" || state?.status === "pending"
        ? "text-warning-text"
        : state?.status === "finished"
          ? "text-success-foreground"
          : "text-muted-foreground";
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 px-3 py-2.5">
      <div className="flex min-w-0 items-center gap-2">
        <span
          className={cn("shrink-0 text-xs", tone)}
          data-mx-workspace-setup={state?.status ?? "loading"}
        >
          {state === null
            ? "Reading setup…"
            : SETUP_STATUS_LABELS[state.status]}
          {state?.durationMs === null || state === null
            ? null
            : ` in ${formatDuration(state.durationMs)}`}
        </span>
        <code className="min-w-0 flex-1 truncate font-mono text-2xs text-muted-foreground">
          {command ?? ""}
        </code>
        <button
          type="button"
          className={OUTLINE_BUTTON_CLASS}
          disabled={busy || command === null}
          onClick={rerun}
        >
          <Icon name="RotateCcw" aria-hidden="true" className="size-3" />
          Run setup again
        </button>
      </div>
      {state === null || state.lines.length === 0 ? (
        <p className="text-xs leading-relaxed text-muted-foreground">
          {state?.status === "not-run"
            ? "No setup output was recorded when this workspace was created. Setup runs for new worktrees whose repository has a setup script."
            : "No setup output."}
        </p>
      ) : (
        <pre
          className={OUTPUT_CLASS}
          aria-label="Setup output"
          data-mx-workspace-setup-output=""
        >
          {state.lines.join("\n")}
        </pre>
      )}
      {session === null ? null : (
        <div className="flex shrink-0 items-center justify-end gap-2 text-2xs text-muted-foreground">
          <span>Last manual setup: {sessionLabel(session)}</span>
          <button
            type="button"
            className={QUIET_BUTTON_CLASS}
            onClick={() =>
              void navigate.experimental_openTerminal({
                terminalId: session.id,
              })
            }
          >
            <Icon name="Terminal" aria-hidden="true" className="size-3.5" />
            Open terminal
          </button>
        </div>
      )}
    </div>
  );
}

function PortsTab({
  hostId,
  path,
  localUrls,
}: {
  hostId: string | null;
  path: string | null;
  localUrls: readonly LocalUrl[];
}) {
  const rpc = useRpc<typeof workspaceRpcContract>();
  const ports = usePolling(
    hostId === null || path === null ? null : `ports:${hostId}:${path}`,
    async () => {
      if (hostId === null || path === null) return null;
      return rpc.call("listeningPorts", { hostId, paths: [path] });
    },
    PORTS_POLL_MS,
  );
  const listening: readonly ListeningPort[] = ports.data?.ports ?? [];
  const listedPorts = new Set(listening.map((entry) => entry.port));
  const mentioned = localUrls.filter((url) => !listedPorts.has(url.port));
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-1 overflow-y-auto px-1.5 py-2">
      {ports.data !== null && !ports.data.supported ? (
        <Note>This machine can&apos;t list listening ports.</Note>
      ) : null}
      {ports.error === null ? null : <Note>{ports.error}</Note>}
      {listening.length === 0 && mentioned.length === 0 ? (
        <Note>
          {ports.loading
            ? "Looking for ports…"
            : "Nothing in this workspace is listening on a port."}
        </Note>
      ) : null}
      <ul aria-label="Listening ports" className="flex flex-col">
        {listening.map((entry) => (
          <li
            key={`${entry.pid}:${entry.port}`}
            className="flex h-[26px] min-w-0 items-center gap-2 rounded-md px-1.5 text-xs hover:bg-state-hover"
          >
            <Icon
              name="Globe"
              aria-hidden="true"
              className="size-3.5 shrink-0 text-muted-foreground"
            />
            <UrlLink
              href={`http://localhost:${entry.port}`}
              className="shrink-0 font-mono tabular-nums text-foreground underline-offset-2 hover:underline"
            >
              :{entry.port}
            </UrlLink>
            <span className="min-w-0 flex-1 truncate text-muted-foreground">
              {entry.command}
            </span>
            <span className="shrink-0 font-mono text-2xs tabular-nums text-subtle-foreground">
              pid {entry.pid}
            </span>
          </li>
        ))}
        {mentioned.map((entry) => (
          <li
            key={`url:${entry.port}`}
            className="flex h-[26px] min-w-0 items-center gap-2 rounded-md px-1.5 text-xs hover:bg-state-hover"
          >
            <Icon
              name="Link"
              aria-hidden="true"
              className="size-3.5 shrink-0 text-muted-foreground"
            />
            <UrlLink
              href={entry.url}
              className="min-w-0 truncate font-mono text-foreground underline-offset-2 hover:underline"
            >
              {entry.url}
            </UrlLink>
            <span className="shrink-0 text-2xs text-subtle-foreground">
              from run output
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}
