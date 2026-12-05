import fs from "node:fs/promises";
import type { AgentRuntime } from "@bb/agent-runtime";
import type { HostDaemonDaemonWsMessage } from "@bb/host-daemon-contract";
import type { HostWorkspace } from "@bb/host-workspace";
import { makeTempDir } from "@bb/test-helpers";
import { getNativeState } from "@multiplex/native";
import { describe, expect, it, vi } from "vitest";
import { RuntimeManager } from "../runtime-manager.js";
import {
  createNativeTerminalPtyAdapter,
  loadNativePtyAddon,
  nodePtyEnvironmentPairs,
} from "./native-pty-adapter.js";
import {
  consumePrimaryDeviceAttributesQueries,
  consumePrimaryDeviceAttributesQueryBytes,
  nodePtyAdapter,
  TerminalManager,
  type PendingPrimaryDeviceAttributesQuery,
  type TerminalPtyAdapter,
} from "./terminal-manager.js";

type TerminalOutputMessage = Extract<
  HostDaemonDaemonWsMessage,
  { type: "terminal.output" }
>;
type TerminalExitedMessage = Extract<
  HostDaemonDaemonWsMessage,
  { type: "terminal.exited" }
>;

interface TerminalRun {
  exited: TerminalExitedMessage;
  messages: HostDaemonDaemonWsMessage[];
  output: Buffer;
  replay: Buffer;
}

interface RunTerminalArgs {
  adapter: TerminalPtyAdapter;
  command: string;
  cwd: string;
  afterOpen?: (control: TerminalControl) => Promise<void>;
}

interface TerminalControl {
  input(text: string): Promise<void>;
  manager: TerminalManager;
  outputText(): string;
  terminalId: string;
  waitForOutput(text: string): Promise<void>;
}

const nativeState = getNativeState({ fresh: true });
const nativeAddon = loadNativePtyAddon();
const realPtyPlatform = process.platform === "darwin";
const describeParity = describe.runIf(realPtyPlatform && nativeAddon !== null);
const TERMINAL_ID = "term-parity";

function nativeAdapter(): TerminalPtyAdapter {
  if (nativeAddon === null) {
    throw new Error("native PTY addon is not available");
  }
  return createNativeTerminalPtyAdapter({
    addon: nativeAddon,
    fallback: {
      spawn: () => {
        throw new Error("native spawn fell back to node-pty");
      },
    },
  });
}

function unusedRuntime(): AgentRuntime {
  throw new Error("terminal parity tests do not start agents");
}

function unusedWorkspace(): Promise<HostWorkspace> {
  throw new Error("terminal parity tests do not open workspaces");
}

function outputOf(messages: readonly HostDaemonDaemonWsMessage[]): Buffer {
  return Buffer.concat(
    messages
      .filter(
        (message): message is TerminalOutputMessage =>
          message.type === "terminal.output",
      )
      .map((message) => Buffer.from(message.chunk.dataBase64, "base64")),
  );
}

