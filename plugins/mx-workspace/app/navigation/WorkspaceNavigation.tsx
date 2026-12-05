import { useEffect, type MouseEvent, type ReactNode } from "react";
import {
  experimental_SidebarNavigationIcon as SidebarNavigationIcon,
  experimental_useCommandShortcut as useCommandShortcut,
  experimental_usePluginId as usePluginId,
  experimental_useSidebarNavigation,
  experimental_useSidebarThreads as useSidebarThreads,
  useBbContext,
  type ExperimentalSidebarNavigationItem,
  type ExperimentalSidebarNavigationProps,
} from "@get-bb/plugin-sdk/app";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Icon } from "@/components/ui/icon";
import { COARSE_POINTER_ROW_HEIGHT_CLASS } from "@/components/ui/coarse-pointer-sizing";
import {
  SIDEBAR_ROW_BASE_CLASS,
  SIDEBAR_ROW_INTERACTIVE_STATE_CLASS,
  SIDEBAR_ROW_SELECTED_STATE_CLASS,
} from "@/components/ui/sidebar-row-classes";
import { cn } from "@/lib/utils";
import { openNewChatEnvironmentId } from "../new-chat/route.js";
import { moreMenuLabel, splitNavigationItems } from "./model.js";
import {
  NewWorkspacePreselect,
  NEW_WORKSPACE_COMMAND_ID,
  pickNewWorkspaceProject,
  setNewWorkspaceSource,
  useOpenNewWorkspace,
} from "./new-workspace.js";

const ROW_CLASS = cn(
  SIDEBAR_ROW_BASE_CLASS,
  COARSE_POINTER_ROW_HEIGHT_CLASS,
  SIDEBAR_ROW_INTERACTIVE_STATE_CLASS,
  "w-full gap-2 px-2 text-left text-sm text-sidebar-foreground outline-none focus-visible:ring-2 focus-visible:ring-sidebar-ring disabled:pointer-events-none disabled:opacity-50 [&_[data-icon-root]]:size-3.5 [&_[data-icon-root]]:shrink-0",
);

function opensInNewView(event: MouseEvent): boolean {
  return event.metaKey || event.ctrlKey;
}

interface RowShortcut {
  label: string;
  ariaKeyShortcuts: string;
}

function NavigationRow({
  icon,
  label,
  item,
  shortcut = item?.shortcut ?? null,
  onActivate,
}: {
  icon: ReactNode;
  label: string;
  item: ExperimentalSidebarNavigationItem | null;
  shortcut?: RowShortcut | null;
  onActivate(event: MouseEvent): void;
}) {
  return (
    <button
      type="button"
      data-mx-navigation-row={label}
      disabled={item?.isDisabled === true}
      aria-keyshortcuts={shortcut?.ariaKeyShortcuts}
      className={ROW_CLASS}
      onClick={onActivate}
    >
      {icon}
      <span className="min-w-0 flex-1 truncate">{label}</span>
      {shortcut === null ? null : (
        <span
          aria-hidden="true"
          className="shrink-0 text-2xs tabular-nums text-muted-foreground"
        >
          {shortcut.label}
        </span>
      )}
    </button>
  );
}

