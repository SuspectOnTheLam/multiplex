import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { writeServerImportFile } from "@bb/server-archive";
import {
  canStartDaemonWithServer,
  superviseBbAppStart,
  terminateManagedFullStackProcesses,
} from "../src/launcher.js";
import type {
  BbAppStartContext,
  ManagedFullStackProcesses,
  ManagedProcessName,
  ManagedProcessRun,
  NamedProcessExitResult,
  ProcessExitResult,
} from "../src/launcher.js";

type ResolveExit = (result: NamedProcessExitResult) => void;

const scratchDirs: string[] = [];

afterEach(() => {
  for (const dir of scratchDirs.splice(0)) {
    rmSync(dir, { force: true, recursive: true });
  }
});

class FakeManagedProcessRun implements ManagedProcessRun {
  readonly exit: Promise<NamedProcessExitResult>;
  readonly terminationSignals: NodeJS.Signals[] = [];
  running = true;
  private resolveExit: ResolveExit = () => undefined;

  constructor(readonly processName: ManagedProcessName) {
    this.exit = new Promise<NamedProcessExitResult>((resolvePromise) => {
      this.resolveExit = resolvePromise;
    });
  }

  exitWith(result: ProcessExitResult): void {
    if (!this.running) {
      return;
    }
    this.running = false;
    this.resolveExit({ processName: this.processName, result });
  }

  async terminate(signal: NodeJS.Signals): Promise<void> {
    this.terminationSignals.push(signal);
    this.exitWith({ code: null, signal });
  }
}

function scratchDir(): string {
  const dir = mkdtempSync(join(tmpdir(), "bb-app-parallel-"));
  scratchDirs.push(dir);
  return dir;
}

function createTestStartContext(): BbAppStartContext {
  return {
    appDistDir: "/tmp/bb-app-parallel-test/app/dist",
    appVersion: "0.0.0-test",
    configFile: "/tmp/bb-app-parallel-test/config.json",
    daemonBundleDir: "/tmp/bb-app-parallel-test/host-daemon/dist",
    daemonEntry: "/tmp/bb-app-parallel-test/host-daemon/dist/daemon-bundle.mjs",
    daemonLockDir: "/tmp/bb-app-parallel-test/daemon.lock.lock",
    daemonLockFile: "/tmp/bb-app-parallel-test/daemon.lock",
    daemonPort: 39887,
    dataDir: "/tmp/bb-app-parallel-test",
    dbPath: "/tmp/bb-app-parallel-test/bb.db",
    envFile: "/tmp/bb-app-parallel-test/env.json",
    logDir: "/tmp/bb-app-parallel-test/logs",
    packageRoot: "/tmp/bb-app-parallel-test/package",
    serverEntry: "/tmp/bb-app-parallel-test/server/dist/index.js",
    serverPort: 39886,
    serverUrl: "http://127.0.0.1:39886",
  };
}

async function waitFor(condition: () => boolean, label: string): Promise<void> {
  for (let attempt = 0; attempt < 500; attempt += 1) {
    if (condition()) {
      return;
    }
    await new Promise<void>((resolvePromise) => {
      setTimeout(resolvePromise, 1);
    });
  }
  throw new Error(`Timed out waiting for ${label}`);
}

async function captureOutput(
  stream: NodeJS.WriteStream,
  run: () => Promise<void>,
): Promise<string> {
  const chunks: string[] = [];
  const write = vi.spyOn(stream, "write").mockImplementation((chunk) => {
    chunks.push(typeof chunk === "string" ? chunk : chunk.toString());
    return true;
  });
  try {
    await run();
  } finally {
    write.mockRestore();
  }
  return chunks.join("");
}

