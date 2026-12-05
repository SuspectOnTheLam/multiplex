import { useEffect } from "react";
import {
  experimental_useAppPanel as useAppPanel,
  experimental_usePanelTabs as usePanelTabs,
  experimental_usePluginId as usePluginId,
} from "@get-bb/plugin-sdk/app";
import { WORKSPACE_TAB_REFERENCE } from "./tab.js";

export const AUTO_OPEN_MIN_WINDOW_WIDTH = 1200;
const REMEMBERED_LIMIT = 200;

export function shouldOpenInspector(args: {
  environmentId: string | null;
  opened: readonly string[];
  panelOpen: boolean;
  windowWidth: number;
}): boolean {
  return (
    args.environmentId !== null &&
    !args.opened.includes(args.environmentId) &&
    !args.panelOpen &&
    args.windowWidth >= AUTO_OPEN_MIN_WINDOW_WIDTH
  );
}

function storageKey(pluginId: string): string {
  return `${pluginId}.inspector.openedFor`;
}

function readOpened(pluginId: string): string[] {
  try {
    const parsed: unknown = JSON.parse(
      globalThis.localStorage?.getItem(storageKey(pluginId)) ?? "[]",
    );
    return Array.isArray(parsed)
      ? parsed.filter((entry): entry is string => typeof entry === "string")
      : [];
  } catch {
    return [];
  }
}

function rememberOpened(pluginId: string, environmentId: string): void {
  const next = [
    ...readOpened(pluginId).filter((entry) => entry !== environmentId),
    environmentId,
  ].slice(-REMEMBERED_LIMIT);
  try {
    globalThis.localStorage?.setItem(
      storageKey(pluginId),
      JSON.stringify(next),
    );
  } catch {
    return;
  }
}

const RETRY_DELAY_MS = 400;
const MAX_ATTEMPTS = 10;

export function useOpenInspectorOnce(environmentId: string | null): void {
  const panel = useAppPanel();
  const panelOpen = usePanelTabs().open;
  const pluginId = usePluginId();
  useEffect(() => {
    if (environmentId === null) return;
    if (readOpened(pluginId).includes(environmentId)) return;
    if (panelOpen) {
      rememberOpened(pluginId, environmentId);
      return;
    }
    let attempts = 0;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const attempt = () => {
      attempts += 1;
      const open = shouldOpenInspector({
        environmentId,
        opened: readOpened(pluginId),
        panelOpen: false,
        windowWidth: globalThis.innerWidth ?? 0,
      });
      if (!open) {
        rememberOpened(pluginId, environmentId);
        return;
      }
      if (panel.openTab({ tab: WORKSPACE_TAB_REFERENCE })) {
        rememberOpened(pluginId, environmentId);
        return;
      }
      if (attempts < MAX_ATTEMPTS) timer = setTimeout(attempt, RETRY_DELAY_MS);
    };
    attempt();
    return () => {
      if (timer !== null) clearTimeout(timer);
    };
  }, [environmentId, panel, panelOpen, pluginId]);
}
