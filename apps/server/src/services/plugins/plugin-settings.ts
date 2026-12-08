import { readFile, stat } from "node:fs/promises";
import { join } from "node:path";
import {
  getPluginSettingsValues,
  setPluginSettingsValues,
  type DbConnection,
} from "@bb/db";
import type {
  PluginSettingDescriptor,
  PluginSettingDescriptors,
  PluginSettingValue,
} from "@get-bb/plugin-sdk";
import {
  coerceStoredPluginSettingValue,
  overlayProjectSettingsValues,
  projectScopedSettingDescriptors,
  projectSettingStorageKey,
} from "@get-bb/plugin-sdk/internal/host-policy";
import type { PluginSettingDescriptor as PublicPluginSettingDescriptor } from "@bb/server-contract";
import { deleteSecretFile, writeSecretFile } from "@bb/secret-storage";
import { pluginDirectory } from "./plugin-directory.js";

export class PluginSettingsValidationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "PluginSettingsValidationError";
  }
}

function secretFilePath(
  dataDir: string,
  pluginId: string,
  key: string,
): string {
  return join(pluginDirectory(dataDir, pluginId, "secrets"), key);
}

function isSecret(descriptor: PluginSettingDescriptor): boolean {
  return descriptor.type === "string" && descriptor.secret === true;
}

export async function readSecret(
  dataDir: string,
  pluginId: string,
  key: string,
): Promise<string | undefined> {
  try {
    return await readFile(secretFilePath(dataDir, pluginId, key), "utf8");
  } catch (error) {
    const code =
      error instanceof Error && "code" in error ? error.code : undefined;
    if (code === "ENOENT") return undefined;
    throw error;
  }
}

interface PluginSettingsStoreArgs {
  db: DbConnection;
  dataDir: string;
  pluginId: string;
  descriptors: PluginSettingDescriptors;
}

function parseStoredSettingValue(
  descriptor: PluginSettingDescriptor,
  raw: string | undefined,
): PluginSettingValue | undefined {
  let parsed: unknown;
  if (raw !== undefined) {
    try {
      parsed = JSON.parse(raw);
    } catch {
      parsed = undefined;
    }
  }
  return coerceStoredPluginSettingValue(descriptor, parsed);
}

export function readPluginSettingsValuesSync(
  args: Omit<PluginSettingsStoreArgs, "dataDir">,
): Record<string, PluginSettingValue | undefined> {
  const stored = getPluginSettingsValues(args.db, args.pluginId);
  const values: Record<string, PluginSettingValue | undefined> = {};
  for (const [key, descriptor] of Object.entries(args.descriptors)) {
    if (isSecret(descriptor)) continue;
    values[key] = parseStoredSettingValue(
      descriptor,
      Object.hasOwn(stored, key) ? stored[key] : undefined,
    );
  }
  return values;
}

export async function readPluginSettingsValues(
  args: PluginSettingsStoreArgs,
): Promise<Record<string, PluginSettingValue | undefined>> {
  const values = readPluginSettingsValuesSync(args);
  for (const [key, descriptor] of Object.entries(args.descriptors)) {
    if (!isSecret(descriptor)) continue;
    values[key] =
      (await readSecret(args.dataDir, args.pluginId, key)) ??
      descriptor.default;
  }
  return values;
}

export async function writePluginSettingsUpdate(
  args: PluginSettingsStoreArgs & { values: Record<string, unknown> },
): Promise<void> {
  const rowUpdates: Record<string, string | null> = {};
  for (const [key, value] of Object.entries(args.values)) {
    const descriptor = Object.hasOwn(args.descriptors, key)
      ? args.descriptors[key]
      : undefined;
    if (!descriptor) continue;
    if (isSecret(descriptor)) {
      const path = secretFilePath(args.dataDir, args.pluginId, key);
      if (value === null) await deleteSecretFile(path);
      else await writeSecretFile(path, value as string);
      continue;
    }
    rowUpdates[key] = value === null ? null : JSON.stringify(value);
  }
  if (Object.keys(rowUpdates).length > 0) {
    setPluginSettingsValues(args.db, args.pluginId, rowUpdates);
  }
}

