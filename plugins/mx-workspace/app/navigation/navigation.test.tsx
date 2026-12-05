// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type {
  ExperimentalSidebarNavigationItem,
  ExperimentalSidebarNavigationProps,
  PluginSidebarProject,
} from "@get-bb/plugin-sdk/app";
import {
  loadPluginApp,
  renderSlot,
  type PluginSdkTestFakes,
} from "@get-bb/plugin-sdk/testing/app";
import { testThread } from "../testing/thread.js";
import { moreMenuLabel, splitNavigationItems } from "./model.js";
import {
  GIT_WORKTREE_PROVIDER_ID,
  NEW_WORKSPACE_COMMAND_ID,
  pickNewWorkspaceProject,
  resetNewWorkspaceRequestForTest,
  resolveWorktreeOffer,
  worktreeOffered,
} from "./new-workspace.js";

const app = await loadPluginApp(() => import("../../app"));
const navigation = app.experimentalSidebarNavigations.find(
  (registration) => registration.id === "navigation",
);
if (navigation === undefined) throw new Error("navigation not registered");

afterEach(() => {
  cleanup();
  resetNewWorkspaceRequestForTest();
});

function item(
  id: string,
  label: string,
  action: ExperimentalSidebarNavigationItem["action"],
  overrides: Partial<ExperimentalSidebarNavigationItem> = {},
): ExperimentalSidebarNavigationItem {
  return {
    id,
    label,
    icon: { kind: "host", name: "extensions" },
    action,
    isDisabled: false,
    isVisible: true,
    isLoading: false,
    pluginId: null,
    shortcut: null,
    badge: null,
    ...overrides,
  };
}

const NEW_THREAD = item(
  "__bb__/new-thread",
  "New thread",
  { kind: "new-thread" },
  { shortcut: { label: "⇧⌘O", ariaKeyShortcuts: "Meta+Shift+O" } },
);

const COMMAND_SHORTCUTS = {
  [NEW_WORKSPACE_COMMAND_ID]: { label: "⌘N", ariaKeyshortcuts: "Meta+N" },
};

const newWorkspaceCommand = app.commands.find(
  (command) => command.id === NEW_WORKSPACE_COMMAND_ID,
);
if (newWorkspaceCommand === undefined) {
  throw new Error("New workspace command not registered");
}
const SEARCH = item(
  "__bb__/search-threads",
  "Search threads",
  { kind: "search-threads" },
  { shortcut: { label: "⌘K", ariaKeyShortcuts: "Meta+K" }, isVisible: false },
);
const PLUGINS = item("__bb__/extensions", "Plugins", {
  kind: "open-extensions",
});
const SKILLS = item("__bb__/skills", "Skills", { kind: "open-skills" });
const DOCS = item(
  "garden/docs",
  "Docs",
  { kind: "open-plugin-panel", pluginId: "garden", panelId: "docs" },
  { pluginId: "garden", badge: { count: 2, label: "2 drafts" } },
);

const props: ExperimentalSidebarNavigationProps = {
  isCompactViewport: false,
  placement: "list",
  experimental_Original: () => null,
};

describe("splitNavigationItems", () => {
  it("keeps New and Search on top and everything else, hidden or not, for More", () => {
    const split = splitNavigationItems([PLUGINS, SEARCH, NEW_THREAD, DOCS]);
    expect(split.newWorkspace).toBe(NEW_THREAD);
    expect(split.search).toBe(SEARCH);
    expect(split.more).toEqual([PLUGINS, DOCS]);
    expect(moreMenuLabel(split.more)).toBe("More, 2 drafts");
    expect(moreMenuLabel([PLUGINS])).toBe("More");
  });
});

