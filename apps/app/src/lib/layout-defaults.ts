import { useEffect } from "react";
import { atom, useSetAtom } from "jotai";
import { atomWithStorage } from "jotai/utils";
import { BRAND } from "@bb/config/brand";
import { createLocalStorageEnumStorage } from "@/lib/browser-storage";

export interface LayoutDefaults {
  sidebarDefaultWidth: number;
  sidePanelDefaultWidthPercent: number;
}

export const BB_LAYOUT_DEFAULTS: LayoutDefaults = {
  sidebarDefaultWidth: 320,
  sidePanelDefaultWidthPercent: 50,
};

export type LayoutFlavor = "brand" | "bb";

const BRAND_PLUGIN_IDS: ReadonlySet<string> = new Set(BRAND.bundledPluginIds);

function isLayoutFlavor(value: string): value is LayoutFlavor {
  return value === "brand" || value === "bb";
}

export const layoutFlavorAtom = atomWithStorage<LayoutFlavor>(
  "multiplex.layoutDefaults",
  "brand",
  createLocalStorageEnumStorage(isLayoutFlavor),
  { getOnInit: true },
);

export const layoutDefaultsAtom = atom<LayoutDefaults>((get) =>
  get(layoutFlavorAtom) === "brand" ? BRAND.layout : BB_LAYOUT_DEFAULTS,
);

export function layoutFlavorForThreadList(
  pluginId: string | null,
): LayoutFlavor {
  return pluginId !== null && BRAND_PLUGIN_IDS.has(pluginId) ? "brand" : "bb";
}

export function useLayoutDefaultsFromThreadList(
  pluginId: string | null | undefined,
): void {
  const setFlavor = useSetAtom(layoutFlavorAtom);
  useEffect(() => {
    if (pluginId === undefined) return;
    setFlavor(layoutFlavorForThreadList(pluginId));
  }, [pluginId, setFlavor]);
}