function createDeferred(): { promise: Promise<void>; resolve: () => void } {
  let resolve: () => void = () => undefined;
  const promise = new Promise<void>((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
}

const unexpectedStart = async (): Promise<ManagedProcessRun> => {
  throw new Error("Unexpected start");
};

function baseSuperviseArgs(processes: ManagedFullStackProcesses) {
  return {
    context: createTestStartContext(),
    delayMilliseconds: async () => undefined,
    findMachineService: async () => null,
    processes,
    readServerMoveMarkers: async () => ({
      movedFile: null,
      pendingMoveImport: false,
    }),
    readServerMovedFile: async () => null,
    serverBindHost: "127.0.0.1" as const,
    serverListenerUrl: "http://127.0.0.1:39886",
    startMovedDaemon: async () => unexpectedStart(),
    startMovedResponder: async () => {
      throw new Error("Unexpected moved responder");
    },
    waitForMarkerPoll: () => new Promise<void>(() => undefined),
  };
}

describe("parallel server and host daemon boot", () => {
  it("spawns the daemon with the server and reports ready only after both", async () => {
    const processes: ManagedFullStackProcesses = {
      daemonRun: null,
      serverRun: null,
    };
    const events: string[] = [];
    const serverHealthy = createDeferred();
    const daemonConnected = createDeferred();
    let shutdownRequested = false;
    let restartStarterPrepared = 0;

    await captureOutput(process.stdout, async () => {
      const supervision = superviseBbAppStart({
        ...baseSuperviseArgs(processes),
        isShutdownRequested: () => shutdownRequested,
        onRuntimeReady: () => {
          events.push("runtime ready");
        },
        prepareFullStack: async () => ({
          prepareDaemon: async () => {
            restartStarterPrepared += 1;
            return unexpectedStart;
          },
          prepareParallelDaemon: async (serverReady) => async () => {
            events.push("daemon spawned");
            const run = new FakeManagedProcessRun("daemon");
            processes.daemonRun = run;
            await serverReady;
            events.push("daemon saw server ready");
            await daemonConnected.promise;
            events.push("daemon connected");
            return run;
          },
          startServer: async () => {
            events.push("server spawned");
            const run = new FakeManagedProcessRun("server");
            processes.serverRun = run;
            await serverHealthy.promise;
            events.push("server healthy");
            return run;
          },
        }),
        shutdown: async () => {
          throw new Error("Unexpected startup failure");
        },
      });

      await waitFor(
        () => events.includes("daemon spawned"),
        "the parallel daemon spawn",
      );
      expect(events).toEqual(["server spawned", "daemon spawned"]);
      serverHealthy.resolve();
      await waitFor(
        () => events.includes("daemon saw server ready"),
        "the daemon gate",
      );
      expect(events).not.toContain("runtime ready");
      daemonConnected.resolve();
      await waitFor(() => events.includes("runtime ready"), "runtime ready");
      expect(restartStarterPrepared).toBe(1);
      shutdownRequested = true;
      await terminateManagedFullStackProcesses({
        processes,
        signal: "SIGTERM",
      });
      await supervision;
    });

    expect(events).toEqual([
      "server spawned",
      "daemon spawned",
      "server healthy",
      "daemon saw server ready",
      "daemon connected",
      "runtime ready",
    ]);
  });

  it("stops the early daemon when the server fails to become healthy", async () => {
    const processes: ManagedFullStackProcesses = {
      daemonRun: null,
      serverRun: null,
    };
    const events: string[] = [];
    let daemonRun: FakeManagedProcessRun | null = null;
    let gateError: unknown = null;
    const previousExitCode = process.exitCode;

    const output = await captureOutput(process.stdout, async () => {
      const result = await superviseBbAppStart({
        ...baseSuperviseArgs(processes),
        isShutdownRequested: () => false,
        onRuntimeReady: () => {
          events.push("runtime ready");
        },
        prepareFullStack: async () => ({
          prepareDaemon: async () => unexpectedStart,
          prepareParallelDaemon: async (serverReady) => async () => {
            const run = new FakeManagedProcessRun("daemon");
            daemonRun = run;
            processes.daemonRun = run;
            try {
              await serverReady;
            } catch (error) {
              gateError = error;
              await run.terminate("SIGTERM");
              throw error;
            }
            return run;
          },
          startServer: async () => {
            await new Promise<void>((resolvePromise) => {
              setTimeout(resolvePromise, 5);
            });
            throw new Error("server exited");
          },
        }),
        shutdown: async (signal) => {
          events.push(`shutdown ${signal}`);
          await terminateManagedFullStackProcesses({ processes, signal });
        },
      });
      expect(result).toBe("stopped");
    });
    process.exitCode = previousExitCode;

    expect(output).toContain("Server failed to start");
    expect(events).toEqual(["shutdown SIGTERM"]);
    expect(gateError).toBeInstanceOf(Error);
    expect(daemonRun).not.toBeNull();
    expect(daemonRun!.running).toBe(false);
  });

  it("keeps the sequential order when the daemon cannot start early", async () => {
    const processes: ManagedFullStackProcesses = {
      daemonRun: null,
      serverRun: null,
    };
    const events: string[] = [];
    let shutdownRequested = false;

    await captureOutput(process.stdout, async () => {
      const supervision = superviseBbAppStart({
        ...baseSuperviseArgs(processes),
        isShutdownRequested: () => shutdownRequested,
        onRuntimeReady: () => {
          events.push("runtime ready");
        },
        prepareFullStack: async () => ({
          prepareDaemon: async () => async () => {
            events.push("daemon spawned");
            const run = new FakeManagedProcessRun("daemon");
            processes.daemonRun = run;
            return run;
          },
          prepareParallelDaemon: async () => null,
          startServer: async () => {
            events.push("server healthy");
            const run = new FakeManagedProcessRun("server");
            processes.serverRun = run;
            return run;
          },
        }),
        shutdown: async () => {
          throw new Error("Unexpected startup failure");
        },
      });
      await waitFor(() => events.includes("runtime ready"), "runtime ready");
      shutdownRequested = true;
      await terminateManagedFullStackProcesses({
        processes,
        signal: "SIGTERM",
      });
      await supervision;
    });

    expect(events).toEqual([
      "server healthy",
      "daemon spawned",
      "runtime ready",
    ]);
  });
});

describe("canStartDaemonWithServer", () => {
  function enrolledDataDir(): string {
    const dataDir = scratchDir();
    writeFileSync(
      join(dataDir, "auth.json"),
      JSON.stringify({ hostId: "host-1", hostKey: "key" }),
    );
    writeFileSync(join(dataDir, "local-access-token"), "secret\n");
    return dataDir;
  }

  it("allows an enrolled data dir with no pending import", async () => {
    await expect(
      canStartDaemonWithServer({ dataDir: enrolledDataDir(), env: {} }),
    ).resolves.toBe(true);
  });

  it("refuses before the host is enrolled", async () => {
    const dataDir = enrolledDataDir();
    rmSync(join(dataDir, "auth.json"));
    await expect(canStartDaemonWithServer({ dataDir, env: {} })).resolves.toBe(
      false,
    );
  });

  it("refuses before the server created its local access token", async () => {
    const dataDir = enrolledDataDir();
    rmSync(join(dataDir, "local-access-token"));
    await expect(canStartDaemonWithServer({ dataDir, env: {} })).resolves.toBe(
      false,
    );
  });

  it("refuses while an import from bb is staged", async () => {
    const dataDir = enrolledDataDir();
    mkdirSync(join(dataDir, "import-bb", "pending"), { recursive: true });
    await expect(canStartDaemonWithServer({ dataDir, env: {} })).resolves.toBe(
      false,
    );
  });

  it("refuses while a server import is finishing", async () => {
    const dataDir = enrolledDataDir();
    await writeServerImportFile(dataDir, {
      version: 1,
      kind: "manual",
      moveId: null,
      activationToken: null,
      sourceDataDir: "/home/desk/.bb",
      sourceServerHostId: "host-desk",
      targetHostId: null,
      serverUrl: "http://127.0.0.1:39886",
      importedEntries: ["bb.db"],
      createdAt: 1_757_000_100_000,
      fixupsAppliedAt: null,
    });
    await expect(canStartDaemonWithServer({ dataDir, env: {} })).resolves.toBe(
      false,
    );
  });

  it("honors MX_PARALLEL_BOOT=0", async () => {
    await expect(
      canStartDaemonWithServer({
        dataDir: enrolledDataDir(),
        env: { MX_PARALLEL_BOOT: "0" },
      }),
    ).resolves.toBe(false);
  });
});