describe("workspace navigation", () => {
  it("registers a list navigation", () => {
    expect(navigation.placement).toBe("list");
    expect(navigation.title).toBe("Workspaces");
  });

  it("draws Home, New workspace and Search with their shortcuts, then More", () => {
    renderSlot(navigation, props, {
      sidebarNavigation: {
        items: [NEW_THREAD, SEARCH, PLUGINS, SKILLS, DOCS],
        activeItemId: null,
      },
      experimental_commandShortcuts: COMMAND_SHORTCUTS,
    });
    const rows = [
      ...screen
        .getByTestId("mx-workspace-navigation")
        .querySelectorAll("[data-mx-navigation-row]"),
    ].map((row) => row.getAttribute("data-mx-navigation-row"));
    expect(rows).toEqual(["Home", "New workspace", "Search", "More"]);
    expect(screen.getByRole("button", { name: "More, 2 drafts" })).toBeTruthy();
    const newWorkspace = screen.getByRole("button", { name: "New workspace" });
    expect(newWorkspace.getAttribute("aria-label")).toBeNull();
    expect(newWorkspace.getAttribute("aria-keyshortcuts")).toBe("Meta+N");
    expect(newWorkspace.textContent).toContain("⌘N");
    expect(newWorkspace.textContent).not.toContain("⇧⌘O");
    expect(
      screen
        .getByRole("button", { name: "Search" })
        .getAttribute("aria-keyshortcuts"),
    ).toBe("Meta+K");
    expect(screen.queryByText("Plugins")).toBeNull();
  });

  it("asks the host to go home, start a new thread and search", () => {
    const view = renderSlot(navigation, props, {
      sidebarNavigation: { items: [NEW_THREAD, SEARCH, PLUGINS] },
    });
    fireEvent.click(screen.getByRole("button", { name: "Home" }));
    fireEvent.click(screen.getByRole("button", { name: "Home" }), {
      metaKey: true,
    });
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    fireEvent.click(screen.getByRole("button", { name: "Search" }));
    expect(view.inspection.sidebarNavigationCalls).toEqual([
      { method: "goHome", target: "current" },
      { method: "goHome", target: "tab" },
      { method: "activate", itemId: NEW_THREAD.id, target: "current" },
      { method: "activate", itemId: SEARCH.id, target: "current" },
    ]);
  });

  it("marks More as the current page while one of its destinations is open", () => {
    renderSlot(navigation, props, {
      sidebarNavigation: {
        items: [NEW_THREAD, SEARCH, PLUGINS],
        activeItemId: PLUGINS.id,
      },
    });
    expect(
      screen.getByRole("button", { name: "More" }).getAttribute("aria-current"),
    ).toBe("page");
  });

  it("disables New workspace when the host cannot start a thread", () => {
    renderSlot(navigation, props, {
      sidebarNavigation: {
        items: [{ ...NEW_THREAD, isDisabled: true }, SEARCH],
      },
    });
    expect(
      (
        screen.getByRole("button", {
          name: "New workspace",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(true);
  });
});

function project(id: string, isPersonal = false): PluginSidebarProject {
  return {
    id,
    name: isPersonal ? "Personal" : id,
    isPersonal,
    href: `/projects/${id}`,
    settingsHref: `/projects/${id}/settings`,
  };
}

function active(id: string, projectId: string, updatedAt: number) {
  return {
    ...testThread(id, { projectId, environmentId: `env-${id}` }),
    updatedAt,
  };
}

const PROJECTS = [project("personal", true), project("shop"), project("docs")];
const THREADS = [
  active("t-shop", "shop", 10),
  active("t-docs", "docs", 50),
  active("t-personal", "personal", 90),
];

function worktreeProviders(status: "available" | "unavailable") {
  return {
    environments: {
      listProviders: async () => [
        {
          id: GIT_WORKTREE_PROVIDER_ID,
          availability: null,
          machineAvailability: {
            "host-1":
              status === "available"
                ? { status }
                : { status, message: "Not a git repository" },
          },
        },
      ],
    },
  } as unknown as PluginSdkTestFakes;
}

describe("worktreeOffered", () => {
  const worktree = (
    machineAvailability: Record<string, { status: string } | null>,
  ) => [
    { id: GIT_WORKTREE_PROVIDER_ID, availability: null, machineAvailability },
  ];

  it("offers a worktree when a machine has it, or when bb has not checked yet in a git project", () => {
    expect(
      worktreeOffered(worktree({ h: { status: "available" } }), false),
    ).toBe(true);
    expect(worktreeOffered(worktree({ h: null }), true)).toBe(true);
    expect(worktreeOffered(worktree({ h: null }), false)).toBe(false);
    expect(
      worktreeOffered(worktree({ h: { status: "unavailable" } }), true),
    ).toBe(false);
    expect(worktreeOffered([], true)).toBe(false);
  });
});

describe("resolveWorktreeOffer", () => {
  const listing = (status: { status: string } | null) => [
    {
      id: GIT_WORKTREE_PROVIDER_ID,
      availability: null,
      machineAvailability: { h: status },
    },
  ];

  function run(
    answers: ReturnType<typeof listing>[],
    options: { projectHasGit?: boolean; deadline?: number } = {},
  ) {
    let clock = 0;
    let calls = 0;
    const waits: number[] = [];
    const result = resolveWorktreeOffer({
      listProviders: async () => {
        const answer = answers[Math.min(calls, answers.length - 1)];
        calls += 1;
        return answer ?? [];
      },
      projectHasGit: options.projectHasGit ?? false,
      deadline: options.deadline ?? 15_000,
      isCurrent: () => true,
      now: () => clock,
      wait: async (ms) => {
        waits.push(ms);
        clock += ms;
      },
    });
    return { result, waits, calls: () => calls };
  }

  it("asks again while bb has not checked a project with no chats yet", async () => {
    const checked = run([
      listing(null),
      listing(null),
      listing({ status: "available" }),
    ]);
    await expect(checked.result).resolves.toBe(true);
    expect(checked.calls()).toBe(3);
    expect(checked.waits).toEqual([250, 500]);

    const notGit = run([listing(null), listing({ status: "unavailable" })]);
    await expect(notGit.result).resolves.toBe(false);
  });

  it("falls back to the project's chats when bb never answers in time", async () => {
    const silent = run([listing(null)], { deadline: 3_000 });
    await expect(silent.result).resolves.toBe(false);
    expect(silent.waits.reduce((sum, ms) => sum + ms, 0)).toBeLessThanOrEqual(
      3_000,
    );
    await expect(
      run([listing(null)], { projectHasGit: true, deadline: 0 }).result,
    ).resolves.toBe(true);
  });
});

describe("pickNewWorkspaceProject", () => {
  it("prefers the project on screen, then the most recently active one, never No project", () => {
    expect(
      pickNewWorkspaceProject({
        currentProjectId: "shop",
        threads: THREADS,
        projects: PROJECTS,
      }),
    ).toBe("shop");
    expect(
      pickNewWorkspaceProject({
        currentProjectId: "personal",
        threads: THREADS,
        projects: PROJECTS,
      }),
    ).toBe("docs");
    expect(
      pickNewWorkspaceProject({
        currentProjectId: null,
        threads: [],
        projects: PROJECTS,
      }),
    ).toBe("shop");
    expect(
      pickNewWorkspaceProject({
        currentProjectId: null,
        threads: [active("t", "personal", 1)],
        projects: [project("personal", true)],
      }),
    ).toBeNull();
  });
});

describe("New workspace", () => {
  it("opens the composer in the most recent project with a new worktree picked", async () => {
    const view = renderSlot(navigation, props, {
      sidebarNavigation: { items: [NEW_THREAD, SEARCH] },
      sidebarThreads: { status: "ready", threads: THREADS, projects: PROJECTS },
      composer: { scope: { kind: "new-thread", projectId: "docs" } },
      sdk: worktreeProviders("available"),
    });
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    expect(view.inspection.navigateCalls).toEqual([
      {
        method: "toCompose",
        options: { projectId: "docs", focusPrompt: true },
      },
    ]);
    expect(view.inspection.sidebarNavigationCalls).toEqual([]);
    await waitFor(() =>
      expect(view.inspection.composer.selections).toEqual([
        {
          environment: {
            type: "provider",
            environmentProviderId: GIT_WORKTREE_PROVIDER_ID,
            inputs: null,
          },
        },
      ]),
    );
  });

  it("uses the chat's own project and leaves the environment alone without worktrees", async () => {
    const view = renderSlot(navigation, props, {
      sidebarNavigation: { items: [NEW_THREAD, SEARCH] },
      sidebarThreads: { status: "ready", threads: THREADS, projects: PROJECTS },
      context: { projectId: "shop", threadId: "t-shop" },
      composer: { scope: { kind: "new-thread", projectId: "shop" } },
      sdk: worktreeProviders("unavailable"),
    });
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    expect(view.inspection.navigateCalls).toEqual([
      {
        method: "toCompose",
        options: { projectId: "shop", focusPrompt: true },
      },
    ]);
    await waitFor(() =>
      expect(view.inspection.sdkCalls.length).toBeGreaterThan(0),
    );
    await act(async () => {});
    expect(view.inspection.composer.selections).toEqual([]);
  });

  it("picks a worktree in a project added a moment ago, once bb has checked it", async () => {
    let listings = 0;
    const view = renderSlot(navigation, props, {
      sidebarNavigation: { items: [NEW_THREAD, SEARCH] },
      sidebarThreads: {
        status: "ready",
        threads: [],
        projects: [...PROJECTS, project("fresh")],
      },
      context: { projectId: "fresh" },
      composer: { scope: { kind: "new-thread", projectId: "fresh" } },
      sdk: {
        environments: {
          listProviders: async () => {
            listings += 1;
            return [
              {
                id: GIT_WORKTREE_PROVIDER_ID,
                availability: null,
                machineAvailability: {
                  "host-1": listings < 3 ? null : { status: "available" },
                },
              },
            ];
          },
        },
      } as unknown as PluginSdkTestFakes,
    });
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    expect(view.inspection.navigateCalls).toEqual([
      {
        method: "toCompose",
        options: { projectId: "fresh", focusPrompt: true },
      },
    ]);
    await waitFor(
      () =>
        expect(view.inspection.composer.selections).toEqual([
          {
            environment: {
              type: "provider",
              environmentProviderId: GIT_WORKTREE_PROVIDER_ID,
              inputs: null,
            },
          },
        ]),
      { timeout: 3_000 },
    );
    expect(listings).toBe(3);
  });

  it("runs the same way from its keyboard command as from the row", async () => {
    const context = { threadId: null, projectId: null };
    expect(newWorkspaceCommand.isAvailable?.(context as never)).toBe(false);
    const view = renderSlot(navigation, props, {
      sidebarNavigation: { items: [NEW_THREAD, SEARCH] },
      sidebarThreads: { status: "ready", threads: THREADS, projects: PROJECTS },
      composer: { scope: { kind: "new-thread", projectId: "docs" } },
      sdk: worktreeProviders("available"),
      experimental_commandShortcuts: COMMAND_SHORTCUTS,
    });
    expect(newWorkspaceCommand.isAvailable?.(context as never)).toBe(true);
    const composed: unknown[] = [];
    await act(async () => {
      await newWorkspaceCommand.run({
        ...context,
        navigate: { toCompose: (options: unknown) => composed.push(options) },
      } as never);
    });
    expect(composed).toEqual([{ projectId: "docs", focusPrompt: true }]);
    await waitFor(() =>
      expect(view.inspection.composer.selections).toEqual([
        {
          environment: {
            type: "provider",
            environmentProviderId: GIT_WORKTREE_PROVIDER_ID,
            inputs: null,
          },
        },
      ]),
    );
    cleanup();
    expect(newWorkspaceCommand.isAvailable?.(context as never)).toBe(false);
  });

  it("falls back to bb's New thread when there is no project yet", () => {
    const view = renderSlot(navigation, props, {
      sidebarNavigation: { items: [NEW_THREAD, SEARCH] },
      sidebarThreads: {
        status: "ready",
        threads: [],
        projects: [project("personal", true)],
      },
    });
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    expect(view.inspection.navigateCalls).toEqual([]);
    expect(view.inspection.sidebarNavigationCalls).toEqual([
      { method: "activate", itemId: NEW_THREAD.id, target: "current" },
    ]);
  });
});
