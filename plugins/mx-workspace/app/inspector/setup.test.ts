import { describe, expect, it } from "vitest";
import { foldSetupState, formatDuration, NO_SETUP } from "./setup.js";

function provisioning(
  provisioningId: string,
  status: string,
  entries: {
    type: string;
    key: string;
    text: string;
    startedAt?: number;
    metadata?: Record<string, unknown>;
  }[],
  createdAt = 1,
) {
  return {
    type: "system/thread-provisioning",
    createdAt,
    data: { provisioningId, status, environmentId: "env-a", entries },
  };
}

describe("foldSetupState", () => {
  it("reports no setup when the chat has no provisioning events", () => {
    expect(foldSetupState([])).toEqual(NO_SETUP);
  });

  it("collects setup output in order across event batches", () => {
    const state = foldSetupState([
      provisioning("p1", "active", [
        { type: "step", key: "workspace-path", text: "Using workspace" },
        {
          type: "step",
          key: "setup-started",
          text: "Running .bb-env-setup.sh",
          startedAt: 1000,
        },
        { type: "output", key: "setup-output-2", text: "second" },
        { type: "output", key: "setup-output-1", text: "first" },
      ]),
      provisioning("p1", "completed", [
        { type: "output", key: "setup-output-10", text: "tenth" },
        {
          type: "step",
          key: "setup-completed",
          text: ".bb-env-setup.sh finished",
          startedAt: 9200,
        },
      ]),
    ]);
    expect(state).toEqual({
      status: "finished",
      title: ".bb-env-setup.sh finished",
      lines: ["first", "second", "tenth"],
      durationMs: 8200,
    });
  });

  it("takes the duration the host reported for the finished step", () => {
    const state = foldSetupState([
      provisioning("p1", "completed", [
        { type: "step", key: "setup-started", text: "Running", startedAt: 50 },
        {
          type: "step",
          key: "setup-completed",
          text: "finished",
          startedAt: 50,
          metadata: { durationMs: 8200 },
        },
      ]),
    ]);
    expect(state.durationMs).toBe(8200);
    expect(
      foldSetupState([
        provisioning("p1", "completed", [
          {
            type: "step",
            key: "setup-started",
            text: "Running",
            startedAt: 50,
          },
          { type: "step", key: "setup-completed", text: "done", startedAt: 50 },
        ]),
      ]).durationMs,
    ).toBeNull();
  });

  it("is running while the script runs and provisioning is active", () => {
    expect(
      foldSetupState([
        provisioning("p1", "active", [
          { type: "step", key: "setup-started", text: "Running" },
        ]),
      ]).status,
    ).toBe("running");
  });

  it("reports failure and cancellation", () => {
    expect(
      foldSetupState([
        provisioning("p1", "failed", [
          { type: "step", key: "setup-started", text: "Running" },
          { type: "step", key: "setup-failed", text: "failed" },
        ]),
      ]).status,
    ).toBe("failed");
    expect(
      foldSetupState([
        provisioning("p1", "cancelled", [
          { type: "step", key: "setup-started", text: "Running" },
        ]),
      ]).status,
    ).toBe("cancelled");
    expect(
      foldSetupState([
        provisioning("p1", "failed", [
          { type: "step", key: "setup-started", text: "Running" },
        ]),
      ]).status,
    ).toBe("failed");
  });

  it("is pending before setup starts and not run when provisioning finished without it", () => {
    expect(foldSetupState([provisioning("p1", "active", [])]).status).toBe(
      "pending",
    );
    expect(foldSetupState([provisioning("p1", "completed", [])]).status).toBe(
      "not-run",
    );
  });

  it("only reads the latest provisioning attempt and ignores malformed rows", () => {
    const state = foldSetupState([
      provisioning("old", "failed", [
        { type: "step", key: "setup-failed", text: "failed" },
        { type: "output", key: "setup-output-1", text: "old output" },
      ]),
      { type: "system/thread-provisioning", createdAt: 2, data: { nope: 1 } },
      { type: "turn/started", createdAt: 3, data: {} },
      provisioning("new", "completed", [
        { type: "step", key: "setup-completed", text: "finished" },
      ]),
    ]);
    expect(state.status).toBe("finished");
    expect(state.lines).toEqual([]);
  });
});

describe("formatDuration", () => {
  it("formats short and long durations", () => {
    expect(formatDuration(450)).toBe("450ms");
    expect(formatDuration(8200)).toBe("8.2s");
    expect(formatDuration(60_000)).toBe("1m");
    expect(formatDuration(124_000)).toBe("2m 4s");
  });
});
