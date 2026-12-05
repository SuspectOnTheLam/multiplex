import { describe, expect, it } from "vitest";
import { shouldOpenInspector } from "./auto-open.js";

describe("shouldOpenInspector", () => {
  const base = {
    environmentId: "env-a",
    opened: [] as string[],
    panelOpen: false,
    windowWidth: 1440,
  };

  it("opens the inspector the first time a workspace is shown in a wide window", () => {
    expect(shouldOpenInspector(base)).toBe(true);
  });

  it("leaves it alone once opened for that workspace, when a panel is already open, or in a narrow window", () => {
    expect(shouldOpenInspector({ ...base, opened: ["env-a"] })).toBe(false);
    expect(shouldOpenInspector({ ...base, panelOpen: true })).toBe(false);
    expect(shouldOpenInspector({ ...base, windowWidth: 1024 })).toBe(false);
    expect(shouldOpenInspector({ ...base, environmentId: null })).toBe(false);
  });
});
