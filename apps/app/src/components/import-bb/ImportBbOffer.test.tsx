// @vitest-environment jsdom

import { BRAND } from "@bb/config/brand";
import type {
  MultiplexImportBbResult,
  MultiplexImportBbStatus,
} from "@bb/server-contract";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import {
  ImportBbOnboardingCard,
  ImportBbSettingsContent,
} from "./ImportBbOffer";
import {
  importBbNeedsOverwrite,
  shouldOfferImportBb,
} from "./import-bb-queries";

afterEach(() => {
  cleanup();
});

const AVAILABLE: MultiplexImportBbStatus = {
  available: true,
  bbDataDir: "/Users/me/.bb",
  sizeBytes: 5 * 1024 * 1024,
  alreadyImported: false,
};

describe("shouldOfferImportBb", () => {
  it("offers only when bb data exists and was not imported", () => {
    expect(shouldOfferImportBb(AVAILABLE)).toBe(true);
    expect(shouldOfferImportBb(undefined)).toBe(false);
    expect(shouldOfferImportBb({ ...AVAILABLE, available: false })).toBe(false);
    expect(shouldOfferImportBb({ ...AVAILABLE, alreadyImported: true })).toBe(
      false,
    );
  });
});

describe("importBbNeedsOverwrite", () => {
  it("detects the server's overwrite-required failures", () => {
    expect(
      importBbNeedsOverwrite({
        ok: false,
        copied: [],
        skipped: [],
        error:
          "Multiplex already has projects or threads. Pass overwrite to replace them.",
      }),
    ).toBe(true);
    expect(
      importBbNeedsOverwrite({
        ok: false,
        copied: [],
        skipped: [],
        error: "disk full",
      }),
    ).toBe(false);
    expect(importBbNeedsOverwrite({ ok: true, copied: [], skipped: [] })).toBe(
      false,
    );
  });
});

function renderCard(result: MultiplexImportBbResult | null): boolean[] {
  const imports: boolean[] = [];
  render(
    <ImportBbOnboardingCard
      status={AVAILABLE}
      result={result}
      pending={false}
      onImport={(overwrite) => imports.push(overwrite)}
    />,
  );
  return imports;
}

describe("ImportBbOnboardingCard", () => {
  it("names the bb data folder and imports without overwrite first", () => {
    const imports = renderCard(null);
    expect(
      screen.getByText(`Import from ${BRAND.upstream.productName}`),
    ).toBeTruthy();
    expect(screen.getByText(/\/Users\/me\/\.bb/u)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Import" }));
    expect(imports).toEqual([false]);
  });

  it("offers to replace existing data when the server asks for overwrite", () => {
    const imports = renderCard({
      ok: false,
      copied: [],
      skipped: [],
      error: "bb data was already imported. Pass overwrite to import it again.",
    });
    expect(screen.getByRole("status").textContent).toContain("Pass overwrite");
    fireEvent.click(screen.getByRole("button", { name: /Replace with/u }));
    expect(imports).toEqual([true]);
  });

  it("tells the user to restart after a staged import and hides the button", () => {
    renderCard({
      ok: true,
      copied: ["bb.db"],
      skipped: [],
      restartRequired: true,
    });
    expect(screen.getByRole("status").textContent).toContain(
      `Quit ${BRAND.productName} and open it again`,
    );
    expect(screen.queryByRole("button")).toBeNull();
  });
});

describe("ImportBbSettingsContent", () => {
  it("shows the import as a settings row", () => {
    render(
      <ImportBbSettingsContent
        status={AVAILABLE}
        result={null}
        pending
        onImport={() => {}}
      />,
    );
    const button = screen.getByRole("button", { name: "Importing…" });
    expect(button).toHaveProperty("disabled", true);
  });
});
