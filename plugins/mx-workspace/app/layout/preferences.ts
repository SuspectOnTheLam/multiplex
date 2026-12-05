import { useEffect, useMemo, useSyncExternalStore } from "react";
import {
  experimental_usePluginId as usePluginId,
  useSdk,
  type PluginBrowserBbSdk,
} from "@get-bb/plugin-sdk/app";

export const THREAD_LIST_PREFERENCE = "sidebar.threadListProvider";
export const HEADER_TITLE_PREFERENCE = "threadHeader.titleProvider";
export const THREAD_LIST_SLOT_ID = "workspaces";
export const HEADER_TITLE_SLOT_ID = "workspace-breadcrumb";
export const AUTOMATIC = "__automatic__";
const REFRESH_INTERVAL_MS = 30_000;

export interface LayoutPreferences {
  threadList: string;
  headerTitle: string;
}

export interface WorkspaceLayout {
  workspaces: boolean;
  tabsInHeaderTitle: boolean;
  headerTitlePinned: boolean;
}

export function resolveWorkspaceLayout(
  preferences: LayoutPreferences,
  pluginId: string,
  listShown: boolean,
): WorkspaceLayout {
  const ownList = `${pluginId}/${THREAD_LIST_SLOT_ID}`;
  const ownTitle = `${pluginId}/${HEADER_TITLE_SLOT_ID}`;
  const workspaces =
    preferences.threadList === ownList ||
    (preferences.threadList === AUTOMATIC && listShown);
  const headerTitlePinned = preferences.headerTitle === ownTitle;
  return {
    workspaces,
    tabsInHeaderTitle:
      workspaces &&
      (headerTitlePinned || preferences.headerTitle === AUTOMATIC),
    headerTitlePinned,
  };
}

function preferenceString(entry: unknown): string {
  if (typeof entry !== "object" || entry === null) return AUTOMATIC;
  const value = (entry as { value?: unknown }).value;
  return typeof value === "string" && value.length > 0 ? value : AUTOMATIC;
}

export function readLayoutPreferences(response: unknown): LayoutPreferences {
  const preferences =
    typeof response === "object" && response !== null
      ? ((response as { preferences?: Record<string, unknown> }).preferences ??
        {})
      : {};
  return {
    threadList: preferenceString(preferences[THREAD_LIST_PREFERENCE]),
    headerTitle: preferenceString(preferences[HEADER_TITLE_PREFERENCE]),
  };
}

type Listener = () => void;

interface LayoutState {
  preferences: LayoutPreferences | null;
  listsShown: number;
}

let state: LayoutState = { preferences: null, listsShown: 0 };
let inflight: Promise<void> | null = null;
const listeners = new Set<Listener>();

function setState(next: LayoutState): void {
  state = next;
  for (const listener of listeners) listener();
}

function subscribe(listener: Listener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function snapshot(): LayoutState {
  return state;
}

function cacheKey(pluginId: string): string {
  return `${pluginId}.layout`;
}

function readCached(pluginId: string): LayoutPreferences | null {
  try {
    const raw = globalThis.localStorage?.getItem(cacheKey(pluginId));
    if (raw === null || raw === undefined) return null;
    const parsed = JSON.parse(raw) as Partial<LayoutPreferences>;
    return typeof parsed.threadList === "string" &&
      typeof parsed.headerTitle === "string"
      ? { threadList: parsed.threadList, headerTitle: parsed.headerTitle }
      : null;
  } catch {
    return null;
  }
}

function writeCached(pluginId: string, preferences: LayoutPreferences): void {
  try {
    globalThis.localStorage?.setItem(
      cacheKey(pluginId),
      JSON.stringify(preferences),
    );
  } catch {
    return;
  }
}

export function refreshLayoutPreferences(
  sdk: PluginBrowserBbSdk,
  pluginId: string,
): Promise<void> {
  if (inflight !== null) return inflight;
  let request: Promise<unknown>;
  try {
    request = sdk.system.uiPreferences.list();
  } catch {
    return Promise.resolve();
  }
  inflight = request
    .then((response) => {
      const preferences = readLayoutPreferences(response);
      writeCached(pluginId, preferences);
      const current = state.preferences;
      if (
        current?.threadList !== preferences.threadList ||
        current.headerTitle !== preferences.headerTitle
      ) {
        setState({ ...state, preferences });
      }
    })
    .catch(() => undefined)
    .finally(() => {
      inflight = null;
    });
  return inflight;
}

export function resetLayoutPreferencesForTest(): void {
  inflight = null;
  setState({ preferences: null, listsShown: 0 });
}

export function useWorkspaceListShown(): void {
  useEffect(() => {
    setState({ ...state, listsShown: state.listsShown + 1 });
    return () => setState({ ...state, listsShown: state.listsShown - 1 });
  }, []);
}

export function useWorkspaceLayout(): WorkspaceLayout {
  const sdk = useSdk();
  const pluginId = usePluginId();
  const current = useSyncExternalStore(subscribe, snapshot, snapshot);
  useEffect(() => {
    void refreshLayoutPreferences(sdk, pluginId);
    const refresh = () => void refreshLayoutPreferences(sdk, pluginId);
    globalThis.addEventListener?.("focus", refresh);
    const timer = setInterval(refresh, REFRESH_INTERVAL_MS);
    return () => {
      globalThis.removeEventListener?.("focus", refresh);
      clearInterval(timer);
    };
  }, [pluginId, sdk]);
  const preferences = current.preferences ??
    readCached(pluginId) ?? {
      threadList: `${pluginId}/${THREAD_LIST_SLOT_ID}`,
      headerTitle: AUTOMATIC,
    };
  const { threadList, headerTitle } = preferences;
  const listShown = current.listsShown > 0;
  return useMemo(
    () =>
      resolveWorkspaceLayout({ threadList, headerTitle }, pluginId, listShown),
    [headerTitle, listShown, pluginId, threadList],
  );
}
