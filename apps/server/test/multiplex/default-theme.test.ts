import { BRAND } from "@bb/config/brand";
import {
  getStoredFaviconColor,
  getStoredThemeId,
  setStoredAppearance,
} from "@bb/db";
import { createMigratedConnection } from "@bb/db/testing";
import { defaultAppTheme } from "@bb/domain";
import { describe, expect, it } from "vitest";
import { selectDefaultThemeForNewInstall } from "../../src/services/multiplex/default-theme.js";

describe("default theme for new installs", () => {
  it("selects the Multiplex theme when the database is new", () => {
    const db = createMigratedConnection();

    expect(
      selectDefaultThemeForNewInstall({ db, databaseExisted: false }),
    ).toBe(true);

    expect(getStoredThemeId(db)).toBe(BRAND.defaultThemeId);
    expect(BRAND.defaultThemeId).toBe("plugin:mx-theme:multiplex");
    expect(getStoredFaviconColor(db)).toBe(defaultAppTheme.faviconColor);
  });

  it("leaves an existing database alone, so a bb import on bb's default palette keeps it", () => {
    const db = createMigratedConnection();

    expect(selectDefaultThemeForNewInstall({ db, databaseExisted: true })).toBe(
      false,
    );

    expect(getStoredThemeId(db)).toBe(defaultAppTheme.themeId);
  });

  it("keeps a theme an imported database already chose", () => {
    const db = createMigratedConnection();
    setStoredAppearance(db, { themeId: "nord", faviconColor: "teal" });

    selectDefaultThemeForNewInstall({ db, databaseExisted: true });

    expect(getStoredThemeId(db)).toBe("nord");
    expect(getStoredFaviconColor(db)).toBe("teal");
  });
});
