import { toast } from "sonner";
import {
  definePluginApp,
  experimental_useSidebarThreads as useSidebarThreads,
  ThreadTitle,
  type ExperimentalPageTitle,
  type ExperimentalThreadHeaderRowProps,
  type ExperimentalThreadTabProps,
  type PluginNavPanelProps,
  type PluginThreadListProps,
  useBbNavigate,
} from "@get-bb/plugin-sdk/app";
import { TooltipProvider } from "@/components/ui/tooltip";
import { forkToNewWorkspace, useForkable } from "./app/fork.js";
import { WorkspaceBreadcrumb } from "./app/header/WorkspaceBreadcrumb.js";
import { NewChatPage } from "./app/new-chat/NewChatPage.js";
import { requestNewChatFocus } from "./app/new-chat/focus.js";
import {
  environmentIdFromSubPath,
  NEW_CHAT_PANEL_PATH,
} from "./app/new-chat/route.js";
import { useLastActiveThreads } from "./app/sidebar/prefs.js";
import { WorkspacePanel } from "./app/inspector/WorkspacePanel.js";
import { WorkspaceNavigation } from "./app/navigation/WorkspaceNavigation.js";
import {
  NEW_WORKSPACE_COMMAND_ID,
  newWorkspaceCommandAvailable,
  runNewWorkspaceCommand,
} from "./app/navigation/new-workspace.js";
import { useWorkspaceLayout } from "./app/layout/preferences.js";
import { WORKSPACE_TAB_REFERENCE } from "./app/inspector/tab.js";
import { runSetupScript, runWorkspaceScript } from "./app/scripts/run.js";
import { WorkspaceSidebar } from "./app/sidebar/WorkspaceSidebar.js";
import { TabStrip, WorkspaceTabs } from "./app/tabs/WorkspaceTabs.js";
import { findWorkspace } from "./app/workspace.js";

function WorkspaceThreadList(props: PluginThreadListProps) {
  return (
    <TooltipProvider>
      <WorkspaceSidebar {...props} />
    </TooltipProvider>
  );
}

function WorkspaceTabStrip(props: ExperimentalThreadHeaderRowProps) {
  const layout = useWorkspaceLayout();
  if (!layout.workspaces || layout.tabsInHeaderTitle) return null;
  return (
    <TooltipProvider>
      <WorkspaceTabs {...props} variant="row" />
    </TooltipProvider>
  );
}

function WorkspaceHeaderTitle(props: ExperimentalThreadHeaderRowProps) {
  const layout = useWorkspaceLayout();
  const breadcrumb = (
    <WorkspaceBreadcrumb
      threadId={props.threadId}
      projectId={props.projectId}
      environmentId={props.environment?.id ?? null}
      compact={layout.workspaces}
    />
  );
  if (layout.workspaces) {
    return (
      <TooltipProvider>
        <WorkspaceTabs {...props} variant="header" leading={breadcrumb} />
      </TooltipProvider>
    );
  }
  if (layout.headerTitlePinned) return breadcrumb;
  return <ThreadTitle threadId={props.threadId} />;
}

function WorkspaceNewChatPage(props: PluginNavPanelProps) {
  return (
    <TooltipProvider>
      <NewChatPage {...props} />
    </TooltipProvider>
  );
}

function NewChatHeaderTitle({ subPath }: PluginNavPanelProps) {
  const environmentId = environmentIdFromSubPath(subPath);
  const { threads, projects } = useSidebarThreads();
  const navigate = useBbNavigate();
  const lastActive = useLastActiveThreads();
  const workspace =
    environmentId === null
      ? null
      : findWorkspace(threads, projects, environmentId, null);
  if (workspace === null) return <span className="text-sm">New chat</span>;
  const closeUntitled = () => {
    const remembered = lastActive[`env:${workspace.environmentId}`];
    const target =
      workspace.chats.find((chat) => chat.id === remembered) ??
      workspace.chats.at(-1);
    if (target !== undefined) navigate.toThread(target.id);
  };
  return (
    <TooltipProvider>
      <TabStrip
        variant="header"
        chats={workspace.chats}
        activeThreadId={null}
        untitled={true}
        onNewChat={requestNewChatFocus}
        onCloseUntitled={closeUntitled}
        leading={
          <WorkspaceBreadcrumb
            threadId={null}
            projectId={workspace.projectId}
            environmentId={workspace.environmentId}
            compact={true}
          />
        }
      />
    </TooltipProvider>
  );
}

