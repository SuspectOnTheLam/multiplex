import { describe, expect, it } from "vitest";
import {
  describeImportBbResult,
  describeImportBbStatus,
} from "../commands/import-bb.js";

describe("multiplex import-bb output", () => {
  it("describes what can be imported", () => {
    expect(
      describeImportBbStatus({
        available: true,
        bbDataDir: "/Users/me/.bb",
        sizeBytes: 3 * 1024 * 1024,
        alreadyImported: false,
      }),
    ).toBe("bb data at /Users/me/.bb (3.0 MB) can be imported.");
    expect(
      describeImportBbStatus({
        available: false,
        bbDataDir: null,
        sizeBytes: 0,
        alreadyImported: false,
      }),
    ).toBe("No bb data directory was found on this computer.");
    expect(
      describeImportBbStatus({
        available: true,
        bbDataDir: "/Users/me/.bb",
        sizeBytes: 1,
        alreadyImported: true,
        pendingRestart: true,
      }),
    ).toBe(
      "bb data is copied and waiting: restart Multiplex to finish importing.",
    );
  });

  it("tells the person to restart after a staged import", () => {
    expect(
      describeImportBbResult({
        ok: true,
        copied: ["bb.db", "config.json"],
        skipped: ["telemetry-id-v2"],
        restartRequired: true,
      }),
    ).toEqual([
      "Copied 2 items from bb; bb's data was not changed.",
      "Left out: telemetry-id-v2",
      "Restart Multiplex to finish importing. Multiplex connect and Multiplex account stay off until you run `multiplex server allow-connect`.",
    ]);
    expect(
      describeImportBbResult({
        ok: false,
        copied: [],
        skipped: [],
        error: "x",
      }),
    ).toEqual([]);
  });
});
