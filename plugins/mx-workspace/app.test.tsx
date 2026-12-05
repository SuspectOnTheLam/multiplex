// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  loadPluginApp,
  renderSlot,
  type PluginSdkTestFakes,
} from "@get-bb/plugin-sdk/testing/app";
import type { ComponentType } from "react";
import type {
  ExperimentalEnvironmentState,
  ExperimentalThreadTabProps,
  PluginNavPanelProps,
  PluginSidebarProject,
  PluginThreadListProps,
} from "@get-bb/plugin-sdk/app";
import { resetLayoutPreferencesForTest } from "./app/layout/preferences.js";
import { revealTab } from "./app/tabs/WorkspaceTabs.js";
import { workspaceRowLabel } from "./app/sidebar/model.js";
import { testThread } from "./app/testing/thread.js";
import { workspaceRpcContract } from "./contract.js";

const app = await loadPluginApp(() => import("./app"));

afterEach(cleanup);

const projects: PluginSidebarProject[] = [
  {
    id: "p1",
    name: "multiplex",
    isPersonal: false,
    href: "/projects/p1",
    settingsHref: "/projects/p1/settings",
  },
];

function encode(text: string): string {
  return btoa(text);
}

function readyEnvironment(): ExperimentalEnvironmentState {
  return {
    status: "ready",
    environment: {
      id: "env-a",
      name: null,
      projectId: "p1",
      hostId: "host-1",
      path: "/w/env-a",
      additionalPaths: [],
      isGitRepo: true,
      isWorktree: true,
      branchName: "bb/sidebar-polish-thr_abc",
      baseBranch: "main",
      defaultBranch: "main",
      mergeBaseBranch: "main",
      status: "ready",
      statusMessage: null,
      environmentProviderId: "git-worktree",
      lifecycle: { phase: "active", retireAt: null, teardown: null },
      hostLifecycle: "active",
      environmentProviderSelection: null,
      environmentProviderInstanceKey: null,
      managed: true,
      heldBy: null,
      workspaceProvisionType: "managed-worktree",
      createdAt: 0,
      updatedAt: 0,
      label: "Working locally",
      host: null,
    },
  } as unknown as ExperimentalEnvironmentState;
}

describe("registrations", () => {
  it("registers the Workspaces thread list, header, inspector tab and commands", () => {
    expect(app.threadLists.map((entry) => [entry.id, entry.title])).toEqual([
      ["workspaces", "Workspaces"],
    ]);
    expect(app.threadHeaderRows.map((entry) => entry.id)).toEqual([
      "workspace-tabs",
    ]);
    expect(app.threadHeaderTitles.map((entry) => entry.id)).toEqual([
      "workspace-breadcrumb",
    ]);
    expect(app.tabs.map((entry) => [entry.id, entry.title])).toEqual([
      ["workspace", "Workspace"],
    ]);
    expect(app.navPanels.map((entry) => entry.path)).toEqual(["new"]);
    const commands = new Map(app.commands.map((entry) => [entry.id, entry]));
    expect(commands.get("run")?.defaultShortcut).toMatchObject({
      key: "r",
      mod: true,
      alt: true,
    });
    expect([...commands.keys()].sort()).toEqual([
      "inspector",
      "new-workspace",
      "run",
      "setup",
    ]);
    expect(
      app.experimentalSidebarNavigations.map((entry) => [
        entry.id,
        entry.placement,
      ]),
    ).toEqual([["navigation", "list"]]);
  });

  it("never names another product in its user-visible copy", () => {
    const copy = JSON.stringify([
      app.threadLists.map((entry) => [entry.title, entry.description]),
      app.tabs.map((entry) => [entry.title, entry.tooltip]),
      app.commands.map((entry) => entry.title),
      app.messageActions.map((entry) => entry.title),
    ]);
    expect(copy.toLowerCase()).not.toContain("conductor");
  });
});

