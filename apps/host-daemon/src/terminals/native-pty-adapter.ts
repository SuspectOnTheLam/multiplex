import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import {
  hostToolchain,
  killProcessGroup,
  prepareHostPtyCommand,
} from "@bb/process-utils";
import type * as MultiplexNative from "@multiplex/native";
import type {
  NativePty,
  NativePtyExit,
  NativePtySpawnOptions,
} from "@multiplex/native";
import { runtimeErrorLogFields } from "../error-utils.js";
import type {
  SpawnTerminalPtyArgs,
  TerminalPtyAdapter,
  TerminalPtyDisposable,
  TerminalPtyExit,
  TerminalPtyProcess,
} from "./terminal-manager.js";

const NATIVE_PTY_OUTPUT_TAKE_BYTES = 64 * 1024;
const NODE_PTY_TERMINAL_NAME = "xterm-256color";
const NODE_PTY_SANITIZED_ENV_KEYS: ReadonlySet<string> = new Set([
  "TMUX",
  "TMUX_PANE",
  "STY",
  "WINDOW",
  "WINDOWID",
  "TERMCAP",
  "COLUMNS",
  "LINES",
]);
const NATIVE_PACKAGE_ENTRY = path.join("dist", "index.js");
const requireNative = createRequire(import.meta.url);

export interface NativePtyAddon {
  ptySpawn(options: NativePtySpawnOptions, onReady: () => void): NativePty;
}

export interface CreateNativeTerminalPtyAdapterArgs {
  addon: NativePtyAddon;
  fallback: TerminalPtyAdapter;
}

export interface LoadNativePtyAddonOptions {
  loadNativeModule?: typeof MultiplexNative.loadNativeModule;
  platform?: NodeJS.Platform;
}

type Listener<T> = (value: T) => void;

function addListener<T>(
  listeners: Set<Listener<T>>,
  listener: Listener<T>,
): TerminalPtyDisposable {
  listeners.add(listener);
  return { dispose: () => listeners.delete(listener) };
}

function signalNumber(signal: NodeJS.Signals): number | null {
  const value: unknown = Reflect.get(os.constants.signals, signal);
  return typeof value === "number" ? value : null;
}

export function nodePtyEnvironmentPairs(
  env: NodeJS.ProcessEnv,
  cwd: string,
): string[] {
  const sanitize = env === process.env;
  const merged: Record<string, string | undefined> = {};
  for (const key of Object.keys(env)) {
    if (!sanitize || !NODE_PTY_SANITIZED_ENV_KEYS.has(key)) {
      merged[key] = env[key];
    }
  }
  merged.PWD = cwd;
  merged.TERM = NODE_PTY_TERMINAL_NAME;
  return Object.keys(merged).map((key) => `${key}=${merged[key]}`);
}

class NativeTerminalPtyProcess implements TerminalPtyProcess {
  private readonly binaryListeners = new Set<Listener<Buffer>>();
  private readonly dataListeners = new Set<Listener<string>>();
  private readonly exitListeners = new Set<Listener<TerminalPtyExit>>();
  private disposed = false;
  private drainImmediate: ReturnType<typeof setImmediate> | null = null;
  private native: NativePty | null = null;
  private paused = false;

  readonly handleReady = (): void => {
    this.drain();
  };

  attach(native: NativePty): void {
    this.native = native;
  }

  dispose(): void {
    if (this.disposed) {
      return;
    }
    this.disposed = true;
    if (this.drainImmediate !== null) {
      clearImmediate(this.drainImmediate);
      this.drainImmediate = null;
    }
    this.native?.close();
  }

  hasExited(): boolean {
    return this.native?.hasExited() ?? true;
  }

  kill(signal?: NodeJS.Signals): void {
    const native = this.native;
    if (native === null) {
      return;
    }
    killProcessGroup({
      child: {
        pid: native.pid,
        kill: (groupSignal) => {
          const value = signalNumber(groupSignal);
          if (value !== null) {
            native.kill(value);
          }
        },
      },
      signal: signal ?? "SIGHUP",
    });
  }

  onBinaryData(listener: Listener<Buffer>): TerminalPtyDisposable {
    return addListener(this.binaryListeners, listener);
  }

  onData(listener: Listener<string>): TerminalPtyDisposable {
    return addListener(this.dataListeners, listener);
  }

