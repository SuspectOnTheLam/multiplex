import { statSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { performance } from "node:perf_hooks";
import type { AgentRuntime } from "@bb/agent-runtime";
import type { HostDaemonDaemonWsMessage } from "@bb/host-daemon-contract";
import type { HostWorkspace } from "@bb/host-workspace";
import { RuntimeManager } from "../runtime-manager.js";
import {
  createNativeTerminalPtyAdapter,
  loadNativePtyAddon,
} from "./native-pty-adapter.js";
import {
  nodePtyAdapter,
  TerminalManager,
  type TerminalPtyAdapter,
} from "./terminal-manager.js";

interface BenchResult {
  adapter: string;
  bytes: number;
  cpuMs: number;
  cpuMsPerMiB: number;
  eventLoopUtilization: number;
  iteration: number;
  load1: number;
  mibPerSecond: number;
  outputMessages: number;
  seconds: number;
}

interface Adapter {
  adapter: TerminalPtyAdapter;
  name: string;
}

const MIB = 1024 * 1024;
const TERMINAL_ID = "term-bench";
const ACK_DELAY_MS = Number(process.env.BENCH_ACK_DELAY_MS ?? "0");

function unusedRuntime(): AgentRuntime {
  throw new Error("unused");
}

function unusedWorkspace(): Promise<HostWorkspace> {
  throw new Error("unused");
}

function base64ByteLength(value: string): number {
  const padding = value.endsWith("==") ? 2 : value.endsWith("=") ? 1 : 0;
  return (value.length / 4) * 3 - padding;
}

function median(values: readonly number[]): number {
  const sorted = [...values].sort((a, b) => a - b);
  const middle = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1
    ? (sorted[middle] ?? 0)
    : ((sorted[middle - 1] ?? 0) + (sorted[middle] ?? 0)) / 2;
}

async function runOnce(
  adapter: Adapter,
  payload: string,
  iteration: number,
): Promise<BenchResult> {
  let bytes = 0;
  let outputMessages = 0;
  let resolveExited: () => void = () => undefined;
  const exited = new Promise<void>((resolve) => {
    resolveExited = resolve;
  });
  const manager: TerminalManager = new TerminalManager({
    logger: { debug() {}, error() {}, info() {}, warn() {} },
    ptyAdapter: adapter.adapter,
    resolveShell: async () => "/bin/sh",
    runtimeManager: new RuntimeManager({
      createRuntime: unusedRuntime,
      provisionWorkspace: unusedWorkspace,
    }),
    sendMessage: (message: HostDaemonDaemonWsMessage) => {
      JSON.stringify(message);
      if (message.type === "terminal.output") {
        outputMessages += 1;
        bytes += base64ByteLength(message.chunk.dataBase64);
        const nextSeq = message.chunk.seq + 1;
        const ack = () => {
          void manager.handleMessage({
            type: "terminal.ack",
            terminalId: TERMINAL_ID,
            nextSeq,
          });
        };
        if (ACK_DELAY_MS > 0) {
          setTimeout(ack, ACK_DELAY_MS);
        } else {
          setImmediate(ack);
        }
      }
      if (message.type === "terminal.exited") {
        resolveExited();
      }
      return true;
    },
  });
  const load1 = os.loadavg()[0] ?? 0;
  const elu0 = performance.eventLoopUtilization();
  const cpu0 = process.cpuUsage();
  const t0 = performance.now();
  await manager.handleMessage({
    type: "terminal.open",
    contributedEnv: [],
    requestId: "open-bench",
    terminalId: TERMINAL_ID,
    target: { kind: "host_path", cwd: path.dirname(payload) },
    cols: 120,
    rows: 40,
    start: { mode: "command", command: `cat '${payload}'` },
  });
  await manager.handleMessage({
    type: "terminal.stream",
    terminalId: TERMINAL_ID,
    enabled: true,
  });
  await exited;
  const seconds = (performance.now() - t0) / 1000;
  const cpu = process.cpuUsage(cpu0);
  const elu = performance.eventLoopUtilization(elu0);
  manager.dispose();
  const cpuMs = (cpu.user + cpu.system) / 1000;
  return {
    adapter: adapter.name,
    bytes,
    cpuMs: Math.round(cpuMs),
    cpuMsPerMiB: +(cpuMs / (bytes / MIB)).toFixed(2),
    eventLoopUtilization: +elu.utilization.toFixed(3),
    iteration,
    load1: +load1.toFixed(2),
    mibPerSecond: +(bytes / MIB / seconds).toFixed(1),
    outputMessages,
    seconds: +seconds.toFixed(3),
  };
}

async function main(): Promise<void> {
  const payload = path.resolve(process.argv[2] ?? "");
  const iterations = Number(process.argv[3] ?? "5");
  const size = statSync(payload).size;
  const addon = loadNativePtyAddon();
  if (addon === null) {
    throw new Error("native PTY addon unavailable (MX_NATIVE=0 or not built)");
  }
  const adapters: Adapter[] = [
    { adapter: nodePtyAdapter, name: "node-pty" },
    {
      adapter: createNativeTerminalPtyAdapter({
        addon,
        fallback: nodePtyAdapter,
      }),
      name: "native",
    },
  ];
  process.stdout.write(
    `${JSON.stringify({ payload, size, iterations, ackDelayMs: ACK_DELAY_MS, node: process.version, cpus: os.cpus().length })}\n`,
  );
  await runOnce(adapters[0]!, payload, -1);
  await runOnce(adapters[1]!, payload, -1);
  const results: BenchResult[] = [];
  for (let iteration = 0; iteration < iterations; iteration += 1) {
    const order = iteration % 2 === 0 ? adapters : [...adapters].reverse();
    for (const adapter of order) {
      const result = await runOnce(adapter, payload, iteration);
      results.push(result);
      process.stdout.write(`${JSON.stringify(result)}\n`);
    }
  }
  for (const name of ["node-pty", "native"]) {
    const rows = results.filter((result) => result.adapter === name);
    process.stdout.write(
      `${JSON.stringify({
        summary: name,
        bytes: [...new Set(rows.map((row) => row.bytes))],
        mibPerSecond: median(rows.map((row) => row.mibPerSecond)),
        cpuMs: median(rows.map((row) => row.cpuMs)),
        cpuMsPerMiB: median(rows.map((row) => row.cpuMsPerMiB)),
        eventLoopUtilization: median(
          rows.map((row) => row.eventLoopUtilization),
        ),
        outputMessages: median(rows.map((row) => row.outputMessages)),
        load1: median(rows.map((row) => row.load1)),
      })}\n`,
    );
  }
}

await main();
