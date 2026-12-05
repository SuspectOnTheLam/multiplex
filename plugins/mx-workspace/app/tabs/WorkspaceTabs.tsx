import {
  createContext,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
  type WheelEvent,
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
import {
  observeSharedResize,
  settleAfterSharedResizeWrites,
} from "@/lib/shared-resize-observer";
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
  "min-w-24 text-foreground after:pointer-events-none after:absolute after:inset-x-2 after:bottom-0 after:h-0.5 after:rounded-full after:bg-timeline-accent";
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

function ChangesLabel({
  changes,
}: {
  changes: { insertions: number; deletions: number } | undefined;
}) {
  const compact = useStripCompact();
  if (compact) return null;
  if (
    changes === undefined ||
    (changes.insertions <= 0 && changes.deletions <= 0)
  ) {
    return "Changes";
  }
  return (
    <span className="tabular-nums">
      {changes.insertions > 0 ? (
        <span className="text-diff-added">
          +{formatLineCount(changes.insertions)}
        </span>
      ) : null}
      {changes.insertions > 0 && changes.deletions > 0 ? " " : null}
      {changes.deletions > 0 ? (
        <span className="text-diff-removed">
          -{formatLineCount(changes.deletions)}
        </span>
      ) : null}
    </span>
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

const TAB_ROW_MIN_PX = 104;
const NEW_CHAT_PX = 32;
const LEADING_MIN_PX = 96;
const AVATAR_MIN_PX = 32;

type StripFit = "full" | "compact" | "tight";

const StripCompactContext = createContext(false);

export function useStripCompact(): boolean {
  return useContext(StripCompactContext);
}

function availableWidth(strip: HTMLElement, variant: TabStripVariant): number {
  if (variant === "row") return strip.clientWidth;
  let child: HTMLElement = strip;
  let node = strip.parentElement;
  for (let depth = 0; node !== null && depth < 8; depth += 1) {
    if (Number.parseFloat(getComputedStyle(node).flexGrow) > 0) {
      return node.clientWidth - child.offsetWidth + strip.offsetWidth;
    }
    child = node;
    node = node.parentElement;
  }
  return strip.parentElement?.clientWidth ?? strip.clientWidth;
}

function growingAncestor(strip: HTMLElement): HTMLElement | null {
  let node = strip.parentElement;
  for (let depth = 0; node !== null && depth < 8; depth += 1) {
    if (Number.parseFloat(getComputedStyle(node).flexGrow) > 0) return node;
    node = node.parentElement;
  }
  return null;
}

export function revealTab(row: HTMLElement, tab: HTMLElement): void {
  const rowBox = row.getBoundingClientRect();
  const tabBox = tab.getBoundingClientRect();
  if (tabBox.left < rowBox.left) {
    row.scrollLeft -= rowBox.left - tabBox.left;
  } else if (tabBox.right > rowBox.right) {
    row.scrollLeft += Math.min(
      tabBox.right - rowBox.right,
      tabBox.left - rowBox.left,
    );
  }
}

interface RowOverflow {
  start: boolean;
  end: boolean;
}

function useStripFit(args: {
  strip: RefObject<HTMLDivElement | null>;
  row: RefObject<HTMLDivElement | null>;
  trailing: RefObject<HTMLDivElement | null>;
  selectedKey: string | null;
  variant: TabStripVariant;
  layoutKey: string;
}): { fit: StripFit; overflow: RowOverflow } {
  const [fit, setFit] = useState<StripFit>("full");
  const [overflow, setOverflow] = useState<RowOverflow>({
    start: false,
    end: false,
  });
  const fitRef = useRef<StripFit>("full");
  const trailingWidth = useRef({ full: 0, compact: 0 });
  const { strip: stripRef, row: rowRef, trailing: trailingRef } = args;
  const { selectedKey, variant, layoutKey } = args;

  useLayoutEffect(() => {
    const strip = stripRef.current;
    const row = rowRef.current;
    if (strip === null || row === null) return;
    const measureOverflow = () => {
      const start = row.scrollLeft > 1;
      const end = row.scrollLeft + row.clientWidth < row.scrollWidth - 1;
      setOverflow((previous) =>
        previous.start === start && previous.end === end
          ? previous
          : { start, end },
      );
    };
    const readFit = (): StripFit => {
      const trailing = trailingRef.current;
      if (trailing !== null) {
        if (fitRef.current === "full") {
          trailingWidth.current.full = trailing.offsetWidth;
        } else {
          trailingWidth.current.compact = trailing.offsetWidth;
        }
      }
      const available = availableWidth(strip, variant);
      const tabsNeed = TAB_ROW_MIN_PX + NEW_CHAT_PX;
      const tabsWant = Math.max(row.scrollWidth, TAB_ROW_MIN_PX) + NEW_CHAT_PX;
      if (
        available <= 0 ||
        available >= LEADING_MIN_PX + tabsWant + trailingWidth.current.full
      ) {
        return "full";
      }
      return trailingWidth.current.compact > 0 &&
        available < AVATAR_MIN_PX + tabsNeed + trailingWidth.current.compact
        ? "tight"
        : "compact";
    };
    const settle = () => {
      const selected =
        selectedKey === null
          ? null
          : ([...row.querySelectorAll<HTMLElement>("[data-mx-tab-key]")].find(
              (tab) => tab.getAttribute("data-mx-tab-key") === selectedKey,
            ) ?? null);
      const wrapper = selected?.parentElement ?? null;
      if (wrapper !== null) revealTab(row, wrapper);
      measureOverflow();
    };
    const applyFit = (next: StripFit) => {
      if (next !== fitRef.current) {
        fitRef.current = next;
        setFit(next);
      }
      settleAfterSharedResizeWrites(settle);
    };
    applyFit(readFit());
    row.addEventListener("scroll", measureOverflow, { passive: true });
    const grow = variant === "header" ? growingAncestor(strip) : null;
    const targets: Element[] = [strip, row];
    if (trailingRef.current !== null) targets.push(trailingRef.current);
    if (grow !== null) targets.push(grow);
    const stop = observeSharedResize(targets, {
      read: readFit,
      write: applyFit,
    });
    return () => {
      stop();
      row.removeEventListener("scroll", measureOverflow);
    };
  }, [layoutKey, rowRef, selectedKey, stripRef, trailingRef, variant]);

  return { fit, overflow };
}

const EDGE_FADE_PX = 16;

function overflowMask(overflow: RowOverflow): string | undefined {
  if (!overflow.start && !overflow.end) return undefined;
  const start = overflow.start
    ? `transparent 0, #000 ${EDGE_FADE_PX}px`
    : "#000 0";
  const end = overflow.end
    ? `#000 calc(100% - ${EDGE_FADE_PX}px), transparent 100%`
    : "#000 100%";
  return `linear-gradient(to right, ${start}, ${end})`;
}

function scrollRowWithWheel(event: WheelEvent<HTMLDivElement>): void {
  const row = event.currentTarget;
  if (row.scrollWidth <= row.clientWidth) return;
  if (Math.abs(event.deltaY) <= Math.abs(event.deltaX)) return;
  row.scrollLeft += event.deltaY;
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
  const stripRef = useRef<HTMLDivElement>(null);
  const rowRef = useRef<HTMLDivElement>(null);
  const trailingRef = useRef<HTMLDivElement>(null);
  const { fit, overflow } = useStripFit({
    strip: stripRef,
    row: rowRef,
    trailing: trailingRef,
    selectedKey,
    variant,
    layoutKey: keys.join(" "),
  });
  const mask = overflowMask(overflow);
  const compact = fit !== "full";
  return (
    <StripCompactContext.Provider value={compact}>
      <div
        ref={stripRef}
        data-mx-workspace-tabs={variant}
        data-fit={fit}
        className={cn(
          "flex shrink-0 items-stretch overflow-hidden",
          compact ? "gap-0.5" : "gap-1",
          STRIP_CLASS[variant],
        )}
      >
        {leading === undefined ? null : (
          <div
            className={cn(
              "flex items-center overflow-hidden",
              fit === "tight"
                ? "sr-only"
                : compact
                  ? "min-w-24 shrink-[1000000] pr-0"
                  : "min-w-0 shrink-[1000000] pr-2",
            )}
          >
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
          ref={rowRef}
          data-mx-workspace-tab-row=""
          data-overflow-start={overflow.start ? "" : undefined}
          data-overflow-end={overflow.end ? "" : undefined}
          className={cn(
            "flex shrink items-stretch gap-0.5 overflow-x-auto [scrollbar-width:none]",
            keys.length > 1 ? "min-w-26" : "min-w-16",
          )}
          style={
            mask === undefined
              ? undefined
              : { maskImage: mask, WebkitMaskImage: mask }
          }
          onKeyDown={handleTabKeyDown}
          onWheel={scrollRowWithWheel}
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
                  closable && onCloseUntitled !== undefined
                    ? "Delete"
                    : undefined
                }
                data-mx-tab-key={UNTITLED_KEY}
                tabIndex={0}
                className={cn(
                  TAB_BODY_CLASS,
                  closable && onCloseUntitled !== undefined
                    ? "pr-1.5"
                    : "pr-2.5",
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
          <div
            ref={trailingRef}
            className={cn(
              "ml-auto flex shrink-0 items-center gap-0.5",
              compact ? "pl-1" : "pl-2",
            )}
          >
            {trailing}
          </div>
        )}
      </div>
    </StripCompactContext.Provider>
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
  const changeCountsText =
    workspaceChanges === undefined
      ? ""
      : lineCountText(workspaceChanges.insertions, workspaceChanges.deletions);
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
                changeCountsText === ""
                  ? "All changes"
                  : `All changes ${changeCountsText}`
              }
              icon="GitBranch"
              onClick={() => panel.selectTab(diffTabKey)}
            >
              <ChangesLabel changes={workspaceChanges} />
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
