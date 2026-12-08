import type {
  InstalledPlugin,
  PluginCachePruneResponse,
  PluginRangeUpgrade,
  PluginSafeModeUpdateResponse,
  PluginSettingDescriptor,
  PluginSettingsResponse,
} from "@bb/server-contract";
import { pluginSettingsUpdateRequestSchema } from "@bb/server-contract";
import { queryOptions, useQuery } from "@tanstack/react-query";
import { createPluginsClient } from "./plugin-client";
import {
  pluginListQueryKey,
  pluginProjectSettingsViewQueryKey,
  pluginSafeModeQueryKey,
  pluginSettingsViewQueryKey,
} from "./query-keys";

type FetchLike = typeof fetch;

type PluginProvenance = InstalledPlugin["provenance"];

interface PluginUpdateFailure {
  version: string;
  label: string;
  at: number | null;
  detail: string;
}

export interface PluginUpdateState {
  outcome: InstalledPlugin["updateState"]["outcome"] | null;
  detail: string | null;
  availableVersion: string | null;
  availableLabel: string | null;
  blockedVersion: string | null;
  blockedLabel: string | null;
  blockedReasons: string[];
  rangeUpgrade: PluginRangeUpgrade | null;
  lastCheckAt: number | null;
  lastFailure: PluginUpdateFailure | null;
}

export interface PluginListItem {
  id: string;
  hasProjectSettings: boolean;
  rootDir: string;
  version: string;
  enabled: boolean;
  status: InstalledPlugin["status"];
  statusDetail: string | null;
  description: string | null;
  name: string | null;
  icon: string | null;
  compactIconUrl: string | null;
  logoUrl: string | null;
  logoDarkUrl: string | null;
  hasSettings: boolean;
  handlerStats: InstalledPlugin["handlerStats"];
  services: InstalledPlugin["services"];
  schedules: InstalledPlugin["schedules"];
  cliCommand: InstalledPlugin["cliCommand"];
  capabilities: InstalledPlugin["capabilities"];
  app: InstalledPlugin["app"];
  provenance: PluginProvenance;
  source: string;
  isOrphanedBuiltin: boolean;
  offeredBy: InstalledPlugin["offeredBy"];
  catalogEntryId: string | null;
  catalogMarketplaceName: string | null;
  categoryId?: InstalledPlugin["categoryId"];
  category?: string;
  publisherLabel: string | null;
  sourceDisplay: string;
  sourceNotice: string | null;
  updateState: PluginUpdateState;
}

export interface PluginListResult {
  plugins: PluginListItem[];
}

export function toEpochMs(
  value: number | string | null | undefined,
): number | null {
  if (typeof value === "number") return Number.isFinite(value) ? value : null;
  if (typeof value === "string") {
    const parsed = Date.parse(value);
    return Number.isNaN(parsed) ? null : parsed;
  }
  return null;
}

export const EMPTY_PLUGIN_UPDATE_STATE: PluginUpdateState = {
  outcome: null,
  detail: null,
  availableVersion: null,
  availableLabel: null,
  blockedVersion: null,
  blockedLabel: null,
  blockedReasons: [],
  rangeUpgrade: null,
  lastCheckAt: null,
  lastFailure: null,
};

export function toPluginListItem(plugin: InstalledPlugin): PluginListItem {
  const state = plugin.updateState;
  return {
    id: plugin.id,
    rootDir: plugin.rootDir,
    version: plugin.version,
    enabled: plugin.enabled,
    status: plugin.status,
    statusDetail: plugin.statusDetail,
    description: plugin.description,
    name: plugin.name,
    icon: plugin.icon,
    compactIconUrl: plugin.iconUrl,
    logoUrl: plugin.logoUrl,
    logoDarkUrl: plugin.logoDarkUrl,
    hasSettings: plugin.hasSettings,
    hasProjectSettings: plugin.hasProjectSettings ?? false,
    handlerStats: plugin.handlerStats,
    services: plugin.services,
    schedules: plugin.schedules,
    cliCommand: plugin.cliCommand,
    capabilities: plugin.capabilities,
    app: plugin.app,
    provenance: plugin.provenance,
    source: plugin.source,
    isOrphanedBuiltin: plugin.isOrphanedBuiltin,
    offeredBy: plugin.offeredBy,
    catalogEntryId: plugin.catalogEntryId ?? null,
    catalogMarketplaceName: plugin.catalogMarketplaceName ?? null,
    categoryId: plugin.categoryId,
    category: plugin.category,
    publisherLabel: plugin.publisherLabel,
    sourceDisplay: plugin.sourceDisplay,
    sourceNotice: plugin.sourceNotice,
    updateState: {
      outcome: state.outcome ?? null,
      detail: state.detail ?? null,
      availableVersion: state.availableVersion ?? null,
      availableLabel: state.availableLabel ?? null,
      blockedVersion: state.blockedVersion ?? null,
      blockedLabel: state.blockedLabel ?? null,
      blockedReasons: state.blockedReasons ?? [],
      rangeUpgrade: state.rangeUpgrade ?? null,
      lastCheckAt: toEpochMs(state.lastCheckAt),
      lastFailure:
        state.lastFailure === undefined
          ? null
          : {
              version: state.lastFailure.version,
              label: state.lastFailure.label,
              at: toEpochMs(state.lastFailure.at),
              detail: state.lastFailure.detail,
            },
    },
  };
}

