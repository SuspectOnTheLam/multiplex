// @vitest-environment jsdom

import { createStore } from "jotai";
import { RESET } from "jotai/utils";
import { afterEach, describe, expect, it } from "vitest";
import { BRAND } from "@bb/config/brand";
import { secondaryPanelWidthPercentAtom } from "@/components/secondary-panel/threadSecondaryPanelAtoms";
import {
  BB_LAYOUT_DEFAULTS,
  layoutDefaultsAtom,
  layoutFlavorAtom,
  layoutFlavorForThreadList,
} from "./layout-defaults";

afterEach(() => {
  window.localStorage.clear();
});

describe("layout defaults", () => {
  it("keeps bb's sizes unless a Multiplex thread list is the one shown", () => {
    expect(layoutFlavorForThreadList("mx-workspace")).toBe("brand");
    expect(layoutFlavorForThreadList("thread-list")).toBe("bb");
    expect(layoutFlavorForThreadList("my-list")).toBe("bb");
    expect(layoutFlavorForThreadList(null)).toBe("bb");
    expect(BB_LAYOUT_DEFAULTS).toEqual({
      sidebarDefaultWidth: 320,
      sidePanelDefaultWidthPercent: 50,
    });
  });

  it("sizes the side panel from the shown list until the user resizes it", () => {
    const store = createStore();
    expect(store.get(layoutDefaultsAtom)).toEqual(BRAND.layout);
    expect(store.get(secondaryPanelWidthPercentAtom)).toBe(
      BRAND.layout.sidePanelDefaultWidthPercent,
    );
    store.set(layoutFlavorAtom, "bb");
    expect(store.get(secondaryPanelWidthPercentAtom)).toBe(50);
    store.set(secondaryPanelWidthPercentAtom, 41);
    store.set(layoutFlavorAtom, "brand");
    expect(store.get(secondaryPanelWidthPercentAtom)).toBe(41);
    store.set(secondaryPanelWidthPercentAtom, RESET);
    expect(store.get(secondaryPanelWidthPercentAtom)).toBe(
      BRAND.layout.sidePanelDefaultWidthPercent,
    );
  });
});
