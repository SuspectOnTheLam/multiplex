import { describe, expect, it } from "vitest";
import {
  draftKeyFor,
  environmentIdFromSubPath,
  NEW_CHAT_PANEL_PATH,
  openNewChatEnvironmentId,
} from "./route.js";

describe("new chat route", () => {
  it("reads the environment id from the first sub-path segment", () => {
    expect(environmentIdFromSubPath("env_3i254vqiac")).toBe("env_3i254vqiac");
    expect(environmentIdFromSubPath("env%3Aa/extra")).toBe("env:a");
  });

  it("rejects an empty or malformed sub-path", () => {
    expect(environmentIdFromSubPath("")).toBeNull();
    expect(environmentIdFromSubPath("%E0%A4%A")).toBeNull();
  });

  it("reads the open Untitled page's environment from the current page", () => {
    const page = {
      pluginId: "mx-workspace",
      path: NEW_CHAT_PANEL_PATH,
      subPath: "env%3Aa",
    };
    expect(openNewChatEnvironmentId(page, "mx-workspace")).toBe("env:a");
    expect(openNewChatEnvironmentId(page, "other")).toBeNull();
    expect(
      openNewChatEnvironmentId({ ...page, path: "settings" }, "mx-workspace"),
    ).toBeNull();
    expect(openNewChatEnvironmentId(null, "mx-workspace")).toBeNull();
  });

  it("keys drafts per workspace", () => {
    expect(draftKeyFor("env_a")).not.toBe(draftKeyFor("env_b"));
  });
});