export async function fetchInstalledPlugins(
  fetchImpl: FetchLike,
  signal?: AbortSignal,
): Promise<InstalledPlugin[]> {
  return (await createPluginsClient(fetchImpl).list({ signal })).plugins;
}

export type PluginSettingFieldDescriptor = PluginSettingDescriptor;

export interface PluginSettingsView {
  schema: Record<string, PluginSettingFieldDescriptor>;
  values: PluginSettingsResponse["values"];
  projectOverrides?: readonly string[];
}

function toPluginSettingsView(
  result: PluginSettingsResponse,
): PluginSettingsView {
  return {
    schema: result.schema,
    values: result.values,
    ...(result.projectOverrides !== undefined
      ? { projectOverrides: result.projectOverrides }
      : {}),
  };
}

async function fetchPluginSettingsView(
  fetchImpl: FetchLike,
  pluginId: string,
  projectId?: string,
): Promise<PluginSettingsView | null> {
  try {
    const result = await createPluginsClient(fetchImpl).getSettings({
      pluginId,
      ...(projectId !== undefined ? { projectId } : {}),
    });
    return toPluginSettingsView(result);
  } catch {
    return null;
  }
}

export async function updatePluginSettings(
  fetchImpl: FetchLike,
  pluginId: string,
  values: Record<string, unknown>,
  projectId?: string,
): Promise<PluginSettingsView> {
  const request = pluginSettingsUpdateRequestSchema.parse({ values });
  const result = await createPluginsClient(fetchImpl).updateSettings({
    pluginId,
    values: request.values,
    ...(projectId !== undefined ? { projectId } : {}),
  });
  return toPluginSettingsView(result);
}

export async function setPluginEnabled(
  fetchImpl: FetchLike,
  pluginId: string,
  enabled: boolean,
): Promise<void> {
  const plugins = createPluginsClient(fetchImpl);
  if (enabled) await plugins.enable({ pluginId });
  else await plugins.disable({ pluginId });
}

export async function reloadPlugin(
  fetchImpl: FetchLike,
  pluginId: string,
): Promise<void> {
  await createPluginsClient(fetchImpl).reload({ pluginId });
}

export async function removePlugin(
  fetchImpl: FetchLike,
  pluginId: string,
): Promise<void> {
  await createPluginsClient(fetchImpl).remove({ pluginId });
}

export async function setPluginSafeMode(
  fetchImpl: FetchLike,
  enabled: boolean,
): Promise<PluginSafeModeUpdateResponse> {
  return createPluginsClient(fetchImpl).experimental_setSafeMode({ enabled });
}

export async function prunePluginCache(
  fetchImpl: FetchLike,
): Promise<PluginCachePruneResponse> {
  return createPluginsClient(fetchImpl).experimental_pruneCache();
}

export function usePluginSafeMode() {
  return useQuery({
    queryKey: pluginSafeModeQueryKey(),
    queryFn: async ({ signal }) =>
      (await createPluginsClient(fetch).experimental_getSafeMode({ signal }))
        .enabled,
    staleTime: 30_000,
  });
}

export function pluginListQueryOptions(args: { enabled: boolean }) {
  return queryOptions({
    queryKey: pluginListQueryKey(args.enabled),
    queryFn: ({ signal }) => fetchInstalledPlugins(fetch, signal),
    enabled: args.enabled,
    staleTime: 30_000,
  });
}

export function usePluginList(args: { enabled: boolean }) {
  return useQuery({
    ...pluginListQueryOptions(args),
    select: (plugins): PluginListResult => ({
      plugins: plugins.map(toPluginListItem),
    }),
  });
}

export function pluginSettingsViewQueryOptions(pluginId: string) {
  return queryOptions({
    queryKey: pluginSettingsViewQueryKey(pluginId),
    queryFn: () => fetchPluginSettingsView(fetch, pluginId),
    staleTime: 30_000,
  });
}

export function usePluginSettingsView(
  pluginId: string,
  options: { enabled: boolean },
) {
  return useQuery({
    ...pluginSettingsViewQueryOptions(pluginId),
    enabled: options.enabled,
  });
}

export function pluginProjectSettingsViewQueryOptions(
  pluginId: string,
  projectId: string,
) {
  return queryOptions({
    queryKey: pluginProjectSettingsViewQueryKey(pluginId, projectId),
    queryFn: () => fetchPluginSettingsView(fetch, pluginId, projectId),
    staleTime: 30_000,
  });
}

export function usePluginProjectSettingsView(
  pluginId: string,
  projectId: string,
) {
  return useQuery(pluginProjectSettingsViewQueryOptions(pluginId, projectId));
}
