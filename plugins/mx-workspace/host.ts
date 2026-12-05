import { experimental_execHostFile as execHostFile } from "@get-bb/plugin-sdk/process";
import { experimental_defineHostEntry } from "@get-bb/plugin-sdk/host";
import {
  workspaceHostContract,
  type ListeningPort,
  type ListeningPortsResult,
} from "./contract.js";

const LSOF_TIMEOUT_MS = 5_000;
const LSOF_MAX_BUFFER = 8 * 1024 * 1024;
const MAX_PIDS = 512;

export interface ListenerRecord {
  pid: number;
  command: string;
  address: string;
  port: number;
}

export type LsofRunner = (args: readonly string[]) => Promise<string | null>;

function splitAddress(name: string): { address: string; port: number } | null {
  const arrow = name.indexOf("->");
  const local = arrow === -1 ? name : name.slice(0, arrow);
  const separator = local.lastIndexOf(":");
  if (separator === -1) return null;
  const port = Number(local.slice(separator + 1));
  if (!Number.isInteger(port) || port < 1 || port > 65535) return null;
  const host = local.slice(0, separator).replace(/^\[|\]$/g, "");
  return { address: host === "" ? "*" : host, port };
}

export function parseLsofListeners(output: string): ListenerRecord[] {
  const records: ListenerRecord[] = [];
  let pid: number | null = null;
  let command = "";
  for (const line of output.split("\n")) {
    const field = line.charAt(0);
    const value = line.slice(1);
    if (field === "p") {
      const parsed = Number(value);
      pid = Number.isInteger(parsed) && parsed > 0 ? parsed : null;
      command = "";
    } else if (field === "c") {
      command = value;
    } else if (field === "n" && pid !== null) {
      const address = splitAddress(value);
      if (address !== null) records.push({ pid, command, ...address });
    }
  }
  return records;
}

export function parseLsofCwds(output: string): Map<number, string> {
  const cwds = new Map<number, string>();
  let pid: number | null = null;
  for (const line of output.split("\n")) {
    const field = line.charAt(0);
    const value = line.slice(1);
    if (field === "p") {
      const parsed = Number(value);
      pid = Number.isInteger(parsed) && parsed > 0 ? parsed : null;
    } else if (field === "n" && pid !== null && !cwds.has(pid)) {
      cwds.set(pid, value);
    }
  }
  return cwds;
}

function trimTrailingSlash(path: string): string {
  return path.length > 1 ? path.replace(/\/+$/, "") : path;
}

export function containingPath(
  cwd: string,
  paths: readonly string[],
): string | null {
  const normalized = trimTrailingSlash(cwd);
  let best: string | null = null;
  for (const raw of paths) {
    const root = trimTrailingSlash(raw);
    if (normalized !== root && !normalized.startsWith(`${root}/`)) continue;
    if (best === null || root.length > best.length) best = root;
  }
  return best;
}

export function matchListeners(
  listeners: readonly ListenerRecord[],
  cwds: ReadonlyMap<number, string>,
  paths: readonly string[],
): ListeningPort[] {
  const ports = new Map<string, ListeningPort>();
  for (const listener of listeners) {
    const cwd = cwds.get(listener.pid);
    if (cwd === undefined) continue;
    const path = containingPath(cwd, paths);
    if (path === null) continue;
    const key = `${listener.pid}:${listener.port}`;
    if (ports.has(key)) continue;
    ports.set(key, { ...listener, path });
  }
  return [...ports.values()].sort(
    (left, right) => left.port - right.port || left.pid - right.pid,
  );
}

export async function findListeningPorts(
  runLsof: LsofRunner,
  paths: readonly string[],
): Promise<ListeningPortsResult> {
  const listenOutput = await runLsof([
    "-nP",
    "-iTCP",
    "-sTCP:LISTEN",
    "-F",
    "pcn",
  ]);
  if (listenOutput === null) return { supported: false, ports: [] };
  const listeners = parseLsofListeners(listenOutput);
  const pids = [...new Set(listeners.map((listener) => listener.pid))].slice(
    0,
    MAX_PIDS,
  );
  if (pids.length === 0) return { supported: true, ports: [] };
  const cwdOutput = await runLsof([
    "-a",
    "-d",
    "cwd",
    "-p",
    pids.join(","),
    "-F",
    "pn",
  ]);
  if (cwdOutput === null) return { supported: false, ports: [] };
  return {
    supported: true,
    ports: matchListeners(listeners, parseLsofCwds(cwdOutput), paths),
  };
}

function exitCode(error: unknown): unknown {
  return typeof error === "object" && error !== null
    ? Reflect.get(error, "code")
    : undefined;
}

function stdoutOf(error: unknown): string {
  const stdout =
    typeof error === "object" && error !== null
      ? Reflect.get(error, "stdout")
      : undefined;
  return typeof stdout === "string" ? stdout : "";
}

export function createLsofRunner(
  platform: NodeJS.Platform,
  exec: (
    command: string,
    args: readonly string[],
  ) => Promise<{ stdout: string }>,
): LsofRunner {
  const command =
    platform === "darwin"
      ? "/usr/sbin/lsof"
      : platform === "linux"
        ? "lsof"
        : null;
  return async (args) => {
    if (command === null) return null;
    try {
      return (await exec(command, args)).stdout;
    } catch (error) {
      if (exitCode(error) === 1) return stdoutOf(error);
      return null;
    }
  };
}

export function createWorkspaceHostEntry(runLsof: LsofRunner) {
  return experimental_defineHostEntry({
    contract: workspaceHostContract,
    handlers: {
      async listeningPorts(input) {
        return findListeningPorts(runLsof, input.paths);
      },
    },
  });
}

export default createWorkspaceHostEntry(
  createLsofRunner(process.platform, (command, args) =>
    execHostFile(command, [...args], {
      timeout: LSOF_TIMEOUT_MS,
      maxBuffer: LSOF_MAX_BUFFER,
    }),
  ),
);
