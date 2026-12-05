import { experimental_createHostEntryHarness } from "@get-bb/plugin-sdk/testing/host";
import { describe, expect, it, vi } from "vitest";
import {
  containingPath,
  createLsofRunner,
  createWorkspaceHostEntry,
  findListeningPorts,
  matchListeners,
  parseLsofCwds,
  parseLsofListeners,
} from "./host.js";

const LISTEN_OUTPUT = [
  "p101",
  "cnode",
  "f23",
  "n*:5173",
  "f24",
  "n[::1]:5173",
  "p202",
  "cpostgres",
  "f7",
  "n127.0.0.1:5432",
  "p303",
  "cpython3",
  "f3",
  "nlocalhost:8000",
  "f4",
  "nweird",
  "",
].join("\n");

const CWD_OUTPUT = [
  "p101",
  "fcwd",
  "n/w/env-a/apps/web",
  "p202",
  "fcwd",
  "n/usr/local/var",
  "p303",
  "fcwd",
  "n/w/env-b",
  "",
].join("\n");

describe("parseLsofListeners", () => {
  it("reads pid, command, address and port from lsof field output", () => {
    expect(parseLsofListeners(LISTEN_OUTPUT)).toEqual([
      { pid: 101, command: "node", address: "*", port: 5173 },
      { pid: 101, command: "node", address: "::1", port: 5173 },
      { pid: 202, command: "postgres", address: "127.0.0.1", port: 5432 },
      { pid: 303, command: "python3", address: "localhost", port: 8000 },
    ]);
  });
});

describe("parseLsofCwds", () => {
  it("maps each pid to its working directory", () => {
    expect([...parseLsofCwds(CWD_OUTPUT)]).toEqual([
      [101, "/w/env-a/apps/web"],
      [202, "/usr/local/var"],
      [303, "/w/env-b"],
    ]);
  });
});

describe("containingPath", () => {
  it("matches the workspace itself and paths below it, not siblings", () => {
    expect(containingPath("/w/env-a", ["/w/env-a/"])).toBe("/w/env-a");
    expect(containingPath("/w/env-a/x", ["/w/env-a"])).toBe("/w/env-a");
    expect(containingPath("/w/env-ab", ["/w/env-a"])).toBeNull();
    expect(containingPath("/w/env-a/x", ["/w", "/w/env-a"])).toBe("/w/env-a");
  });
});

describe("matchListeners", () => {
  it("keeps one row per pid and port inside the workspace, sorted by port", () => {
    expect(
      matchListeners(
        parseLsofListeners(LISTEN_OUTPUT),
        parseLsofCwds(CWD_OUTPUT),
        ["/w/env-a"],
      ),
    ).toEqual([
      {
        pid: 101,
        command: "node",
        address: "*",
        port: 5173,
        path: "/w/env-a",
      },
    ]);
  });
});

describe("findListeningPorts", () => {
  it("asks lsof for listeners, then for the working directories of their pids", async () => {
    const runLsof = vi
      .fn()
      .mockResolvedValueOnce(LISTEN_OUTPUT)
      .mockResolvedValueOnce(CWD_OUTPUT);
    await expect(findListeningPorts(runLsof, ["/w/env-b"])).resolves.toEqual({
      supported: true,
      ports: [
        {
          pid: 303,
          command: "python3",
          address: "localhost",
          port: 8000,
          path: "/w/env-b",
        },
      ],
    });
    expect(runLsof).toHaveBeenNthCalledWith(1, [
      "-nP",
      "-iTCP",
      "-sTCP:LISTEN",
      "-F",
      "pcn",
    ]);
    expect(runLsof).toHaveBeenNthCalledWith(2, [
      "-a",
      "-d",
      "cwd",
      "-p",
      "101,202,303",
      "-F",
      "pn",
    ]);
  });

  it("returns nothing without asking twice when nothing listens", async () => {
    const runLsof = vi.fn().mockResolvedValue("");
    await expect(findListeningPorts(runLsof, ["/w"])).resolves.toEqual({
      supported: true,
      ports: [],
    });
    expect(runLsof).toHaveBeenCalledOnce();
  });

  it("reports unsupported when lsof is unavailable", async () => {
    await expect(findListeningPorts(async () => null, ["/w"])).resolves.toEqual(
      { supported: false, ports: [] },
    );
  });
});

describe("createLsofRunner", () => {
  it("uses lsof's full path on macOS and treats exit code 1 as no matches", async () => {
    const exec = vi
      .fn()
      .mockRejectedValue(
        Object.assign(new Error("exit 1"), { code: 1, stdout: "p9\n" }),
      );
    const run = createLsofRunner("darwin", exec);
    await expect(run(["-v"])).resolves.toBe("p9\n");
    expect(exec).toHaveBeenCalledWith("/usr/sbin/lsof", ["-v"]);
  });

  it("is unavailable when lsof is missing or on Windows", async () => {
    const missing = vi
      .fn()
      .mockRejectedValue(Object.assign(new Error("nope"), { code: "ENOENT" }));
    await expect(
      createLsofRunner("linux", missing)(["-v"]),
    ).resolves.toBeNull();
    const exec = vi.fn();
    await expect(createLsofRunner("win32", exec)(["-v"])).resolves.toBeNull();
    expect(exec).not.toHaveBeenCalled();
  });
});

describe("workspace host entry", () => {
  it("answers listeningPorts through the host RPC", async () => {
    const harness = experimental_createHostEntryHarness(
      createWorkspaceHostEntry(async (args) =>
        args.includes("-sTCP:LISTEN") ? LISTEN_OUTPUT : CWD_OUTPUT,
      ),
    );
    await expect(
      harness.experimental_call("listeningPorts", { paths: ["/w/env-a"] }),
    ).resolves.toMatchObject({ supported: true, ports: [{ port: 5173 }] });
    await harness.experimental_dispose();
  });
});
