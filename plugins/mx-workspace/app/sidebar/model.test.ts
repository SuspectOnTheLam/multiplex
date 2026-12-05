import { describe, expect, it } from "vitest";
import type {
  PluginSidebarProject,
  PluginSidebarThread,
} from "@get-bb/plugin-sdk/app";
import {
  buildWorkspaceSidebarModel,
  findWorkspaceKeyForThread,
  formatAge,
  formatLineCount,
  pinnedChatIds,
  resolveOpenThread,
  splitForMiddleTruncation,
  visibleWorkspaces,
  workspaceStatusLabel,
  workspaceTone,
  workspaceUnread,
} from "./model.js";

function project(
  id: string,
  overrides: Partial<PluginSidebarProject> = {},
): PluginSidebarProject {
  return {
    id,
    name: id,
    isPersonal: false,
    href: `/projects/${id}`,
    settingsHref: `/projects/${id}/settings`,
    ...overrides,
  };
}

function thread(
  id: string,
  options: {
    projectId?: string;
    environmentId?: string | null;
    createdAt?: number;
    parentThreadId?: string | null;
    isHidden?: boolean;
    isArchived?: boolean;
    pinnedAt?: number | null;
  } = {},
): PluginSidebarThread {
  const environmentId =
    options.environmentId === undefined ? `env-${id}` : options.environmentId;
  const pinnedAt = options.pinnedAt ?? null;
  return {
    id,
    projectId: options.projectId ?? "p1",
    title: id,
    titleFallback: null,
    displayTitle: id,
    parentThreadId: options.parentThreadId ?? null,
    lifecycleOwnerThreadId: null,
    parentNotifications: "auto",
    sourceThreadId: null,
    sectionId: null,
    originKind: null,
    originPluginId: null,
    providerId: "codex",
    status: "idle",
    runtimeStatus: "idle",
    queuedWork: "none",
    hasPendingInteraction: false,
    activity: {
      workflows: 0,
      backgroundAgents: 0,
      backgroundCommands: 0,
      planMode: 0,
    },
    indicator: "none",
    indicatorLabel: null,
    isUnread: false,
    isPinned: pinnedAt !== null,
    pinnedAt,
    pinSortKey: null,
    isArchived: options.isArchived ?? false,
    archivedAt: options.isArchived ? 1 : null,
    href: `/threads/${id}`,
    isHidden: options.isHidden ?? false,
    environment:
      environmentId === null
        ? null
        : {
            id: environmentId,
            name: null,
            branchName: `branch-${environmentId}`,
            path: `/w/${environmentId}`,
            isWorktree: true,
            providerId: "worktree",
            workspaceDisplayKind: null,
          },
    host: null,
    createdAt: options.createdAt ?? 0,
    updatedAt: options.createdAt ?? 0,
    lastReadAt: null,
    latestAttentionAt: 0,
    experimental_statusChangedAt: 0,
  };
}

