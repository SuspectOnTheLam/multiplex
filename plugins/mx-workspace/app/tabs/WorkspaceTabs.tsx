import {
  useEffect,
  useId,
  useMemo,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import {
  experimental_resolveThreadStatus as resolveThreadStatus,
  experimental_ThreadStatusGlyph as ThreadStatusGlyph,
  experimental_useAppPanel as useAppPanel,
  experimental_useCommandShortcut as useCommandShortcut,
  experimental_usePanelTabs as usePanelTabs,
  experimental_useSidebarThreads as useSidebarThreads,
  experimental_useThreadActions as useThreadActions,
  useBbNavigate,
  useSdk,
  type PluginSidebarThread,
} from "@get-bb/plugin-sdk/app";
import { toast } from "sonner";
import { Icon } from "@/components/ui/icon";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import { useOpenInspectorOnce } from "../inspector/auto-open.js";
import { WORKSPACE_TAB_REFERENCE } from "../inspector/tab.js";
import { NEW_CHAT_PANEL_PATH } from "../new-chat/route.js";
import { runWorkspaceScript } from "../scripts/run.js";
import { formatLineCount, lineCountText } from "../sidebar/model.js";
import { useWorkspaceChanges } from "../sidebar/reads.js";
import { findDiffTabKey, tabAfterClose, workspaceChats } from "./model.js";
import { deferCloseUntilOpen, takePendingClose } from "./pending-close.js";

export interface WorkspaceTabsProps {
  threadId: string;
  projectId: string;
  environment: { id: string } | null;
}

const ARCHIVE_ACTION_KEY = "bb--core/archive";
const TAB_CLASS =
  "group/tab relative flex min-w-16 max-w-60 shrink items-stretch text-sm";
const ACTIVE_TAB_CLASS =
  "text-foreground after:pointer-events-none after:absolute after:inset-x-2 after:bottom-0 after:h-0.5 after:rounded-full after:bg-timeline-accent";
const IDLE_TAB_CLASS = "text-muted-foreground hover:text-foreground";
const TAB_BODY_CLASS =
  "flex min-w-0 flex-1 items-center gap-1.5 rounded-md pl-2.5 outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring";
const CLOSE_BUTTON_CLASS =
  "relative z-10 my-auto mr-1.5 inline-flex size-4 shrink-0 items-center justify-center rounded-sm text-subtle-foreground opacity-0 hover:bg-state-hover hover:text-foreground focus-visible:opacity-100 group-hover/tab:opacity-100 group-focus-within/tab:opacity-100";

function tabStatus(thread: PluginSidebarThread) {
  const status = resolveThreadStatus({
    thread,
    hiddenThreads: [],
    hasUnsubmittedDraft: false,
    rowStatus: null,
  });
  if (status.indicator === "waiting-for-input") {
    return { indicator: status.indicator, label: "waiting for you" };
  }
  if (status.isWorking)
    return { indicator: status.indicator, label: "working" };
  return null;
}

function CloseTab({
  thread,
  activeThreadId,
  nextThreadId,
}: {
  thread: PluginSidebarThread;
  activeThreadId: string | null;
  nextThreadId: string | null;
}) {
  const navigate = useBbNavigate();
  const actions = useThreadActions(thread, {
    keys: [ARCHIVE_ACTION_KEY],
  });
  const archive = actions.find((entry) => entry.key === ARCHIVE_ACTION_KEY);
  useEffect(() => {
    if (archive === undefined) return;
    if (takePendingClose(thread.id, activeThreadId)) {
      void archive.action.run();
    }
  }, [activeThreadId, archive, thread.id]);
  if (archive === undefined) return null;
  return (
    <button
      type="button"
      tabIndex={-1}
      data-mx-close-tab={thread.id}
      aria-label={`Close ${thread.displayTitle}`}
      className={CLOSE_BUTTON_CLASS}
      onClick={(event) => {
        event.preventDefault();
        event.stopPropagation();
        if (thread.id === activeThreadId && nextThreadId !== null) {
          deferCloseUntilOpen(thread.id, nextThreadId);
          navigate.toThread(nextThreadId);
          return;
        }
        void archive.action.run();
      }}
    >
      <Icon name="X" className="size-3" />
    </button>
  );
}

function ToolbarButton({
  label,
  icon,
  onClick,
  children,
  shortcut,
}: {
  label: string;
  icon: string;
  onClick(): void;
  children?: React.ReactNode;
  shortcut?: string;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          aria-label={label}
          className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs text-muted-foreground hover:bg-state-hover hover:text-foreground"
          onClick={onClick}
        >
          <Icon name={icon} className="size-3.5" />
          {children}
        </button>
      </TooltipTrigger>
      <TooltipContent side="bottom">
        {label}
        {shortcut === undefined ? null : (
          <span className="ml-2 text-primary-foreground/70">{shortcut}</span>
        )}
      </TooltipContent>
    </Tooltip>
  );
}

export function useOpenNewChat(): (environmentId: string) => void {
  const navigate = useBbNavigate();
  return (environmentId) =>
    navigate.toPluginPanel(NEW_CHAT_PANEL_PATH, { subPath: environmentId });
}

export type TabStripVariant = "header" | "row";

const STRIP_CLASS: Record<TabStripVariant, string> = {
  header: "h-(--bb-app-chrome-row-height) min-w-0 max-w-full",
  row: "h-9 w-full border-b border-border-hairline bg-sidebar px-2",
};

const UNTITLED_KEY = "untitled";

function ChatTab({
  chat,
  tabId,
  isActive,
  focusable,
  closable,
  activeThreadId,
  nextThreadId,
}: {
  chat: PluginSidebarThread;
  tabId: string;
  isActive: boolean;
  focusable: boolean;
  closable: boolean;
  activeThreadId: string | null;
  nextThreadId: string | null;
}) {
  const status = tabStatus(chat);
  return (
    <div
      data-mx-workspace-tab={chat.id}
      className={cn(TAB_CLASS, isActive ? ACTIVE_TAB_CLASS : IDLE_TAB_CLASS)}
    >
      <a
        id={tabId}
        role="tab"
        aria-selected={isActive}
        aria-label={
          status === null
            ? chat.displayTitle
            : `${chat.displayTitle}, ${status.label}`
        }
        aria-keyshortcuts={closable ? "Delete" : undefined}
        data-mx-tab-key={chat.id}
        tabIndex={focusable ? 0 : -1}
        href={chat.href}
        draggable={false}
        className={cn(TAB_BODY_CLASS, closable ? "pr-1.5" : "pr-2.5")}
      >
        {status === null ? null : (
          <span
            aria-hidden="true"
            className="inline-flex size-3.5 shrink-0 items-center justify-center"
          >
            <ThreadStatusGlyph indicator={status.indicator} size="compact" />
          </span>
        )}
        <span className="min-w-0 truncate">{chat.displayTitle}</span>
      </a>
      {closable ? (
        <CloseTab
          thread={chat}
          activeThreadId={activeThreadId}
          nextThreadId={nextThreadId}
        />
      ) : null}
    </div>
  );
}

function tabElements(row: HTMLElement): HTMLElement[] {
  return [...row.querySelectorAll<HTMLElement>("[role='tab']")];
}

function handleTabKeyDown(event: KeyboardEvent<HTMLElement>): void {
  const row = event.currentTarget;
  const target = event.target;
  if (!(target instanceof HTMLElement) || target.getAttribute("role") !== "tab")
    return;
  const tabs = tabElements(row);
  const index = tabs.indexOf(target);
  if (index === -1) return;
  const focusTab = (next: number) => {
    const tab = tabs[(next + tabs.length) % tabs.length];
    if (tab === undefined) return;
    event.preventDefault();
    tab.focus();
    tab.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  };
  switch (event.key) {
    case "ArrowRight":
      focusTab(index + 1);
      return;
    case "ArrowLeft":
      focusTab(index - 1);
      return;
    case "Home":
      focusTab(0);
      return;
    case "End":
      focusTab(tabs.length - 1);
      return;
    case " ":
      event.preventDefault();
      target.click();
      return;
    case "Delete": {
      const key = target.getAttribute("data-mx-tab-key");
      const close = [
        ...row.querySelectorAll<HTMLElement>("[data-mx-close-tab]"),
      ].find((button) => button.getAttribute("data-mx-close-tab") === key);
      if (key === null || close === undefined) return;
      event.preventDefault();
      const neighbour = tabs[index + 1] ?? tabs[index - 1] ?? null;
      close.click();
      neighbour?.focus();
      return;
    }
    default:
      return;
  }
}

export function TabStrip({
  chats,
  activeThreadId,
  untitled,
  onNewChat,
  onCloseUntitled,
  leading,
  trailing,
  variant = "row",
}: {
  chats: readonly PluginSidebarThread[];
  activeThreadId: string | null;
  untitled: boolean;
  onNewChat(): void;
  onCloseUntitled?: () => void;
  leading?: ReactNode;
  trailing?: ReactNode;
  variant?: TabStripVariant;
}) {
  const idPrefix = useId();
  const tabId = (key: string) => `${idPrefix}-tab-${key}`;
  const closable = chats.length + (untitled ? 1 : 0) > 1;
  const selectedKey = untitled
    ? UNTITLED_KEY
    : chats.some((chat) => chat.id === activeThreadId)
      ? activeThreadId
      : (chats[0]?.id ?? null);
  const keys = [
    ...chats.map((chat) => chat.id),
    ...(untitled ? [UNTITLED_KEY] : []),
  ];
  return (
    <div
      data-mx-workspace-tabs={variant}
      className={cn("flex shrink-0 items-stretch gap-1", STRIP_CLASS[variant])}
    >
      {leading === undefined ? null : (
        <div className="flex min-w-20 shrink-[4] items-center pr-2">
          {leading}
        </div>
      )}
      <div
        role="tablist"
        aria-label="Chats in this workspace"
        aria-orientation="horizontal"
        aria-owns={keys.map(tabId).join(" ")}
        className="sr-only"
      />
      <div
        data-mx-workspace-tab-row=""
        className="flex min-w-0 shrink items-stretch gap-0.5 overflow-x-auto [scrollbar-width:none]"
        onKeyDown={handleTabKeyDown}
      >
        {chats.map((chat) => (
          <ChatTab
            key={chat.id}
            chat={chat}
            tabId={tabId(chat.id)}
            isActive={chat.id === activeThreadId}
            focusable={chat.id === selectedKey}
            closable={closable}
            activeThreadId={activeThreadId}
            nextThreadId={tabAfterClose(chats, chat.id)?.id ?? null}
          />
        ))}
        {untitled ? (
          <div className={cn(TAB_CLASS, ACTIVE_TAB_CLASS)}>
            <span
              id={tabId(UNTITLED_KEY)}
              role="tab"
              aria-selected={true}
              aria-keyshortcuts={
                closable && onCloseUntitled !== undefined ? "Delete" : undefined
              }
              data-mx-tab-key={UNTITLED_KEY}
              tabIndex={0}
              className={cn(
                TAB_BODY_CLASS,
                closable && onCloseUntitled !== undefined ? "pr-1.5" : "pr-2.5",
              )}
            >
              <span className="min-w-0 truncate">Untitled</span>
            </span>
            {closable && onCloseUntitled !== undefined ? (
              <button
                type="button"
                tabIndex={-1}
                data-mx-close-tab={UNTITLED_KEY}
                aria-label="Close Untitled"
                className={CLOSE_BUTTON_CLASS}
                onClick={onCloseUntitled}
              >
                <Icon name="X" className="size-3" />
              </button>
            ) : null}
          </div>
        ) : null}
      </div>
      <div className="flex shrink-0 items-center">
        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              aria-label="New chat in this workspace"
              className="inline-flex size-7 shrink-0 items-center justify-center rounded-md text-subtle-foreground hover:bg-state-hover hover:text-foreground"
              onClick={onNewChat}
            >
              <Icon name="Plus" className="size-3.5" />
            </button>
          </TooltipTrigger>
          <TooltipContent side="bottom">
            New chat in this workspace
          </TooltipContent>
        </Tooltip>
      </div>
      {trailing === undefined ? null : (
        <div className="ml-auto flex shrink-0 items-center gap-0.5 pl-2">
          {trailing}
        </div>
      )}
    </div>
  );
}

export function WorkspaceTabs({
  threadId,
  environment,
  variant = "row",
  leading,
}: WorkspaceTabsProps & {
  variant?: TabStripVariant;
  leading?: ReactNode;
}) {
  const sdk = useSdk();
  const navigate = useBbNavigate();
  const openNewChat = useOpenNewChat();
  const panel = useAppPanel();
  const panelTabs = usePanelTabs();
  const { threads } = useSidebarThreads();
  const environmentId = environment?.id ?? null;
  const chats = useMemo(
    () => workspaceChats(threads, environmentId, threadId),
    [environmentId, threadId, threads],
  );
  const changes = useWorkspaceChanges(
    environmentId === null ? [] : [environmentId],
  );
  const workspaceChanges =
    environmentId === null ? undefined : changes.get(environmentId);
  const diffTabKey = findDiffTabKey(panelTabs.tabs);
  const [running, setRunning] = useState(false);
  const runShortcut = useCommandShortcut("run");
  const inspectorShortcut = useCommandShortcut("inspector");
  useOpenInspectorOnce(environmentId);

  if (environmentId === null || chats.length === 0) {
    return leading === undefined ? null : <>{leading}</>;
  }

  return (
    <TabStrip
      variant={variant}
      chats={chats}
      activeThreadId={threadId}
      untitled={false}
      onNewChat={() => openNewChat(environmentId)}
      leading={leading}
      trailing={
        <>
          {diffTabKey === null ? null : (
            <ToolbarButton
              label={
                workspaceChanges !== undefined &&
                (workspaceChanges.insertions > 0 ||
                  workspaceChanges.deletions > 0)
                  ? `All changes ${lineCountText(workspaceChanges.insertions, workspaceChanges.deletions)}`
                  : "All changes"
              }
              icon="GitBranch"
              onClick={() => panel.selectTab(diffTabKey)}
            >
              {workspaceChanges !== undefined &&
              (workspaceChanges.insertions > 0 ||
                workspaceChanges.deletions > 0) ? (
                <span className="tabular-nums">
                  <span className="text-diff-added">
                    +{formatLineCount(workspaceChanges.insertions)}
                  </span>{" "}
                  <span className="text-diff-removed">
                    -{formatLineCount(workspaceChanges.deletions)}
                  </span>
                </span>
              ) : (
                "Changes"
              )}
            </ToolbarButton>
          )}
          <ToolbarButton
            label={running ? "Starting…" : "Run"}
            icon="Play"
            shortcut={runShortcut?.label}
            onClick={() => {
              if (running) return;
              setRunning(true);
              void runWorkspaceScript(
                { sdk, navigate, panel },
                threadId,
                chats.map((chat) => chat.id),
              )
                .catch((error: unknown) =>
                  toast.error(
                    error instanceof Error
                      ? `Could not run the workspace script: ${error.message}`
                      : "Could not run the workspace script.",
                  ),
                )
                .finally(() => setRunning(false));
            }}
          />
          <ToolbarButton
            label="Workspace inspector"
            icon="PanelRight"
            shortcut={inspectorShortcut?.label}
            onClick={() => panel.toggleTab({ tab: WORKSPACE_TAB_REFERENCE })}
          />
        </>
      }
    />
  );
}