describe("header", () => {
  const title = app.threadHeaderTitles[0];
  const row = app.threadHeaderRows[0];
  const newChat = app.navPanels[0];
  if (title === undefined || row === undefined || newChat === undefined) {
    throw new Error("missing header slots");
  }
  const headerProps = {
    threadId: "t1",
    projectId: "p1",
    environment: { id: "env-a" },
  };
  const sidebarThreads = {
    status: "ready" as const,
    threads: [
      testThread("t1", { environmentId: "env-a", createdAt: 0 }),
      testThread("t2", { environmentId: "env-a", createdAt: 1 }),
    ],
    projects,
  };

  function layoutSdk(
    threadList: string,
    headerTitle = "__automatic__",
  ): PluginSdkTestFakes {
    return {
      system: {
        uiPreferences: {
          list: async () => ({
            preferences: {
              "sidebar.threadListProvider": { revision: 1, value: threadList },
              "threadHeader.titleProvider": { revision: 1, value: headerTitle },
            },
          }),
        },
      },
    } as unknown as PluginSdkTestFakes;
  }

  afterEach(() => {
    resetLayoutPreferencesForTest();
    globalThis.localStorage?.clear();
  });

  it("puts the workspace and its chat tabs in one header strip, each tab named by its chat", async () => {
    renderSlot(title, headerProps, {
      pluginId: "mx-workspace",
      sdk: layoutSdk("mx-workspace/workspaces"),
      sidebarThreads,
    });
    const strip = await screen.findByRole("tablist", {
      name: "Chats in this workspace",
    });
    expect(
      strip
        .closest("[data-mx-workspace-tabs]")
        ?.getAttribute("data-mx-workspace-tabs"),
    ).toBe("header");
    expect(
      screen.getByRole("tab", { name: "t1", selected: true }),
    ).toBeTruthy();
    expect(
      screen.getByRole("tab", { name: "t2", selected: false }),
    ).toBeTruthy();
    expect(
      document.querySelector("[data-mx-workspace-breadcrumb]"),
    ).not.toBeNull();
  });

  it("lets the workspace name take a shortfall whole so no tab title loses a fraction of a pixel", async () => {
    renderSlot(title, headerProps, {
      pluginId: "mx-workspace",
      sdk: layoutSdk("mx-workspace/workspaces"),
      sidebarThreads,
    });
    await screen.findByRole("tablist", { name: "Chats in this workspace" });
    const strip = document.querySelector("[data-mx-workspace-tabs]");
    const leading = strip?.firstElementChild;
    expect(
      leading?.querySelector("[data-mx-workspace-breadcrumb]"),
    ).not.toBeNull();
    const factor = Number(
      /(?:^|\s)shrink-\[(\d+)\](?:\s|$)/u.exec(leading?.className ?? "")?.[1],
    );
    const nameWidth = 96;
    const tabRowWidth = 6000;
    const layoutUnit = 1 / 64;
    const tabRowShare =
      (nameWidth * tabRowWidth) / (factor * nameWidth + tabRowWidth);
    expect(tabRowShare).toBeLessThan(layoutUnit);
  });

  it("leaves no second row while the tabs sit in the header", async () => {
    const view = renderSlot(row, headerProps, {
      pluginId: "mx-workspace",
      sdk: layoutSdk("mx-workspace/workspaces"),
      sidebarThreads,
    });
    await act(async () => {});
    expect(view.container.querySelector("[data-mx-workspace-tabs]")).toBeNull();
  });

  it("gives the tabs their own row when another header title is chosen", async () => {
    renderSlot(row, headerProps, {
      pluginId: "mx-workspace",
      sdk: layoutSdk("mx-workspace/workspaces", "__builtin__"),
      sidebarThreads,
    });
    const strip = await screen.findByRole("tablist");
    await waitFor(() =>
      expect(
        strip
          .closest("[data-mx-workspace-tabs]")
          ?.getAttribute("data-mx-workspace-tabs"),
      ).toBe("row"),
    );
  });

  it("gives back bb's header when bb's thread list is chosen in Settings", async () => {
    const titleView = renderSlot(title, headerProps, {
      pluginId: "mx-workspace",
      sdk: layoutSdk("thread-list/thread-list"),
      sidebarThreads,
    });
    await waitFor(() => expect(screen.queryByRole("tablist")).toBeNull());
    expect(titleView.container.textContent).toBe("t1");
    expect(
      titleView.container.querySelector("[data-mx-workspace-breadcrumb]"),
    ).toBeNull();
    const rowView = renderSlot(row, headerProps, {
      pluginId: "mx-workspace",
      sdk: layoutSdk("thread-list/thread-list"),
      sidebarThreads,
    });
    await act(async () => {});
    expect(
      rowView.container.querySelector("[data-mx-workspace-tabs]"),
    ).toBeNull();
  });

  it("shows a focusable Untitled tab in the new-chat page's header", async () => {
    const headerTitle = newChat.experimental_headerTitle;
    if (headerTitle === undefined) throw new Error("missing new chat header");
    renderSlot(
      { component: headerTitle },
      { subPath: "env-a" } as PluginNavPanelProps,
      { pluginId: "mx-workspace", sidebarThreads },
    );
    const untitled = screen.getByRole("tab", { name: "Untitled" });
    expect(untitled.getAttribute("aria-selected")).toBe("true");
    expect(untitled.tabIndex).toBe(0);
    expect(
      screen.getByRole("tab", { name: "t1", selected: false }),
    ).toBeTruthy();
  });

  it("draws only the line counts its name spells out on the changes button", async () => {
    const diffTab = {
      open: true,
      selectedKey: "diff-1",
      tabs: [
        {
          key: "diff-1",
          title: "Diff",
          status: null,
          closable: false,
          detail: {
            kind: "plugin",
            pluginId: "bb--git",
            tab: { id: "diff" },
          },
        },
      ],
    } as unknown as NonNullable<
      Parameters<typeof renderSlot>[2]
    >["experimental_panelTabs"];
    const gitStatus = (insertions: number, deletions: number) => () => ({
      "env-a": {
        outcome: "available",
        workspace: {
          allChanges: { insertions, deletions },
          branch: { currentBranch: "bb/settings-dark" },
          mergeBase: null,
        },
      },
    });
    const insertionsOnly = renderSlot(title, headerProps, {
      pluginId: "mx-workspace",
      sdk: layoutSdk("mx-workspace/workspaces"),
      sidebarThreads,
      experimental_panelTabs: diffTab,
      rpc: { status: gitStatus(2, 0) },
    });
    const button = await screen.findByRole("button", {
      name: "All changes +2",
    });
    expect(button.textContent).toBe("+2");
    expect(button.querySelector(".text-diff-removed")).toBeNull();
    insertionsOnly.unmount();

    renderSlot(title, headerProps, {
      pluginId: "mx-workspace",
      sdk: layoutSdk("mx-workspace/workspaces"),
      sidebarThreads,
      experimental_panelTabs: diffTab,
      rpc: { status: gitStatus(0, 1200) },
    });
    const deletionsOnly = await screen.findByRole("button", {
      name: "All changes -1.2k",
    });
    expect(deletionsOnly.textContent).toBe("-1.2k");
  });
});

