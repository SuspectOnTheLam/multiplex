import { describe, expect, it } from "vitest";
import {
  AUTOMATIC,
  readLayoutPreferences,
  resolveWorkspaceLayout,
} from "./preferences.js";

const PLUGIN = "mx-workspace";

describe("resolveWorkspaceLayout", () => {
  it("uses the Workspaces layout only while its list is the chosen thread list", () => {
    expect(
      resolveWorkspaceLayout(
        { threadList: "mx-workspace/workspaces", headerTitle: AUTOMATIC },
        PLUGIN,
        false,
      ),
    ).toEqual({
      workspaces: true,
      tabsInHeaderTitle: true,
      headerTitlePinned: false,
    });
    expect(
      resolveWorkspaceLayout(
        { threadList: "thread-list/thread-list", headerTitle: AUTOMATIC },
        PLUGIN,
        true,
      ),
    ).toEqual({
      workspaces: false,
      tabsInHeaderTitle: false,
      headerTitlePinned: false,
    });
  });

  it("follows Automatic by whether the Workspaces list is on screen", () => {
    const automatic = { threadList: AUTOMATIC, headerTitle: AUTOMATIC };
    expect(resolveWorkspaceLayout(automatic, PLUGIN, true).workspaces).toBe(
      true,
    );
    expect(resolveWorkspaceLayout(automatic, PLUGIN, false).workspaces).toBe(
      false,
    );
  });

  it("moves the chat tabs to their own row when another header title is chosen", () => {
    expect(
      resolveWorkspaceLayout(
        {
          threadList: "mx-workspace/workspaces",
          headerTitle: "__builtin__",
        },
        PLUGIN,
        true,
      ),
    ).toEqual({
      workspaces: true,
      tabsInHeaderTitle: false,
      headerTitlePinned: false,
    });
  });

  it("keys on the running plugin id, so a fork follows its own entries", () => {
    expect(
      resolveWorkspaceLayout(
        { threadList: "my-fork/workspaces", headerTitle: AUTOMATIC },
        "my-fork",
        false,
      ).workspaces,
    ).toBe(true);
    expect(
      resolveWorkspaceLayout(
        { threadList: "mx-workspace/workspaces", headerTitle: AUTOMATIC },
        "my-fork",
        false,
      ).workspaces,
    ).toBe(false);
  });
});

describe("readLayoutPreferences", () => {
  it("reads both keys and treats anything missing as Automatic", () => {
    expect(
      readLayoutPreferences({
        preferences: {
          "sidebar.threadListProvider": {
            revision: 2,
            value: "thread-list/thread-list",
          },
        },
      }),
    ).toEqual({
      threadList: "thread-list/thread-list",
      headerTitle: AUTOMATIC,
    });
    expect(readLayoutPreferences(null)).toEqual({
      threadList: AUTOMATIC,
      headerTitle: AUTOMATIC,
    });
  });
});