function useNewChatPageTitle({
  subPath,
}: PluginNavPanelProps): ExperimentalPageTitle | null {
  const environmentId = environmentIdFromSubPath(subPath);
  const { threads, projects } = useSidebarThreads();
  const workspace =
    environmentId === null
      ? null
      : findWorkspace(threads, projects, environmentId, null);
  if (workspace === null) return null;
  return {
    breadcrumbs: [{ label: workspace.projectName }, { label: workspace.label }],
    windowTitle: `New chat · ${workspace.label}`,
  };
}

function WorkspaceInspectorTab(props: ExperimentalThreadTabProps) {
  return (
    <TooltipProvider>
      <WorkspacePanel {...props} />
    </TooltipProvider>
  );
}

function useWorkspaceTabVisible({
  environment,
}: ExperimentalThreadTabProps): boolean {
  return environment !== null;
}

function reportFailure(action: string, error: unknown): void {
  toast.error(
    error instanceof Error ? `${action}: ${error.message}` : `${action}.`,
  );
}

export default definePluginApp((app) => {
  app.slots.experimental_threadList({
    id: "workspaces",
    title: "Workspaces",
    description:
      "Projects with one row per workspace (the chats that share a worktree), with status, branch, pull request and line changes.",
    component: WorkspaceThreadList,
  });
  app.slots.experimental_sidebarNavigation({
    id: "navigation",
    title: "Workspaces",
    description:
      "Home, New workspace and Search above the list, everything else under More",
    placement: "list",
    component: WorkspaceNavigation,
  });
  app.slots.experimental_threadHeaderRow({
    id: "workspace-tabs",
    component: WorkspaceTabStrip,
  });
  app.slots.experimental_threadHeaderTitle({
    id: "workspace-breadcrumb",
    component: WorkspaceHeaderTitle,
  });
  app.slots.navPanel({
    id: "new-chat",
    title: "New chat",
    icon: "MessageSquarePlus",
    path: NEW_CHAT_PANEL_PATH,
    component: WorkspaceNewChatPage,
    experimental_headerTitle: NewChatHeaderTitle,
    experimental_hideFromNavigation: true,
    experimental_usePageTitle: useNewChatPageTitle,
  });
  app.slots.messageAction({
    id: "fork-to-new-workspace",
    title: "Fork to new workspace",
    icon: "FolderGit",
    experimental_useData: useForkable,
    experimental_item: (input) =>
      input.message.role === "assistant" &&
      input.composer !== null &&
      input.data
        ? {
            label: "Fork to new workspace",
            async run() {
              await forkToNewWorkspace(input).catch((error: unknown) =>
                reportFailure("Could not fork to a new workspace", error),
              );
            },
          }
        : null,
  });
  app.slots.experimental_tab({
    ...WORKSPACE_TAB_REFERENCE,
    title: "Workspace",
    icon: "FolderGit",
    tooltip: "Changes, run output, setup and ports for this workspace",
    layout: "flush",
    component: WorkspaceInspectorTab,
    useVisible: useWorkspaceTabVisible,
  });
  app.commands.register({
    id: NEW_WORKSPACE_COMMAND_ID,
    title: "New workspace",
    defaultShortcut: { key: "n", mod: true },
    isAvailable: () => newWorkspaceCommandAvailable(),
    run(context) {
      runNewWorkspaceCommand(context.navigate, context.projectId);
    },
  });
  app.commands.register({
    id: "inspector",
    title: "Toggle workspace inspector",
    isAvailable: (context) => context.threadId !== null,
    run(context) {
      context.panel.toggleTab({ tab: WORKSPACE_TAB_REFERENCE });
    },
  });
  app.commands.register({
    id: "setup",
    title: "Run workspace setup script",
    isAvailable: (context) => context.threadId !== null,
    async run(context) {
      if (context.threadId === null) return;
      await runSetupScript(context, context.threadId).catch((error: unknown) =>
        reportFailure("Could not run the setup script", error),
      );
    },
  });
  app.commands.register({
    id: "run",
    title: "Run workspace script",
    defaultShortcut: { key: "r", mod: true, alt: true },
    isAvailable: (context) => context.threadId !== null,
    async run(context) {
      if (context.threadId === null) return;
      await runWorkspaceScript(context, context.threadId).catch(
        (error: unknown) =>
          reportFailure("Could not run the workspace script", error),
      );
    },
  });
});