async function waitFor(
  predicate: () => boolean,
  describeState: () => string,
  timeoutMs = 10_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!predicate()) {
    if (Date.now() > deadline) {
      throw new Error(`Timed out: ${describeState()}`);
    }
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

async function runTerminal(args: RunTerminalArgs): Promise<TerminalRun> {
  const messages: HostDaemonDaemonWsMessage[] = [];
  const manager = new TerminalManager({
    logger: { debug: vi.fn(), error: vi.fn(), info: vi.fn(), warn: vi.fn() },
    ptyAdapter: args.adapter,
    resolveShell: async () => "/bin/sh",
    runtimeManager: new RuntimeManager({
      createRuntime: unusedRuntime,
      provisionWorkspace: unusedWorkspace,
    }),
    sendMessage: (message) => {
      messages.push(message);
      if (message.type === "terminal.output") {
        setImmediate(() => {
          void manager.handleMessage({
            type: "terminal.ack",
            terminalId: TERMINAL_ID,
            nextSeq: message.chunk.seq + 1,
          });
        });
      }
      return true;
    },
  });
  await manager.handleMessage({
    type: "terminal.open",
    contributedEnv: [],
    requestId: "open-parity",
    terminalId: TERMINAL_ID,
    target: { kind: "host_path", cwd: args.cwd },
    cols: 100,
    rows: 30,
    start: { mode: "command", command: args.command },
  });
  const opened = messages.find((message) => message.type === "terminal.opened");
  if (!opened) {
    throw new Error(`terminal did not open: ${JSON.stringify(messages)}`);
  }
  await manager.handleMessage({
    type: "terminal.stream",
    terminalId: TERMINAL_ID,
    enabled: true,
  });
  const control: TerminalControl = {
    manager,
    terminalId: TERMINAL_ID,
    outputText: () => outputOf(messages).toString("utf8"),
    input: (text) =>
      manager.handleMessage({
        type: "terminal.input",
        terminalId: TERMINAL_ID,
        dataBase64: Buffer.from(text, "utf8").toString("base64"),
      }),
    waitForOutput: (text) =>
      waitFor(
        () => outputOf(messages).toString("utf8").includes(text),
        () => outputOf(messages).toString("utf8"),
      ),
  };
  await args.afterOpen?.(control);
  await waitFor(
    () => messages.some((message) => message.type === "terminal.exited"),
    () => outputOf(messages).toString("utf8"),
  );
  const exited = messages.find(
    (message): message is TerminalExitedMessage =>
      message.type === "terminal.exited",
  );
  if (!exited) {
    throw new Error("terminal did not exit");
  }
  const replayStart = messages.length;
  await manager.handleMessage({
    type: "terminal.attach",
    requestId: "attach-parity",
    terminalId: TERMINAL_ID,
    sinceSeq: 0,
    tailBytes: 64 * 1024 * 1024,
  });
  const replayMessage = messages
    .slice(replayStart)
    .find((message) => message.type === "terminal.replay");
  const replay =
    replayMessage?.type === "terminal.replay"
      ? Buffer.concat(
          replayMessage.chunks.map((chunk) =>
            Buffer.from(chunk.dataBase64, "base64"),
          ),
        )
      : Buffer.alloc(0);
  manager.dispose();
  return { exited, messages, output: outputOf(messages), replay };
}

function expectWellFormedChunks(run: TerminalRun): void {
  const chunks = run.messages
    .filter(
      (message): message is TerminalOutputMessage =>
        message.type === "terminal.output",
    )
    .map((message) => message.chunk);
  chunks.forEach((chunk, index) => {
    expect(chunk.seq).toBe(index);
    expect(
      Buffer.from(chunk.dataBase64, "base64").byteLength,
    ).toBeLessThanOrEqual(64 * 1024);
  });
  expect(run.replay).toEqual(run.output);
}

async function runBoth(
  args: Omit<RunTerminalArgs, "adapter">,
): Promise<{ native: TerminalRun; nodePty: TerminalRun }> {
  const nodePty = await runTerminal({ ...args, adapter: nodePtyAdapter });
  const native = await runTerminal({ ...args, adapter: nativeAdapter() });
  expectWellFormedChunks(nodePty);
  expectWellFormedChunks(native);
  return { native, nodePty };
}

function seededRandom(seed: number): () => number {
  let x = seed >>> 0;
  return () => {
    x ^= x << 13;
    x >>>= 0;
    x ^= x >>> 17;
    x ^= x << 5;
    x >>>= 0;
    return x / 0x1_0000_0000;
  };
}

const DA_FRAGMENTS = [
  "\u001b[c",
  "\u001b[0c",
  "\u001b[",
  "\u001b",
  "\u001b[0",
  "\u001b[1c",
  "\u001b[00c",
  "c",
  "0",
  "[",
  "text ",
  "é😀",
  "\u001b[31m",
];

describe("native PTY adapter selection", () => {
  it("uses the addon on macOS unless MX_NATIVE=0 or the addon is missing", () => {
    const expected =
      realPtyPlatform &&
      nativeState.capabilities.pty &&
      process.env.MX_NATIVE !== "0";
    expect(loadNativePtyAddon() !== null).toBe(expected);
    expect(loadNativePtyAddon({ platform: "linux" })).toBeNull();
    expect(loadNativePtyAddon({ platform: "win32" })).toBeNull();
  });

  it("builds node-pty's environment pairs", () => {
    expect(
      nodePtyEnvironmentPairs(
        { A: "1", PWD: "/old", TERM: "dumb", UNSET: undefined },
        "/work",
      ),
    ).toEqual(["A=1", "PWD=/work", "TERM=xterm-256color", "UNSET=undefined"]);
  });

  it.skipIf(process.platform === "win32")(
    "falls back to the given adapter when the native spawn throws",
    async () => {
      const fallback = { spawn: vi.fn(() => ({}) as never) };
      const adapter = createNativeTerminalPtyAdapter({
        addon: {
          ptySpawn: () => {
            throw new Error("boom");
          },
        },
        fallback,
      });
      const logger = {
        debug: vi.fn(),
        error: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
      };
      adapter.spawn({
        args: ["-c", "true"],
        cols: 80,
        cwd: "/",
        env: { PATH: "/usr/bin:/bin" },
        file: "/bin/sh",
        logger,
        rows: 24,
      });
      expect(fallback.spawn).toHaveBeenCalledTimes(1);
      expect(logger.warn).toHaveBeenCalledTimes(1);
    },
  );
});

describe("primary device attribute queries on bytes", () => {
  it("matches the string implementation across random chunk splits", () => {
    for (let seed = 1; seed <= 400; seed += 1) {
      const random = seededRandom(seed);
      const pieces = Array.from(
        { length: 5 + Math.floor(random() * 30) },
        () => DA_FRAGMENTS[Math.floor(random() * DA_FRAGMENTS.length)] ?? "",
      );
      const codePoints = Array.from(pieces.join(""));
      const cuts = new Set<number>();
      for (let index = 0; index < 4; index += 1) {
        cuts.add(Math.floor(random() * codePoints.length));
      }
      const stringChunks: string[] = [];
      let previous = 0;
      for (const cut of [...cuts].sort((a, b) => a - b)) {
        stringChunks.push(codePoints.slice(previous, cut).join(""));
        previous = cut;
      }
      stringChunks.push(codePoints.slice(previous).join(""));

      let stringPending: PendingPrimaryDeviceAttributesQuery = "";
      let bytesPending: PendingPrimaryDeviceAttributesQuery = "";
      let stringOutput = "";
      const bytesOutput: Buffer[] = [];
      let stringCount = 0;
      let bytesCount = 0;
      for (const chunk of stringChunks) {
        const fromString = consumePrimaryDeviceAttributesQueries(
          stringPending,
          chunk,
        );
        stringPending = fromString.pendingQuery;
        stringOutput += fromString.output;
        stringCount += fromString.queryCount;
        const fromBytes = consumePrimaryDeviceAttributesQueryBytes(
          bytesPending,
          Buffer.from(chunk, "utf8"),
        );
        bytesPending = fromBytes.pendingQuery;
        bytesOutput.push(fromBytes.output);
        bytesCount += fromBytes.queryCount;
        expect(bytesPending, `seed ${seed}`).toBe(stringPending);
      }
      expect(Buffer.concat(bytesOutput).toString("utf8"), `seed ${seed}`).toBe(
        stringOutput,
      );
      expect(bytesCount, `seed ${seed}`).toBe(stringCount);
    }
  });

  it("returns the input buffer untouched when there is no query", () => {
    const data = Buffer.from("no queries \u001b[31m here", "utf8");
    const result = consumePrimaryDeviceAttributesQueryBytes("", data);
    expect(result.output).toBe(data);
    expect(result.queryCount).toBe(0);
  });
});

describeParity("native PTY adapter parity with node-pty", () => {
  it("delivers identical output bytes, DA answers and exit codes", async () => {
    const cwd = await makeTempDir("mx-pty-parity-");
    const { native, nodePty } = await runBoth({
      cwd,
      command: [
        "stty -echo",
        "printf 'plain é € 😀 \\377 \\342\\202 end\\n'",
        "printf 'before\\033[cmiddle\\033[0cafter\\033[1c\\n'",
        "exit 3",
      ].join("; "),
    });
    expect(nodePty.output.toString("utf8")).toContain("plain é € 😀 � � end");
    expect(nodePty.output.toString("utf8")).toContain(
      "beforemiddleafter\u001b[1c",
    );
    expect(native.output).toEqual(nodePty.output);
    expect(native.exited).toEqual(nodePty.exited);
    expect(native.exited).toMatchObject({
      exitCode: 3,
      closeReason: "process-exit",
    });
  }, 20_000);

  it("starts the shell with the same environment, termios, session and descriptors", async () => {
    const cwd = await makeTempDir("mx-pty-parity-env-");
    const realCwd = await fs.realpath(cwd);
    const { native, nodePty } = await runBoth({
      cwd,
      command: [
        'printf "%s\\n" "$TERM" "$COLORTERM" "$PWD" "$BB_TERMINAL_SESSION_ID" "$0"',
        "pwd -P",
        "stty size",
        "stty -a",
        "ls /dev/fd",
        "exec 3</dev/tty && echo has-ctty",
        '[ "$(ps -o pgid= -p $$ | tr -d " ")" = "$$" ] && echo group-leader',
        "trap",
      ].join("; "),
    });
    const text = native.output.toString("utf8");
    expect(text).toContain(
      `xterm-256color\r\ntruecolor\r\n${cwd}\r\n${TERMINAL_ID}\r\n`,
    );
    expect(text).toContain(`${realCwd}\r\n30 100\r\n`);
    expect(text).toContain("speed 38400 baud");
    expect(text).toContain("has-ctty\r\ngroup-leader\r\n");
    expect(native.output.toString("utf8")).toBe(
      nodePty.output.toString("utf8"),
    );
    expect(native.exited).toEqual(nodePty.exited);
  }, 20_000);

  it("resizes, writes input and answers Ctrl-C the same way", async () => {
    const cwd = await makeTempDir("mx-pty-parity-input-");
    const command =
      'read line; echo "got:$line"; sleep 0.3; stty size; sleep 10; echo not-reached';
    const drive = async (control: TerminalControl) => {
      await control.input("hello\r");
      await control.waitForOutput("got:hello");
      await control.manager.handleMessage({
        type: "terminal.resize",
        terminalId: control.terminalId,
        cols: 120,
        rows: 40,
      });
      await control.waitForOutput("40 120");
      await control.input("\u0003");
    };
    const started = Date.now();
    const { native, nodePty } = await runBoth({
      cwd,
      command,
      afterOpen: drive,
    });
    expect(Date.now() - started).toBeLessThan(8_000);
    expect(native.output.toString("utf8")).toBe(
      nodePty.output.toString("utf8"),
    );
    expect(native.output.toString("utf8")).not.toContain("not-reached");
    expect(native.exited).toEqual(nodePty.exited);
  }, 30_000);

  it("closes a running terminal with the same exit message", async () => {
    const cwd = await makeTempDir("mx-pty-parity-close-");
    const close = async (control: TerminalControl) => {
      await new Promise((resolve) => setTimeout(resolve, 200));
      await control.manager.handleMessage({
        type: "terminal.close",
        terminalId: control.terminalId,
        reason: "user",
      });
    };
    const { native, nodePty } = await runBoth({
      cwd,
      command: "sleep 30",
      afterOpen: close,
    });
    expect(native.exited).toEqual(nodePty.exited);
    expect(native.exited).toMatchObject({ closeReason: "user" });
  }, 20_000);

  it("paces a flood with acks and delivers every byte in 64 KiB chunks", async () => {
    const cwd = await makeTempDir("mx-pty-parity-flood-");
    const { native, nodePty } = await runBoth({
      cwd,
      command: "head -c 3000000 /dev/zero | tr '\\0' x; echo; echo END",
    });
    expect(nodePty.output.byteLength).toBe(3_000_000 + "\r\nEND\r\n".length);
    expect(native.output).toEqual(nodePty.output);
    expect(native.exited).toEqual(nodePty.exited);
  }, 30_000);

  it("pauses the native PTY at the unacked window and resumes on ack", async () => {
    const cwd = await makeTempDir("mx-pty-parity-pause-");
    const messages: HostDaemonDaemonWsMessage[] = [];
    const manager = new TerminalManager({
      logger: { debug: vi.fn(), error: vi.fn(), info: vi.fn(), warn: vi.fn() },
      ptyAdapter: nativeAdapter(),
      resolveShell: async () => "/bin/sh",
      runtimeManager: new RuntimeManager({
        createRuntime: unusedRuntime,
        provisionWorkspace: unusedWorkspace,
      }),
      sendMessage: (message) => {
        messages.push(message);
        return true;
      },
    });
    await manager.handleMessage({
      type: "terminal.open",
      contributedEnv: [],
      requestId: "open-pause",
      terminalId: TERMINAL_ID,
      target: { kind: "host_path", cwd },
      cols: 100,
      rows: 30,
      start: {
        mode: "command",
        command: "head -c 4000000 /dev/zero | tr '\\0' x; echo; echo END",
      },
    });
    await manager.handleMessage({
      type: "terminal.stream",
      terminalId: TERMINAL_ID,
      enabled: true,
    });
    await waitFor(
      () => outputOf(messages).byteLength >= 1024 * 1024,
      () => `${outputOf(messages).byteLength} bytes`,
    );
    await new Promise((resolve) => setTimeout(resolve, 300));
    const pausedBytes = outputOf(messages).byteLength;
    expect(pausedBytes).toBeLessThan(1024 * 1024 + 256 * 1024);
    await new Promise((resolve) => setTimeout(resolve, 200));
    expect(outputOf(messages).byteLength).toBe(pausedBytes);
    for (;;) {
      const outputs = messages.filter(
        (message): message is TerminalOutputMessage =>
          message.type === "terminal.output",
      );
      const last = outputs[outputs.length - 1];
      if (last) {
        await manager.handleMessage({
          type: "terminal.ack",
          terminalId: TERMINAL_ID,
          nextSeq: last.chunk.seq + 1,
        });
      }
      if (messages.some((message) => message.type === "terminal.exited")) {
        break;
      }
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    expect(outputOf(messages).byteLength).toBe(
      4_000_000 + "\r\nEND\r\n".length,
    );
    manager.dispose();
  }, 30_000);
});
