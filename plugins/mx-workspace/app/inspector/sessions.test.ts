import { describe, expect, it } from "vitest";
import { isLive, latestSession, sessionLabel } from "./sessions.js";

function session(
  id: string,
  title: string,
  createdAt: number,
  status = "running",
  exitCode: number | null = null,
) {
  return { id, title, status, exitCode, createdAt };
}

describe("latestSession", () => {
  it("picks the newest terminal with the title", () => {
    const sessions = [
      session("a", "Run", 1, "exited", 0),
      session("b", "Run", 3),
      session("c", "Setup", 5),
    ];
    expect(latestSession(sessions, "Run")?.id).toBe("b");
    expect(latestSession(sessions, "Shell")).toBeNull();
  });
});

describe("sessionLabel", () => {
  it("names running and exited terminals", () => {
    expect(isLive(session("a", "Run", 1, "starting"))).toBe(true);
    expect(isLive(null)).toBe(false);
    expect(sessionLabel(session("a", "Run", 1))).toBe("Running");
    expect(sessionLabel(session("a", "Run", 1, "exited", 0))).toBe("Exited");
    expect(sessionLabel(session("a", "Run", 1, "exited", 2))).toBe(
      "Exited with code 2",
    );
    expect(sessionLabel(session("a", "Run", 1, "closed", null))).toBe(
      "Stopped",
    );
  });
});