describe("tab strip accessibility", () => {
  const newChat = app.navPanels[0];
  const headerTitle = newChat?.experimental_headerTitle;
  if (headerTitle === undefined) throw new Error("missing new chat header");
  const sidebarThreads = {
    status: "ready" as const,
    threads: [
      testThread("t1", { environmentId: "env-a", createdAt: 0 }),
      testThread("t2", { environmentId: "env-a", createdAt: 1 }),
    ],
    projects,
  };

  it("owns only tabs: close and New chat buttons sit outside the tab list", () => {
    renderSlot(
      { component: headerTitle },
      { subPath: "env-a" } as PluginNavPanelProps,
      { pluginId: "mx-workspace", sidebarThreads },
    );
    const list = screen.getByRole("tablist", {
      name: "Chats in this workspace",
    });
    const owned = (list.getAttribute("aria-owns") ?? "")
      .split(" ")
      .map((id) => document.getElementById(id));
    expect(owned.map((element) => element?.getAttribute("role"))).toEqual([
      "tab",
      "tab",
      "tab",
    ]);
    expect(list.childElementCount).toBe(0);
    for (const tab of screen.getAllByRole("tab")) {
      expect(tab.querySelector("button, a[href]:not([role='tab'])")).toBeNull();
    }
    const close = screen.getByRole("button", { name: "Close Untitled" });
    expect(close.closest("[role='tab']")).toBeNull();
    expect(close.tabIndex).toBe(-1);
    expect(
      screen
        .getByRole("button", { name: "New chat in this workspace" })
        .closest("[role='tablist'], [role='tab']"),
    ).toBeNull();
  });

  it("moves between tabs with the arrow keys, Home and End, and closes with Delete", () => {
    const view = renderSlot(
      { component: headerTitle },
      { subPath: "env-a" } as PluginNavPanelProps,
      { pluginId: "mx-workspace", sidebarThreads },
    );
    const untitled = screen.getByRole("tab", { name: "Untitled" });
    const first = screen.getByRole("tab", { name: "t1" });
    const second = screen.getByRole("tab", { name: "t2" });
    expect([first.tabIndex, second.tabIndex, untitled.tabIndex]).toEqual([
      -1, -1, 0,
    ]);
    expect(untitled.getAttribute("aria-keyshortcuts")).toBe("Delete");
    untitled.focus();
    fireEvent.keyDown(untitled, { key: "Home" });
    expect(document.activeElement).toBe(first);
    fireEvent.keyDown(first, { key: "ArrowRight" });
    expect(document.activeElement).toBe(second);
    fireEvent.keyDown(second, { key: "End" });
    expect(document.activeElement).toBe(untitled);
    fireEvent.keyDown(untitled, { key: "ArrowRight" });
    expect(document.activeElement).toBe(first);
    fireEvent.keyDown(first, { key: "ArrowLeft" });
    expect(document.activeElement).toBe(untitled);
    fireEvent.keyDown(untitled, { key: "Delete" });
    expect(view.inspection.navigateCalls).toMatchObject([
      { method: "toThread", threadId: "t2" },
    ]);
  });

  it("keeps room for the selected tab before the workspace name", () => {
    renderSlot(
      { component: headerTitle },
      { subPath: "env-a" } as PluginNavPanelProps,
      { pluginId: "mx-workspace", sidebarThreads },
    );
    const row = document.querySelector(
      "[data-mx-workspace-tab-row]",
    ) as HTMLElement;
    expect(row.className).toContain("min-w-26");
    expect(row.className).not.toContain("min-w-0");
  });

  it("scrolls only the tab row to show a clipped tab", () => {
    const row = document.createElement("div");
    const tab = document.createElement("div");
    const box = (left: number, width: number) =>
      ({ left, right: left + width, width }) as DOMRect;
    row.getBoundingClientRect = () => box(100, 120);
    tab.getBoundingClientRect = () => box(260, 90);
    row.scrollLeft = 0;
    revealTab(row, tab);
    expect(row.scrollLeft).toBe(130);
    tab.getBoundingClientRect = () => box(60, 90);
    row.scrollLeft = 200;
    revealTab(row, tab);
    expect(row.scrollLeft).toBe(160);
  });

  it("lets a tab take its title's width and only shrink when the strip is full", () => {
    renderSlot(
      { component: headerTitle },
      { subPath: "env-a" } as PluginNavPanelProps,
      { pluginId: "mx-workspace", sidebarThreads },
    );
    const wrapper = document.querySelector(
      "[data-mx-workspace-tab='t1']",
    ) as HTMLElement;
    expect(wrapper.className).toContain("shrink");
    expect(wrapper.className).toContain("max-w-60");
    expect(wrapper.className).not.toMatch(/(^|\s)(w-\d|max-w-44|flex-1)/);
  });
});