describe("buildWorkspaceSidebarModel", () => {
  it("groups threads that share an environment into one workspace titled by its first chat", () => {
    const model = buildWorkspaceSidebarModel(
      [
        thread("second-tab", { environmentId: "env-a", createdAt: 20 }),
        thread("first-tab", { environmentId: "env-a", createdAt: 10 }),
        thread("subagent", {
          environmentId: "env-a",
          createdAt: 5,
          parentThreadId: "first-tab",
        }),
        thread("side-chat", {
          environmentId: "env-a",
          createdAt: 30,
          isHidden: true,
        }),
      ],
      [project("p1")],
    );
    const [workspace] = model.projects[0]?.workspaces ?? [];
    expect(workspace?.primary.id).toBe("first-tab");
    expect(workspace?.chats.map((chat) => chat.id)).toEqual([
      "first-tab",
      "second-tab",
    ]);
    expect(workspace?.threads).toHaveLength(4);
    expect(model.projects[0]?.workspaces).toHaveLength(1);
  });

  it("gives each environment-less thread its own workspace and lists newest first", () => {
    const model = buildWorkspaceSidebarModel(
      [
        thread("old", { environmentId: null, createdAt: 1 }),
        thread("new", { environmentId: null, createdAt: 2 }),
      ],
      [project("p1")],
    );
    expect(
      model.projects[0]?.workspaces.map((workspace) => workspace.key),
    ).toEqual(["thread:new", "thread:old"]);
  });

  it("moves pinned workspaces out of their project and drops archived threads", () => {
    const model = buildWorkspaceSidebarModel(
      [
        thread("pinned", { pinnedAt: 50 }),
        thread("plain", { createdAt: 3 }),
        thread("gone", { isArchived: true }),
      ],
      [project("p1")],
    );
    expect(model.pinned.map((workspace) => workspace.primary.id)).toEqual([
      "pinned",
    ]);
    expect(
      model.projects[0]?.workspaces.map((workspace) => workspace.primary.id),
    ).toEqual(["plain"]);
  });

  it("keeps empty projects but hides an empty personal project and puts it last", () => {
    const projects = [
      project("personal", { isPersonal: true }),
      project("empty"),
      project("busy"),
    ];
    const empty = buildWorkspaceSidebarModel([], projects);
    expect(empty.projects.map((group) => group.project.id)).toEqual([
      "empty",
      "busy",
    ]);
    const withPersonal = buildWorkspaceSidebarModel(
      [thread("mine", { projectId: "personal" })],
      projects,
    );
    expect(withPersonal.projects.map((group) => group.project.id)).toEqual([
      "empty",
      "busy",
      "personal",
    ]);
  });
});

describe("workspace navigation", () => {
  const model = buildWorkspaceSidebarModel(
    [
      thread("a1", { environmentId: "env-a", createdAt: 1 }),
      thread("a2", { environmentId: "env-a", createdAt: 2 }),
    ],
    [project("p1")],
  );
  const workspace = model.projects[0]?.workspaces[0];

  it("finds the workspace holding the routed thread", () => {
    expect(findWorkspaceKeyForThread(model, "a2")).toBe("env:env-a");
    expect(findWorkspaceKeyForThread(model, "missing")).toBeNull();
  });

  it("reopens the last chat the user had open, falling back to the first", () => {
    if (workspace === undefined) throw new Error("missing workspace");
    expect(resolveOpenThread(workspace, "a2").id).toBe("a2");
    expect(resolveOpenThread(workspace, "archived-one").id).toBe("a1");
    expect(resolveOpenThread(workspace, undefined).id).toBe("a1");
  });
});

describe("formatLineCount", () => {
  it("abbreviates thousands to one decimal place", () => {
    expect(formatLineCount(527)).toBe("527");
    expect(formatLineCount(3100)).toBe("3.1k");
    expect(formatLineCount(4000)).toBe("4k");
    expect(formatLineCount(123456)).toBe("123k");
  });
});

describe("formatAge", () => {
  const now = 10 * 7 * 24 * 60 * 60_000;
  it("shows a compact relative age", () => {
    expect(formatAge(now - 10_000, now)).toBe("now");
    expect(formatAge(now - 22 * 60_000, now)).toBe("22m");
    expect(formatAge(now - 10 * 60 * 60_000, now)).toBe("10h");
    expect(formatAge(now - 7 * 24 * 60 * 60_000 + 1, now)).toBe("6d");
    expect(formatAge(now - 21 * 24 * 60 * 60_000, now)).toBe("3w");
    expect(formatAge(now + 5_000, now)).toBe("now");
  });
});

describe("lastActivityAt", () => {
  it("is the latest update or attention across the workspace's threads", () => {
    const busy = {
      ...thread("busy", { environmentId: "env-a", createdAt: 1 }),
      updatedAt: 40,
      latestAttentionAt: 90,
    };
    const model = buildWorkspaceSidebarModel(
      [thread("first", { environmentId: "env-a", createdAt: 0 }), busy],
      [project("p1")],
    );
    expect(model.projects[0]?.workspaces[0]?.lastActivityAt).toBe(90);
  });
});