export interface PluginSettingsView {
  schema: Record<string, PublicPluginSettingDescriptor>;
  values: Record<string, unknown>;
}

function publicSettingDescriptor(
  descriptor: PluginSettingDescriptor,
): PublicPluginSettingDescriptor {
  const publicDescriptor = { ...descriptor };
  delete publicDescriptor.experimental_schema;
  return publicDescriptor;
}

export async function buildPluginSettingsView(
  args: PluginSettingsStoreArgs,
): Promise<PluginSettingsView> {
  const effective = await readPluginSettingsValues(args);
  const values: Record<string, unknown> = {};
  for (const [key, descriptor] of Object.entries(args.descriptors)) {
    if (isSecret(descriptor)) {
      values[key] = {
        set: await stat(secretFilePath(args.dataDir, args.pluginId, key))
          .then(() => true)
          .catch(() => false),
      };
    } else if (effective[key] !== undefined) {
      values[key] = effective[key];
    }
  }
  return {
    schema: Object.fromEntries(
      Object.entries(args.descriptors).map(([key, descriptor]) => [
        key,
        publicSettingDescriptor(descriptor),
      ]),
    ),
    values,
  };
}

function parseStoredJson(raw: string | undefined): unknown {
  if (raw === undefined) return undefined;
  try {
    return JSON.parse(raw);
  } catch {
    return undefined;
  }
}

export async function readProjectPluginSettingsState(
  args: PluginSettingsStoreArgs & { projectId: string },
): Promise<{
  values: Record<string, PluginSettingValue | undefined>;
  overrides: string[];
}> {
  const globalValues = await readPluginSettingsValues(args);
  const stored = getPluginSettingsValues(args.db, args.pluginId);
  return overlayProjectSettingsValues(args.descriptors, globalValues, (key) => {
    const storageKey = projectSettingStorageKey(args.projectId, key);
    return parseStoredJson(
      Object.hasOwn(stored, storageKey) ? stored[storageKey] : undefined,
    );
  });
}

export async function readProjectPluginSettingsValues(
  args: PluginSettingsStoreArgs & { projectId: string },
): Promise<Record<string, PluginSettingValue | undefined>> {
  return (await readProjectPluginSettingsState(args)).values;
}

export function writeProjectPluginSettingsUpdate(
  args: Omit<PluginSettingsStoreArgs, "dataDir"> & {
    projectId: string;
    values: Record<string, unknown>;
  },
): void {
  const rowUpdates: Record<string, string | null> = {};
  for (const [key, value] of Object.entries(args.values)) {
    const descriptor = Object.hasOwn(args.descriptors, key)
      ? args.descriptors[key]
      : undefined;
    if (descriptor?.experimental_projectScope !== true) continue;
    rowUpdates[projectSettingStorageKey(args.projectId, key)] =
      value === null ? null : JSON.stringify(value);
  }
  if (Object.keys(rowUpdates).length > 0) {
    setPluginSettingsValues(args.db, args.pluginId, rowUpdates);
  }
}

export interface ProjectPluginSettingsView extends PluginSettingsView {
  projectOverrides: string[];
}

export async function buildProjectPluginSettingsView(
  args: PluginSettingsStoreArgs & { projectId: string },
): Promise<ProjectPluginSettingsView> {
  const scoped = projectScopedSettingDescriptors(args.descriptors);
  const state = await readProjectPluginSettingsState(args);
  const values: Record<string, unknown> = {};
  for (const key of Object.keys(scoped)) {
    if (state.values[key] !== undefined) values[key] = state.values[key];
  }
  return {
    schema: Object.fromEntries(
      Object.entries(scoped).map(([key, descriptor]) => [
        key,
        publicSettingDescriptor(descriptor),
      ]),
    ),
    values,
    projectOverrides: state.overrides,
  };
}
