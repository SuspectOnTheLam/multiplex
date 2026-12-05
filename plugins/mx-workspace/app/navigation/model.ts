import type { ExperimentalSidebarNavigationItem } from "@get-bb/plugin-sdk/app";

export interface WorkspaceNavigationItems {
  newWorkspace: ExperimentalSidebarNavigationItem | null;
  search: ExperimentalSidebarNavigationItem | null;
  more: readonly ExperimentalSidebarNavigationItem[];
}

export function splitNavigationItems(
  items: readonly ExperimentalSidebarNavigationItem[],
): WorkspaceNavigationItems {
  const newWorkspace =
    items.find((item) => item.action.kind === "new-thread") ?? null;
  const search =
    items.find((item) => item.action.kind === "search-threads") ?? null;
  return {
    newWorkspace,
    search,
    more: items.filter((item) => item !== newWorkspace && item !== search),
  };
}

export function moreMenuLabel(
  more: readonly ExperimentalSidebarNavigationItem[],
): string {
  const badges = more.flatMap((item) =>
    item.badge?.label ? [item.badge.label] : [],
  );
  return badges.length === 0 ? "More" : `More, ${badges.join(", ")}`;
}

export function rowLabel(
  label: string,
  shortcut: ExperimentalSidebarNavigationItem["shortcut"],
): string {
  return shortcut === null ? label : `${label} (${shortcut.label})`;
}
