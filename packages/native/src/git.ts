import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import type { GitReadOutput, MxBbNativeAddon } from "./addon.js";
import {
  getNativeState,
  loadNativeModule,
  preferUnpackedAsarPath,
  type NativeEnv,
} from "./load.js";
import { nativeAddonFileName, resolveNativeTriple } from "./platform.js";

export type { GitReadOutput } from "./addon.js";

export interface NativeGitReadOptions {
  cwd: string | undefined;
  env?: NativeEnv;
  input?: string;
  processEnv?: NativeEnv;
}

export interface NativeGitReadStats {
  answered: number;
  fallback: number;
}

const NATIVE_GIT_SUBCOMMANDS: ReadonlySet<string> = new Set([
  "rev-parse",
  "symbolic-ref",
  "for-each-ref",
  "show-ref",
  "merge-base",
  "hash-object",
]);

const NEUTRAL_GIT_ENV_KEYS: ReadonlySet<string> = new Set([
  "GIT_OPTIONAL_LOCKS",
  "GIT_TERMINAL_PROMPT",
  "GIT_ASKPASS",
  "GIT_SSH",
  "GIT_SSH_COMMAND",
  "GIT_SSH_VARIANT",
  "GIT_EXEC_PATH",
  "GIT_HTTP_USER_AGENT",
  "GIT_ALLOW_PROTOCOL",
  "GIT_PROTOCOL_FROM_USER",
  "GIT_LFS_SKIP_SMUDGE",
  "GIT_EDITOR",
  "GIT_PAGER",
  "GIT_MERGE_AUTOEDIT",
  "GIT_CONFIG_COUNT",
]);

const NEUTRAL_GIT_CONFIG_KEY =
  /^(?:color\.|diff\.|log\.|advice\.|status\.|gc\.|maintenance\.|fetch\.|protocol\.|credential\.|core\.(?:splitindex|quotepath|untrackedcache|fsmonitor|pager|editor|askpass)$)/iu;

const GIT_CONFIG_PAIR_KEY = /^GIT_CONFIG_(?:KEY|VALUE)_(\d+)$/u;

const stats: NativeGitReadStats = { answered: 0, fallback: 0 };
let entryAddon: MxBbNativeAddon | null | undefined;

function addonNextToEntry(): MxBbNativeAddon | null {
  if (entryAddon !== undefined) return entryAddon;
  entryAddon = null;
  const entry = process.argv[1];
  const triple = resolveNativeTriple();
  if (entry === undefined || triple === null) return entryAddon;
  try {
    const root = dirname(
      createRequire(entry).resolve("@multiplex/native/package.json"),
    );
    const file = join(root, "prebuilds", nativeAddonFileName(triple));
    const state = getNativeState({
      fresh: true,
      candidates: [...new Set([preferUnpackedAsarPath(file), file])],
    });
    entryAddon = state.capabilities.git ? state.addon : null;
  } catch {
    entryAddon = null;
  }
  return entryAddon;
}

function gitAddon(): MxBbNativeAddon | null {
  const addon = loadNativeModule("git");
  if (addon !== null) return addon;
  return getNativeState().reason === "not-found" ? addonNextToEntry() : null;
}

function gitEnvIsNeutral(env: NativeEnv): boolean {
  for (const [key, value] of Object.entries(env)) {
    if (value === undefined || !/^GIT_/iu.test(key)) continue;
    if (NEUTRAL_GIT_ENV_KEYS.has(key) || key.startsWith("GIT_TRACE")) continue;
    const pair = GIT_CONFIG_PAIR_KEY.exec(key);
    if (pair === null) return false;
    if (
      key.startsWith("GIT_CONFIG_KEY_") &&
      !NEUTRAL_GIT_CONFIG_KEY.test(value)
    ) {
      return false;
    }
  }
  return true;
}

export function nativeGitReadEligible(
  args: readonly string[],
  options: NativeGitReadOptions,
): options is NativeGitReadOptions & { cwd: string } {
  const subcommand = args[0];
  if (subcommand === undefined || !NATIVE_GIT_SUBCOMMANDS.has(subcommand)) {
    return false;
  }
  if (options.cwd === undefined || !options.cwd.startsWith("/")) return false;
  if (subcommand === "hash-object" && options.input !== "") return false;
  return (
    gitEnvIsNeutral(options.processEnv ?? process.env) &&
    gitEnvIsNeutral(options.env ?? {})
  );
}

export async function readGitNative(
  args: readonly string[],
  options: NativeGitReadOptions,
): Promise<GitReadOutput | null> {
  if (!nativeGitReadEligible(args, options)) return null;
  const addon = gitAddon();
  if (addon === null) return null;
  let output: GitReadOutput | null;
  try {
    output = await addon.gitRead(options.cwd, [...args], options.input ?? null);
  } catch {
    output = null;
  }
  if (output === null) stats.fallback += 1;
  else stats.answered += 1;
  return output;
}

export function nativeGitReadStats(): NativeGitReadStats {
  return { ...stats };
}