describe("sidebar", () => {
  const threadList = app.threadLists[0];
  if (threadList === undefined) throw new Error("missing thread list");
  const props: PluginThreadListProps = {
    activeThreadId: "t1",
    activeProjectId: "p1",
    onNavigate: () => {},
  } as PluginThreadListProps;

  it("lists projects and workspaces with tone, age and line counts", () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(10 * 60 * 60_000);
    try {
      const working = {
        ...testThread("t2", { environmentId: "env-b", createdAt: 5 }),
        runtimeStatus: "active" as const,
        indicator: "runtime" as const,
      };
      const unread = {
        ...testThread("t3", { environmentId: "env-c", createdAt: 4 }),
        isUnread: true,
      };
      renderSlot(threadList, props, {
        sidebarThreads: {
          status: "ready",
          threads: [
            testThread("t1", { environmentId: "env-a", createdAt: 0 }),
            working,
            unread,
          ],
          projects,
        },
      });
      const nav = screen.getByRole("navigation", { name: "Workspaces" });
      expect(nav.textContent).toContain("multiplex");
      const rows = [...nav.querySelectorAll("[data-mx-workspace]")];
      expect(rows.map((row) => row.getAttribute("data-mx-workspace"))).toEqual([
        "env:env-b",
        "env:env-c",
        "env:env-a",
      ]);
      expect(rows.map((row) => row.getAttribute("data-tone"))).toEqual([
        "working",
        "unread",
        "idle",
      ]);
      expect(rows[2]?.getAttribute("data-active")).toBe("true");
      expect(rows[2]?.textContent).toContain("10h");
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows a failed workspace in red, bold only while unread", () => {
    const failedUnread = {
      ...testThread("t2", { environmentId: "env-b", createdAt: 5 }),
      status: "error" as const,
      isUnread: true,
    };
    const failedRead = {
      ...testThread("t3", { environmentId: "env-c", createdAt: 4 }),
      status: "error" as const,
    };
    const succeeded = {
      ...testThread("t4", { environmentId: "env-d", createdAt: 3 }),
      isUnread: true,
    };
    renderSlot(threadList, props, {
      sidebarThreads: {
        status: "ready",
        threads: [failedUnread, failedRead, succeeded],
        projects,
      },
    });
    const nav = screen.getByRole("navigation", { name: "Workspaces" });
    const row = (key: string) =>
      nav.querySelector(`[data-mx-workspace="${key}"]`) as HTMLElement;
    for (const key of ["env:env-b", "env:env-c"]) {
      expect(row(key).getAttribute("data-tone")).toBe("failed");
      expect(
        row(key).querySelector("[data-mx-workspace-failed]"),
      ).not.toBeNull();
      expect(
        row(key).querySelector('[data-mx-workspace-tone="failed"]')?.className,
      ).toContain("bg-destructive");
    }
    expect(
      row("env:env-b").querySelector("[data-mx-workspace-title]")?.className,
    ).toContain("font-semibold");
    expect(
      row("env:env-c").querySelector("[data-mx-workspace-title]")?.className,
    ).not.toContain("font-semibold");
    expect(
      row("env:env-c").querySelector("a")?.getAttribute("aria-label"),
    ).toContain("Last turn failed");
    expect(row("env:env-d").getAttribute("data-tone")).toBe("unread");
    expect(
      row("env:env-d").querySelector("[data-mx-workspace-failed]"),
    ).toBeNull();
  });

  it("names each row in full and hides its visual fragments", () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(3 * 60 * 60_000);
    try {
      const long = {
        ...testThread("t1", {
          environmentId: "env-a",
          branchName: "feature/long",
          createdAt: 0,
        }),
        displayTitle: "Make the checkout page remember the last used address",
      };
      renderSlot(threadList, props, {
        sidebarThreads: {
          status: "ready",
          threads: [
            long,
            testThread("t2", { environmentId: "env-a", createdAt: 1 }),
          ],
          projects,
        },
      });
      const nav = screen.getByRole("navigation", { name: "Workspaces" });
      const row = nav.querySelector('[data-mx-workspace="env:env-a"]');
      const link = row?.querySelector("a") as HTMLElement;
      expect(link.getAttribute("aria-label")).toBe(
        "Make the checkout page remember the last used address, branch feature/long, 2 chats, active 3 hours ago",
      );
      const title = row?.querySelector("[data-mx-workspace-title]");
      expect(title?.closest("[aria-hidden='true']")).not.toBeNull();
      expect(
        screen
          .queryByText("2", { selector: "span" })
          ?.closest("[aria-hidden='true']"),
      ).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("spells out line counts in the row's name", () => {
    expect(
      workspaceRowLabel({
        title: "Add cart totals",
        branchName: "bb/cart",
        statusLabel: "Last turn failed",
        pullRequestLabel: "Pull request open: #12",
        chatCount: 1,
        insertions: 3100,
        deletions: 1,
        lastActivityAt: 0,
        now: 0,
      }),
    ).toBe(
      "Add cart totals, branch bb/cart, Last turn failed, Pull request open: #12, 3.1k lines added, 1 line removed",
    );
  });

  it("draws section labels at full secondary strength", () => {
    renderSlot(threadList, props, {
      sidebarThreads: {
        status: "ready",
        threads: [
          {
            ...testThread("t1", { environmentId: "env-a" }),
            isPinned: true,
            pinnedAt: 3,
          },
          testThread("t2", { environmentId: "env-b" }),
        ],
        projects,
      },
    });
    for (const label of ["Pinned", "Projects"]) {
      const element = screen.getByText(label).parentElement as HTMLElement;
      expect(element.className).toContain("text-muted-foreground");
      expect(element.className).not.toMatch(/foreground\/\d+/);
    }
  });

  it("pins a workspace through its first chat and unpins every pinned chat", async () => {
    const pin = vi.fn(async () => ({}));
    const unpin = vi.fn(async () => ({}));
    const sdk = { threads: { pin, unpin } } as unknown as PluginSdkTestFakes;
    const view = renderSlot(threadList, props, {
      sidebarThreads: {
        status: "ready",
        threads: [testThread("t1", { environmentId: "env-a" })],
        projects,
      },
      sdk,
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Pin workspace" }));
    });
    expect(pin).toHaveBeenCalledWith({ threadId: "t1" });
    view.unmount();

    renderSlot(threadList, props, {
      sidebarThreads: {
        status: "ready",
        threads: [
          {
            ...testThread("t1", { environmentId: "env-a" }),
            isPinned: true,
            pinnedAt: 3,
          },
        ],
        projects,
      },
      sdk,
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Unpin workspace" }));
    });
    expect(unpin).toHaveBeenCalledWith({ threadId: "t1" });
  });
});

describe("workspace inspector", () => {
  const registered = app.tabs[0];
  if (
    registered === undefined ||
    registered.availability !== "fixed" ||
    registered.context.kind !== "thread"
  ) {
    throw new Error("missing inspector tab");
  }
  const tab = {
    component:
      registered.component as ComponentType<ExperimentalThreadTabProps>,
  };

  it("says there is no workspace for a chat without an environment", () => {
    renderSlot(tab, { threadId: "t1", environment: null });
    expect(screen.getByText(/This chat has no workspace/)).toBeTruthy();
  });

  it("shows the branch, run output, setup output and listening ports", async () => {
    const output = "\u001b[32mready\u001b[0m on http://localhost:5173/\n";
    const sdk = {
      files: {
        read: async ({ path }: { path: string }) => {
          if (path.endsWith(".multiplex/settings.toml")) {
            return {
              content: '[scripts]\nrun = "pnpm dev"',
              contentEncoding: "utf8",
            };
          }
          throw new Error("ENOENT");
        },
      },
      terminals: {
        list: async ({ scope }: { scope: { kind: string } }) => ({
          sessions:
            scope.kind === "environment"
              ? []
              : [
                  {
                    id: "term-run",
                    title: "Run",
                    status: "running",
                    exitCode: null,
                    createdAt: 1,
                  },
                ],
        }),
        output: async () => ({
          chunks: [{ seq: 1, dataBase64: encode(output) }],
          nextSeq: 2,
          truncated: false,
          status: "running",
          exitCode: null,
          closeReason: null,
        }),
      },
      threads: {
        events: {
          list: async () => [
            {
              type: "system/thread-provisioning",
              createdAt: 1,
              data: {
                provisioningId: "p1",
                status: "completed",
                environmentId: "env-a",
                entries: [
                  {
                    type: "step",
                    key: "setup-started",
                    text: "Running .bb-env-setup.sh",
                    startedAt: 0,
                  },
                  {
                    type: "output",
                    key: "setup-output-1",
                    text: "installed 12 packages",
                  },
                  {
                    type: "step",
                    key: "setup-completed",
                    text: ".bb-env-setup.sh finished",
                    startedAt: 0,
                    metadata: { durationMs: 2500 },
                  },
                ],
              },
            },
          ],
        },
      },
    } as unknown as PluginSdkTestFakes;
    const view = renderSlot(
      tab,
      { threadId: "t1", environment: { id: "env-a" } },
      {
        sdk,
        environments: { "env-a": readyEnvironment() },
        sidebarThreads: {
          status: "ready",
          threads: [testThread("t1", { environmentId: "env-a" })],
          projects,
        },
        experimental_rpcContract: workspaceRpcContract,
        rpc: {
          listeningPorts: () => ({
            supported: true,
            ports: [
              {
                port: 5173,
                address: "*",
                pid: 4242,
                command: "node",
                path: "/w/env-a",
              },
            ],
          }),
        },
      },
    );
    expect(
      view.container.querySelector("[data-mx-workspace-branch]")?.textContent,
    ).toBe("sidebar-polish");
    await waitFor(() => {
      expect(
        view.container.querySelector("[data-mx-workspace-run-output]")
          ?.textContent,
      ).toBe("ready on http://localhost:5173/");
    });
    expect(screen.getByText("pnpm dev")).toBeTruthy();

    fireEvent.click(screen.getByRole("tab", { name: "Setup" }));
    await waitFor(() => {
      expect(
        view.container.querySelector("[data-mx-workspace-setup]")?.textContent,
      ).toBe("Set up in 2.5s");
    });
    expect(
      view.container.querySelector("[data-mx-workspace-setup-output]")
        ?.textContent,
    ).toBe("installed 12 packages");

    fireEvent.click(screen.getByRole("tab", { name: "Ports" }));
    await waitFor(() => {
      expect(screen.getByRole("link", { name: ":5173" })).toBeTruthy();
    });
    expect(view.rpcCalls).toContainEqual({
      method: "listeningPorts",
      input: { hostId: "host-1", paths: ["/w/env-a"] },
    });
  });
});