function MoreMenu({
  more,
  activeItemId,
}: {
  more: readonly ExperimentalSidebarNavigationItem[];
  activeItemId: string | null;
}) {
  const { actions } = experimental_useSidebarNavigation();
  const active = more.some((item) => item.id === activeItemId);
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          data-mx-navigation-row="More"
          aria-label={moreMenuLabel(more)}
          aria-current={active ? "page" : undefined}
          className={cn(
            ROW_CLASS,
            "data-[state=open]:bg-sidebar-accent",
            active && SIDEBAR_ROW_SELECTED_STATE_CLASS,
          )}
        >
          <Icon name="MoreHorizontal" aria-hidden="true" />
          <span className="min-w-0 flex-1 truncate">More</span>
          {more.some((item) => item.badge !== null) ? (
            <span
              aria-hidden="true"
              className="size-1.5 shrink-0 rounded-full bg-timeline-accent"
            />
          ) : null}
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        side="right"
        align="start"
        sideOffset={4}
        data-testid="mx-navigation-more-menu"
      >
        {more.map((item) => (
          <DropdownMenuItem
            key={item.id}
            disabled={item.isDisabled}
            onSelect={() => actions.activate(item.id, { target: "current" })}
          >
            <SidebarNavigationIcon icon={item.icon} />
            {item.label}
            {item.badge?.label ? (
              <span className="sr-only">, {item.badge.label}</span>
            ) : null}
          </DropdownMenuItem>
        ))}
        {more.length > 0 ? <DropdownMenuSeparator /> : null}
        <DropdownMenuItem onSelect={() => actions.openCustomize()}>
          <Icon name="SlidersHorizontal" aria-hidden="true" />
          Customize navigation
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function WorkspaceNavigation(
  _props: ExperimentalSidebarNavigationProps,
) {
  const { items, activeItemId, actions } = experimental_useSidebarNavigation();
  const { newWorkspace, search, more } = splitNavigationItems(items);
  const context = useBbContext();
  const pluginId = usePluginId();
  const { threads, projects } = useSidebarThreads();
  const openNewWorkspace = useOpenNewWorkspace();
  const untitledEnvironmentId = openNewChatEnvironmentId(
    context.experimental_pluginPanel,
    pluginId,
  );
  const currentProjectId =
    context.projectId ??
    (untitledEnvironmentId === null
      ? null
      : (threads.find(
          (thread) => thread.environment?.id === untitledEnvironmentId,
        )?.projectId ?? null));
  const commandShortcut = useCommandShortcut(NEW_WORKSPACE_COMMAND_ID);
  const newWorkspaceShortcut =
    commandShortcut === null
      ? null
      : {
          label: commandShortcut.label,
          ariaKeyShortcuts: commandShortcut.ariaKeyshortcuts,
        };
  useEffect(() => {
    setNewWorkspaceSource({ currentProjectId, threads, projects });
  }, [currentProjectId, threads, projects]);
  useEffect(() => () => setNewWorkspaceSource(null), []);
  const startNewWorkspace = (
    item: ExperimentalSidebarNavigationItem,
    event: MouseEvent,
  ) => {
    const projectId = opensInNewView(event)
      ? null
      : pickNewWorkspaceProject({ currentProjectId, threads, projects });
    if (projectId === null) {
      actions.activate(item.id, {
        target: opensInNewView(event) ? "tab" : "current",
      });
      return;
    }
    openNewWorkspace(projectId);
  };
  return (
    <>
      <NewWorkspacePreselect />
      <div
        data-testid="mx-workspace-navigation"
        className="flex shrink-0 flex-col gap-px px-2 pt-2 pb-1.5"
      >
        <NavigationRow
          label="Home"
          item={null}
          icon={<Icon name="Home" aria-hidden="true" />}
          onActivate={(event) =>
            actions.goHome({
              target: opensInNewView(event) ? "tab" : "current",
            })
          }
        />
        {newWorkspace === null ? null : (
          <NavigationRow
            label="New workspace"
            item={newWorkspace}
            shortcut={newWorkspaceShortcut}
            icon={<SidebarNavigationIcon icon={newWorkspace.icon} />}
            onActivate={(event) => startNewWorkspace(newWorkspace, event)}
          />
        )}
        {search === null ? null : (
          <NavigationRow
            label="Search"
            item={search}
            icon={<SidebarNavigationIcon icon={search.icon} />}
            onActivate={() =>
              actions.activate(search.id, { target: "current" })
            }
          />
        )}
        <MoreMenu more={more} activeItemId={activeItemId} />
      </div>
      <div
        aria-hidden="true"
        className="mx-2 mb-1.5 shrink-0 border-t border-sidebar-border"
      />
    </>
  );
}
