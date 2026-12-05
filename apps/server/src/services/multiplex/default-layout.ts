import {
  getStoredUiPreferenceDefault,
  listInstalledPlugins,
  uiPreferenceDefaults,
  type DbConnection,
} from "@bb/db";

export const THREAD_LIST_PREFERENCE_KEY = "sidebar.threadListProvider";
export const WORKSPACES_THREAD_LIST = "mx-workspace/workspaces";
export const BB_THREAD_LIST = "thread-list/thread-list";
export const AUTOMATIC_THREAD_LIST = "__automatic__";
export const NAVIGATION_PREFERENCE_KEY = "sidebar.navigationProvider";
export const WORKSPACES_NAVIGATION = "mx-workspace/navigation";

export type WorkspaceLayoutDefault =
  | typeof WORKSPACES_THREAD_LIST
  | typeof BB_THREAD_LIST
  | typeof AUTOMATIC_THREAD_LIST;

export function chooseWorkspaceLayoutDefault(args: {
  databaseExisted: boolean;
  hasInstalledPlugin: boolean;
}): WorkspaceLayoutDefault {
  if (!args.databaseExisted) return WORKSPACES_THREAD_LIST;
  return args.hasInstalledPlugin ? AUTOMATIC_THREAD_LIST : BB_THREAD_LIST;
}

function storeDefault(db: DbConnection, key: string, value: string): void {
  db.insert(uiPreferenceDefaults)
    .values({ key, valueJson: JSON.stringify(value) })
    .onConflictDoNothing()
    .run();
}

export function selectNavigationLayoutDefault(args: {
  db: DbConnection;
  databaseExisted: boolean;
}): typeof WORKSPACES_NAVIGATION | null {
  if (
    args.databaseExisted ||
    getStoredUiPreferenceDefault(args.db, NAVIGATION_PREFERENCE_KEY) !==
      undefined
  ) {
    return null;
  }
  storeDefault(args.db, NAVIGATION_PREFERENCE_KEY, WORKSPACES_NAVIGATION);
  return WORKSPACES_NAVIGATION;
}

export function selectWorkspaceLayoutDefault(args: {
  db: DbConnection;
  databaseExisted: boolean;
}): WorkspaceLayoutDefault | null {
  selectNavigationLayoutDefault(args);
  if (
    getStoredUiPreferenceDefault(args.db, THREAD_LIST_PREFERENCE_KEY) !==
    undefined
  ) {
    return null;
  }
  const value = chooseWorkspaceLayoutDefault({
    databaseExisted: args.databaseExisted,
    hasInstalledPlugin: listInstalledPlugins(args.db).some(
      (plugin) => plugin.provenance !== "builtin",
    ),
  });
  storeDefault(args.db, THREAD_LIST_PREFERENCE_KEY, value);
  return value;
}
