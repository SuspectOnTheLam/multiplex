import { getStoredUiPreferenceDefault, upsertInstalledPlugin } from "@bb/db";
import { createMigratedConnection } from "@bb/db/testing";
import { parseUiPreferenceValue } from "@bb/domain";
import { describe, expect, it } from "vitest";
import {
  chooseWorkspaceLayoutDefault,
  NAVIGATION_PREFERENCE_KEY,
  selectWorkspaceLayoutDefault,
  THREAD_LIST_PREFERENCE_KEY,
} from "../../src/services/multiplex/default-layout.js";
import { readUiPreferences } from "../../src/services/system/ui-preferences.js";
import type { AppDeps } from "../../src/types.js";

function storedDefault(
  db: ReturnType<typeof createMigratedConnection>,
  key: string = THREAD_LIST_PREFERENCE_KEY,
) {
  const raw = getStoredUiPreferenceDefault(db, key);
  return raw === undefined ? undefined : JSON.parse(raw);
}

describe("chooseWorkspaceLayoutDefault", () => {
  it("picks Workspaces for a new install and bb's list for an existing one", () => {
    expect(
      chooseWorkspaceLayoutDefault({
        databaseExisted: false,
        hasInstalledPlugin: false,
      }),
    ).toBe("mx-workspace/workspaces");
    expect(
      chooseWorkspaceLayoutDefault({
        databaseExisted: true,
        hasInstalledPlugin: false,
      }),
    ).toBe("thread-list/thread-list");
    expect(
      chooseWorkspaceLayoutDefault({
        databaseExisted: true,
        hasInstalledPlugin: true,
      }),
    ).toBe("__automatic__");
  });
});

describe("selectWorkspaceLayoutDefault", () => {
  it("makes Workspaces the sidebar thread list of a new install", () => {
    const db = createMigratedConnection();
    expect(selectWorkspaceLayoutDefault({ db, databaseExisted: false })).toBe(
      "mx-workspace/workspaces",
    );
    expect(storedDefault(db)).toBe("mx-workspace/workspaces");
    const entries = readUiPreferences({ db } as unknown as AppDeps);
    expect(entries[THREAD_LIST_PREFERENCE_KEY]).toEqual({
      revision: 0,
      value: "mx-workspace/workspaces",
    });
  });

  it("puts the Workspaces navigation (Home, New workspace, Search, More) at the top of a new install's sidebar instead of the icon rail", () => {
    const db = createMigratedConnection();
    selectWorkspaceLayoutDefault({ db, databaseExisted: false });
    expect(storedDefault(db, NAVIGATION_PREFERENCE_KEY)).toBe(
      "mx-workspace/navigation",
    );
    const entries = readUiPreferences({ db } as unknown as AppDeps);
    expect(entries[NAVIGATION_PREFERENCE_KEY].value).toBe(
      "mx-workspace/navigation",
    );
    expect(
      parseUiPreferenceValue(
        NAVIGATION_PREFERENCE_KEY,
        "mx-workspace/navigation",
      ).success,
    ).toBe(true);
    for (const kept of ["navigation/top-list", "navigation/rail"]) {
      expect(
        parseUiPreferenceValue(NAVIGATION_PREFERENCE_KEY, kept).success,
      ).toBe(true);
    }
  });

  it("keeps bb's list on a database that existed, such as an import from bb", () => {
    const db = createMigratedConnection();
    expect(selectWorkspaceLayoutDefault({ db, databaseExisted: true })).toBe(
      "thread-list/thread-list",
    );
    expect(storedDefault(db)).toBe("thread-list/thread-list");
    expect(storedDefault(db, NAVIGATION_PREFERENCE_KEY)).toBeUndefined();
  });

  it("keeps Automatic when the imported install has its own plugins, so a third-party list still wins", () => {
    const db = createMigratedConnection();
    upsertInstalledPlugin(db, {
      id: "my-list",
      source: "/tmp/my-list",
      provenance: { kind: "direct" },
      sourceIntent: { kind: "path", canonicalPath: "/tmp/my-list" },
      exactResolution: { kind: "path" },
      updateState: {
        lastCheckAt: null,
        availableCompatibleVersion: null,
        newestIncompatibleVersion: null,
        statusDetail: null,
      },
      activeArtifactId: null,
      rootDir: "/tmp/my-list",
      version: "0.1.0",
      enabled: true,
    });
    expect(selectWorkspaceLayoutDefault({ db, databaseExisted: true })).toBe(
      "__automatic__",
    );
  });

  it("decides once: a later boot leaves the stored default alone", () => {
    const db = createMigratedConnection();
    selectWorkspaceLayoutDefault({ db, databaseExisted: false });
    expect(
      selectWorkspaceLayoutDefault({ db, databaseExisted: true }),
    ).toBeNull();
    expect(storedDefault(db)).toBe("mx-workspace/workspaces");
  });

  it("stores values the preference schema accepts", () => {
    for (const value of [
      "mx-workspace/workspaces",
      "thread-list/thread-list",
      "__automatic__",
    ]) {
      expect(
        parseUiPreferenceValue(THREAD_LIST_PREFERENCE_KEY, value).success,
      ).toBe(true);
    }
  });
});
