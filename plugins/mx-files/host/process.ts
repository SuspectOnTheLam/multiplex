import {
  experimental_hostToolchain as hostToolchain,
  experimental_spawnHostProcess as spawnHostProcess,
} from "@get-bb/plugin-sdk/process";

export interface LineRunResult {
  code: number | null;
  stderr: string;
  stopped: boolean;
}

export interface LineRunOptions {
  cwd: string;
  signal: AbortSignal;
  timeoutMs: number;
  onLine(line: string): boolean;
}

export type LineRunner = (
  command: string,
  args: readonly string[],
  options: LineRunOptions,
) => Promise<LineRunResult>;

export interface CaptureResult {
  code: number | null;
  stdout: string;
  stderr: string;
  truncated: boolean;
}

export type CaptureRunner = (
  command: string,
  args: readonly string[],
  options: {
    cwd: string;
    signal: AbortSignal;
    timeoutMs: number;
    maxBytes: number;
  },
) => Promise<CaptureResult>;

export type ToolResolver = (command: string) => string | null;

const STDERR_MAX_BYTES = 4_096;
const NEWLINE = 10;

export const resolveTool: ToolResolver = (command) =>
  hostToolchain.resolve(command);

export const runLines: LineRunner = (command, args, options) =>
  new Promise((resolve) => {
    if (options.signal.aborted) {
      resolve({ code: null, stderr: "", stopped: true });
      return;
    }
    const child = spawnHostProcess(command, [...args], {
      cwd: options.cwd,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stopped = false;
    let stderr = "";
    let pending: Buffer[] = [];
    let settled = false;
    const stop = () => {
      if (stopped) return;
      stopped = true;
      child.kill("SIGTERM");
    };
    const timer = setTimeout(stop, options.timeoutMs);
    options.signal.addEventListener("abort", stop, { once: true });
    const finish = (code: number | null) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      options.signal.removeEventListener("abort", stop);
      resolve({ code, stderr, stopped });
    };
    const emit = (line: Buffer) => {
      if (stopped) return;
      if (!options.onLine(line.toString("utf8"))) stop();
    };
    child.stdout?.on("data", (chunk: Buffer) => {
      let start = 0;
      let newline = chunk.indexOf(NEWLINE, start);
      while (newline !== -1 && !stopped) {
        const piece = chunk.subarray(start, newline);
        if (pending.length > 0) {
          emit(Buffer.concat([...pending, piece]));
          pending = [];
        } else {
          emit(piece);
        }
        start = newline + 1;
        newline = chunk.indexOf(NEWLINE, start);
      }
      if (!stopped && start < chunk.length) pending.push(chunk.subarray(start));
    });
    child.stderr?.on("data", (chunk: Buffer) => {
      if (stderr.length < STDERR_MAX_BYTES) {
        stderr += chunk
          .toString("utf8")
          .slice(0, STDERR_MAX_BYTES - stderr.length);
      }
    });
    child.once("error", (error) => {
      stderr ||= error.message;
      finish(null);
    });
    child.once("close", (code) => {
      if (!stopped && pending.length > 0) emit(Buffer.concat(pending));
      pending = [];
      finish(code);
    });
  });

export const captureOutput: CaptureRunner = (command, args, options) =>
  new Promise((resolve) => {
    const chunks: Buffer[] = [];
    let size = 0;
    let truncated = false;
    let stderr = "";
    const child = spawnHostProcess(command, [...args], {
      cwd: options.cwd,
      stdio: ["ignore", "pipe", "pipe"],
    });
    const stop = () => child.kill("SIGTERM");
    const timer = setTimeout(stop, options.timeoutMs);
    options.signal.addEventListener("abort", stop, { once: true });
    let settled = false;
    const finish = (code: number | null) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      options.signal.removeEventListener("abort", stop);
      resolve({
        code,
        stdout: Buffer.concat(chunks).toString("utf8"),
        stderr,
        truncated,
      });
    };
    child.stdout?.on("data", (chunk: Buffer) => {
      if (truncated) return;
      if (size + chunk.length > options.maxBytes) {
        chunks.push(chunk.subarray(0, options.maxBytes - size));
        truncated = true;
        stop();
        return;
      }
      chunks.push(chunk);
      size += chunk.length;
    });
    child.stderr?.on("data", (chunk: Buffer) => {
      if (stderr.length < STDERR_MAX_BYTES) {
        stderr += chunk
          .toString("utf8")
          .slice(0, STDERR_MAX_BYTES - stderr.length);
      }
    });
    child.once("error", (error) => {
      stderr ||= error.message;
      finish(null);
    });
    child.once("close", (code) => finish(code));
  });