describe("workspaceTone", () => {
  const calm = {
    isUnread: false,
    status: "idle",
    parentThreadId: null,
  } as const;
  const quiet = [calm];
  it("ranks needing you over working over failed over unread", () => {
    expect(
      workspaceTone({ isWorking: true, indicator: "waiting-for-input" }, quiet),
    ).toBe("needs-you");
    expect(
      workspaceTone({ isWorking: true, indicator: "runtime" }, quiet),
    ).toBe("working");
    expect(
      workspaceTone({ isWorking: false, indicator: "unread-success" }, quiet),
    ).toBe("unread");
    expect(
      workspaceTone({ isWorking: false, indicator: "none" }, [
        { ...calm, isUnread: true },
      ]),
    ).toBe("unread");
    expect(workspaceTone({ isWorking: false, indicator: "none" }, quiet)).toBe(
      "idle",
    );
  });

  it("marks a failed workspace, read or unread, apart from a success", () => {
    const failedUnread = [
      { ...calm, isUnread: true, status: "error" },
    ] as const;
    expect(
      workspaceTone(
        { isWorking: false, indicator: "unread-error" },
        failedUnread,
      ),
    ).toBe("failed");
    expect(workspaceUnread({ indicator: "unread-error" }, failedUnread)).toBe(
      true,
    );
    const failedRead = [{ ...calm, status: "error" }] as const;
    expect(
      workspaceTone({ isWorking: false, indicator: "none" }, failedRead),
    ).toBe("failed");
    expect(workspaceUnread({ indicator: "none" }, failedRead)).toBe(false);
    expect(
      workspaceTone({ isWorking: false, indicator: "queued-failed" }, quiet),
    ).toBe("failed");
    expect(
      workspaceTone({ isWorking: false, indicator: "none" }, [
        calm,
        { ...calm, status: "error", parentThreadId: "parent" },
      ]),
    ).toBe("idle");
    expect(
      workspaceTone({ isWorking: true, indicator: "runtime" }, failedRead),
    ).toBe("working");
  });

  it("names a read failure when bb's status has no label", () => {
    expect(workspaceStatusLabel("failed", null)).toBe("Last turn failed");
    expect(workspaceStatusLabel("failed", "Unread thread failed")).toBe(
      "Unread thread failed",
    );
    expect(workspaceStatusLabel("idle", null)).toBeNull();
  });
});

describe("visibleWorkspaces", () => {
  const many = Array.from({ length: 11 }, (_, index) => index);
  it("shows the first eight and counts the rest", () => {
    expect(visibleWorkspaces(many, false, -1)).toEqual({
      shown: many.slice(0, 8),
      hidden: 3,
    });
  });
  it("keeps the open workspace visible when it is past the limit", () => {
    expect(visibleWorkspaces(many, false, 10)).toEqual({
      shown: [...many.slice(0, 8), 10],
      hidden: 2,
    });
  });
  it("shows everything when asked or when there are few", () => {
    expect(visibleWorkspaces(many, true, -1).shown).toHaveLength(11);
    expect(visibleWorkspaces([1, 2], false, -1)).toEqual({
      shown: [1, 2],
      hidden: 0,
    });
  });
});

describe("pinnedChatIds", () => {
  it("lists the chats that hold the workspace's pin", () => {
    const model = buildWorkspaceSidebarModel(
      [
        thread("a", { environmentId: "env-a", createdAt: 1, pinnedAt: 5 }),
        thread("b", { environmentId: "env-a", createdAt: 2 }),
      ],
      [project("p1")],
    );
    const [workspace] = model.pinned;
    if (workspace === undefined) throw new Error("missing pinned workspace");
    expect(pinnedChatIds(workspace)).toEqual(["a"]);
  });
});

describe("splitForMiddleTruncation", () => {
  it("keeps the end of a long title so it truncates in the middle", () => {
    expect(
      splitForMiddleTruncation("Add cart totals with tax per region"),
    ).toEqual(["Add cart totals with tax pe", "r region"]);
  });

  it("leaves short titles whole and never splits a surrogate pair", () => {
    expect(splitForMiddleTruncation("Fix flaky test")).toEqual([
      "Fix flaky test",
      "",
    ]);
    const [head, tail] = splitForMiddleTruncation(
      "Ship the release notes now 🚀🚀",
    );
    expect(head + tail).toBe("Ship the release notes now 🚀🚀");
    expect(Array.from(tail)).toHaveLength(8);
  });
});