  onExit(listener: Listener<TerminalPtyExit>): TerminalPtyDisposable {
    return addListener(this.exitListeners, listener);
  }

  pause(): void {
    this.paused = true;
    this.native?.pause();
  }

  resize(cols: number, rows: number): void {
    this.native?.resize(cols, rows);
  }

  resume(): void {
    this.paused = false;
    this.native?.resume();
    this.scheduleDrain();
  }

  write(data: Buffer | string): void {
    this.native?.write(
      typeof data === "string" ? Buffer.from(data, "utf8") : data,
    );
  }

  private scheduleDrain(): void {
    if (this.drainImmediate !== null || this.disposed) {
      return;
    }
    this.drainImmediate = setImmediate(() => {
      this.drainImmediate = null;
      this.drain();
    });
  }

  private drain(): void {
    const native = this.native;
    if (native === null || this.disposed) {
      return;
    }
    try {
      while (!this.paused && !this.disposed) {
        const chunk = native.takeOutput(NATIVE_PTY_OUTPUT_TAKE_BYTES);
        if (chunk === null) {
          break;
        }
        this.emitData(chunk);
      }
      if (this.paused || this.disposed) {
        return;
      }
      const exit = native.takeExit();
      if (exit !== null) {
        this.emitExit(exit);
      }
    } catch (error) {
      process.nextTick(() => {
        throw error;
      });
    }
  }

  private emitData(chunk: Buffer): void {
    for (const listener of this.binaryListeners) {
      listener(chunk);
    }
    if (this.dataListeners.size > 0) {
      const text = chunk.toString("utf8");
      for (const listener of this.dataListeners) {
        listener(text);
      }
    }
  }

  private emitExit(exit: NativePtyExit): void {
    hostToolchain.invalidateFailure(exit.exitCode);
    for (const listener of [...this.exitListeners]) {
      listener({ exitCode: exit.exitCode });
    }
  }
}

export function createNativeTerminalPtyAdapter(
  args: CreateNativeTerminalPtyAdapterArgs,
): TerminalPtyAdapter {
  return {
    spawn(spawnArgs: SpawnTerminalPtyArgs): TerminalPtyProcess {
      const launch = prepareHostPtyCommand(spawnArgs.file, spawnArgs.args, {
        cwd: spawnArgs.cwd,
        env: spawnArgs.env,
      });
      if (typeof launch.args === "string") {
        return args.fallback.spawn(spawnArgs);
      }
      const pty = new NativeTerminalPtyProcess();
      try {
        pty.attach(
          args.addon.ptySpawn(
            {
              file: launch.command,
              args: launch.args,
              env: nodePtyEnvironmentPairs(launch.env, spawnArgs.cwd),
              cwd: spawnArgs.cwd,
              cols: spawnArgs.cols,
              rows: spawnArgs.rows,
            },
            pty.handleReady,
          ),
        );
      } catch (error) {
        spawnArgs.logger.warn(
          {
            component: "terminal-manager",
            file: launch.command,
            ...runtimeErrorLogFields(error),
          },
          "Native PTY spawn failed; using node-pty",
        );
        return args.fallback.spawn(spawnArgs);
      }
      return pty;
    },
  };
}

function requireNativePackage(): typeof MultiplexNative {
  const packageJson = requireNative.resolve("@multiplex/native/package.json");
  return requireNative(
    path.join(path.dirname(packageJson), NATIVE_PACKAGE_ENTRY),
  ) as typeof MultiplexNative;
}

export function loadNativePtyAddon(
  options: LoadNativePtyAddonOptions = {},
): NativePtyAddon | null {
  if ((options.platform ?? process.platform) !== "darwin") {
    return null;
  }
  try {
    const loadNativeModule =
      options.loadNativeModule ?? requireNativePackage().loadNativeModule;
    const addon = loadNativeModule("pty");
    const ptySpawn = addon?.ptySpawn;
    return ptySpawn === undefined ? null : { ptySpawn };
  } catch {
    return null;
  }
}

export function resolveTerminalPtyAdapter(
  fallback: TerminalPtyAdapter,
): TerminalPtyAdapter {
  const addon = loadNativePtyAddon();
  return addon === null
    ? fallback
    : createNativeTerminalPtyAdapter({ addon, fallback });
}
