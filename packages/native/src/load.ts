import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { debuglog } from "node:util";
import {
  NATIVE_API_VERSION,
  NATIVE_MODULE_EXPORTS,
  NATIVE_MODULE_NAMES,
  type MxBbNativeAddon,
  type NativeCapabilityFlags,
  type NativeInfo,
  type NativeModuleName,
} from "./addon.js";
import {
  nativeAddonFileName,
  resolveNativeTriple,
  type NativeTriple,
} from "./platform.js";

export type NativeLogger = (
  message: string,
  details?: Record<string, unknown>,
) => void;

export type NativeEnv = Readonly<Record<string, string | undefined>>;

export interface LoadNativeOptions {
  env?: NativeEnv;
  candidates?: readonly string[];
  triple?: NativeTriple | null;
  logger?: NativeLogger;
  fresh?: boolean;
}

export type NativeUnavailableReason =
  | "disabled"
  | "unsupported-platform"
  | "not-found"
  | "load-failed"
  | "api-mismatch";

export interface NativeState {
  addon: MxBbNativeAddon | null;
  path: string | null;
  info: NativeInfo | null;
  capabilities: NativeCapabilityFlags;
  reason: NativeUnavailableReason | null;
  error: string | null;
}

const NO_CAPABILITIES: NativeCapabilityFlags = Object.freeze({
  cwd: false,
  watcher: false,
  files: false,
  pty: false,
  git: false,
  db: false,
  timeline: false,
});

const DISABLED_VALUES = new Set(["0", "false", "off", "no"]);

const requireFromHere = createRequire(import.meta.url);
const nodeDebug = debuglog("mx-native");

function defaultLogger(message: string, details?: Record<string, unknown>) {
  if (details === undefined) {
    nodeDebug(message);
  } else {
    nodeDebug("%s %o", message, details);
  }
}

let configuredLogger: NativeLogger = defaultLogger;
let cachedState: NativeState | null = null;

export function setNativeLogger(logger: NativeLogger | null): void {
  configuredLogger = logger ?? defaultLogger;
}

export function resetNativeCache(): void {
  cachedState = null;
}

export function isNativeDisabled(env: NativeEnv = process.env): boolean {
  const value = env.MX_NATIVE?.trim().toLowerCase();
  return value !== undefined && DISABLED_VALUES.has(value);
}

export function disabledNativeModules(
  env: NativeEnv = process.env,
): ReadonlySet<NativeModuleName> {
  const names = (env.MX_NATIVE_DISABLE ?? "")
    .split(",")
    .map((name) => name.trim().toLowerCase())
    .filter((name): name is NativeModuleName =>
      (NATIVE_MODULE_NAMES as readonly string[]).includes(name),
    );
  return new Set(names);
}

function packageRoot(): string {
  return dirname(dirname(fileURLToPath(import.meta.url)));
}

export function preferUnpackedAsarPath(path: string): string {
  return path.replace(/app\.asar(?!\.unpacked)(?=[\\/])/g, "app.asar.unpacked");
}

export function nativeAddonCandidates(
  triple: NativeTriple,
  env: NativeEnv = process.env,
): string[] {
  const explicit = env.MX_NATIVE_PATH?.trim();
  if (explicit) {
    return [explicit];
  }
  const fileName = nativeAddonFileName(triple);
  const roots = [packageRoot()];
  try {
    roots.push(
      dirname(requireFromHere.resolve("@multiplex/native/package.json")),
    );
  } catch {}
  const candidates = roots.flatMap((root) => {
    const path = join(root, "prebuilds", fileName);
    return [preferUnpackedAsarPath(path), path];
  });
  return [...new Set(candidates)];
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function unavailable(
  reason: NativeUnavailableReason,
  error: string | null,
  path: string | null = null,
): NativeState {
  return {
    addon: null,
    path,
    info: null,
    capabilities: NO_CAPABILITIES,
    reason,
    error,
  };
}

function hasExports(addon: MxBbNativeAddon, name: NativeModuleName): boolean {
  return NATIVE_MODULE_EXPORTS[name].every(
    (key) => typeof addon[key] === "function",
  );
}

function computeCapabilities(
  addon: MxBbNativeAddon,
  env: NativeEnv,
): NativeCapabilityFlags {
  const reported = addon.nativeCapabilities();
  const disabled = disabledNativeModules(env);
  const flags = { ...NO_CAPABILITIES };
  for (const name of NATIVE_MODULE_NAMES) {
    flags[name] =
      reported[name] === true && !disabled.has(name) && hasExports(addon, name);
  }
  return Object.freeze(flags);
}

function loadState(options: LoadNativeOptions, log: NativeLogger): NativeState {
  const env = options.env ?? process.env;
  if (isNativeDisabled(env)) {
    log("native addon disabled by MX_NATIVE", { MX_NATIVE: env.MX_NATIVE });
    return unavailable("disabled", null);
  }
  const triple =
    options.triple === undefined ? resolveNativeTriple() : options.triple;
  if (triple === null) {
    log("native addon unsupported on this platform", {
      platform: process.platform,
      arch: process.arch,
    });
    return unavailable("unsupported-platform", null);
  }
  const candidates = options.candidates ?? nativeAddonCandidates(triple, env);
  const existing = candidates.filter((candidate) => existsSync(candidate));
  if (existing.length === 0) {
    log("native addon not found; using the JS fallback", { candidates });
    return unavailable("not-found", null);
  }
  const failures: string[] = [];
  for (const candidate of existing) {
    let addon: MxBbNativeAddon;
    try {
      addon = requireFromHere(candidate) as MxBbNativeAddon;
    } catch (error) {
      failures.push(`${candidate}: ${errorMessage(error)}`);
      continue;
    }
    try {
      const info = addon.nativeInfo();
      if (info.apiVersion !== NATIVE_API_VERSION) {
        const message = `addon API ${info.apiVersion}, loader expects ${NATIVE_API_VERSION}`;
        log("native addon API version mismatch; using the JS fallback", {
          path: candidate,
          error: message,
        });
        return unavailable("api-mismatch", message, candidate);
      }
      return {
        addon,
        path: candidate,
        info,
        capabilities: computeCapabilities(addon, env),
        reason: null,
        error: null,
      };
    } catch (error) {
      failures.push(`${candidate}: ${errorMessage(error)}`);
    }
  }
  const error = failures.join("; ");
  log("native addon failed to load; using the JS fallback", { error });
  return unavailable("load-failed", error);
}

export function getNativeState(options: LoadNativeOptions = {}): NativeState {
  if (!options.fresh && cachedState !== null) {
    return cachedState;
  }
  const state = loadState(options, options.logger ?? configuredLogger);
  if (!options.fresh) {
    cachedState = state;
  }
  return state;
}

export function loadNative(
  options: LoadNativeOptions = {},
): MxBbNativeAddon | null {
  return getNativeState(options).addon;
}

export function getNativeCapabilities(
  options: LoadNativeOptions = {},
): NativeCapabilityFlags {
  return getNativeState(options).capabilities;
}

export function loadNativeModule(
  name: NativeModuleName,
  options: LoadNativeOptions = {},
): MxBbNativeAddon | null {
  const state = getNativeState(options);
  return state.capabilities[name] ? state.addon : null;
}
