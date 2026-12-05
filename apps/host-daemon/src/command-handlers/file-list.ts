import fs from "node:fs/promises";
import path from "node:path";
import { setImmediate as yieldToEventLoop } from "node:timers/promises";
import { fuzzyMatchPaths } from "@bb/fuzzy-match";
import type {
  HostPathEntry,
  HostPathEntryKind,
} from "@bb/host-daemon-contract";
import {
  loadNativeModule,
  walkNativePaths,
  type MxBbNativeAddon,
  type NativePathList,
} from "@multiplex/native";
import { ExpectedCommandDispatchError } from "../command-dispatch-support.js";
import { runInSerialLane } from "../serial-lane.js";
import {
  detectGitRepo,
  runGit,
} from "bb-environment-provider-host/workspace-git";

interface FinalizeListedFilesArgs {
  filePaths: string[];
  limit: number;
  query?: string;
  signal: AbortSignal;
}

interface FinalizedFileList {
  files: FileListEntry[];
  truncated: boolean;
}

interface FileListEntry {
  path: string;
  name: string;
}

export interface ListedPath {
  kind: HostPathEntryKind;
  path: string;
  name: string;
}

interface PathListInclusion {
  includeFiles: boolean;
  includeDirectories: boolean;
}

interface FinalizeListedPathsArgs<
  T extends ListedPath,
> extends PathListInclusion {
  paths: T[];
  limit: number;
  query?: string;
  signal: AbortSignal;
}

type RankedPath<T extends ListedPath> = T &
  Pick<HostPathEntry, "score" | "positions">;

interface FinalizedPathList<T extends ListedPath> {
  paths: RankedPath<T>[];
  truncated: boolean;
}

interface ListPathsRecursivelyArgs extends PathListInclusion {
  dir: string;
  root: string;
  includeHidden: boolean;
  excludeNames: ReadonlySet<string>;
  ignoredPaths: ReadonlySet<string>;
  maxPaths: number;
  results: ListedPath[];
}

export interface ListWorkspacePathsArgs extends PathListInclusion {
  root: string;
  includeHidden: boolean;
  excludeNames: readonly string[];
  respectGitIgnore: boolean;
}

interface ListWorkspacePathCandidatesArgs extends ListWorkspacePathsArgs {
  limit: number;
  query?: string;
}

interface CachedListing {
  completedAt: number;
  paths: ListedPath[];
}

const pendingListings = new Map<string, Promise<ListedPath[]>>();
const cachedListings = new Map<string, CachedListing>();

const SLOW_LISTING_MS = 500;
const CACHED_LISTING_REFRESH_AFTER_MS = 2_000;
const CACHED_LISTING_MAX_AGE_MS = 30_000;

const RANKING_CHUNK_SIZE = 10_000;
const CHUNKED_RANKING_LANE = "chunked-ranking";
const chunkedRankingLanes = new Map<string, Promise<void>>();

export function listWorkspacePathCandidates(
  args: ListWorkspacePathCandidatesArgs,
): Promise<ListedPath[]> {
  const native =
    process.platform === "win32" ? null : loadNativeModule("files");
  if (native !== null) {
    return listNativeWorkspacePathCandidates(native, args).catch(
      (error: unknown) => {
        if (isNodeFsError(error)) throw error;
        return listJsWorkspacePathCandidates(args);
      },
    );
  }
  return listJsWorkspacePathCandidates(args);
}

function listJsWorkspacePathCandidates(
  args: ListWorkspacePathCandidatesArgs,
): Promise<ListedPath[]> {
  if (args.query) return listWorkspacePaths(args);
  return discoverWorkspacePaths(args, args.limit + 1);
}

function isNodeFsError(error: unknown): boolean {
  return (
    error instanceof Error &&
    typeof (error as NodeJS.ErrnoException).code === "string"
  );
}

interface NativeListing {
  list: NativePathList;
  completedAt: number;
  slow: boolean;
  evictTimer: ReturnType<typeof setTimeout>;
}

const NATIVE_CANDIDATE_MARGIN = 64;
const NATIVE_LISTING_IDLE_MS = 60_000;
const nativeListings = new Map<string, NativeListing>();
const pendingNativeListings = new Map<string, Promise<NativePathList>>();

function workspacePathListingKey(args: ListWorkspacePathsArgs): string {
  return JSON.stringify([
    args.root,
    args.includeHidden,
    [...new Set(args.excludeNames)].sort(),
    args.respectGitIgnore,
    args.includeFiles,
    args.includeDirectories,
  ]);
}

async function listNativeWorkspacePathCandidates(
  native: MxBbNativeAddon,
  args: ListWorkspacePathCandidatesArgs,
): Promise<ListedPath[]> {
  if (!args.query) {
    const list = await walkWorkspacePathsNative(native, args, {
      maxPaths: args.limit + 1,
      watch: false,
    });
    return list.slice(0, list.length);
  }
  const list = await nativeWorkspacePathList(native, args);
  const picked = await list.candidates(
    args.query,
    args.limit + 1 + NATIVE_CANDIDATE_MARGIN,
  );
  return picked === null ? list.slice(0, list.length) : list.pick(picked);
}

export function nativeWorkspacePathList(
  native: MxBbNativeAddon,
  args: ListWorkspacePathsArgs,
): Promise<NativePathList> {
  const key = workspacePathListingKey(args);
  const cached = nativeListings.get(key);
  if (cached !== undefined) {
    const ageMs = Date.now() - cached.completedAt;
    const usable = cached.list.watching
      ? !cached.list.stale
      : cached.slow && ageMs < CACHED_LISTING_MAX_AGE_MS;
    if (usable) {
      cached.evictTimer.refresh();
      const refreshAfterMs = cached.list.watching
        ? CACHED_LISTING_MAX_AGE_MS
        : CACHED_LISTING_REFRESH_AFTER_MS;
      if (ageMs >= refreshAfterMs) {
        void refreshNativeWorkspacePathList(native, key, args).catch(
          () => undefined,
        );
      }
      return Promise.resolve(cached.list);
    }
  }
  return refreshNativeWorkspacePathList(native, key, args);
}

function refreshNativeWorkspacePathList(
  native: MxBbNativeAddon,
  key: string,
  args: ListWorkspacePathsArgs,
): Promise<NativePathList> {
  const existing = pendingNativeListings.get(key);
  if (existing) return existing;
  const startedAt = Date.now();
  const listing = walkWorkspacePathsNative(native, args, { watch: true })
    .then(
      (list) => {
        const completedAt = Date.now();
        const slow = completedAt - startedAt >= SLOW_LISTING_MS;
        if (list.watching || slow) {
          cacheNativeListing(key, { list, completedAt, slow });
        } else {
          dropNativeListing(key);
        }
        return list;
      },
      (error: unknown) => {
        dropNativeListing(key);
        throw error;
      },
    )
    .finally(() => {
      pendingNativeListings.delete(key);
    });
  pendingNativeListings.set(key, listing);
  return listing;
}

function cacheNativeListing(
  key: string,
  listing: Omit<NativeListing, "evictTimer">,
): void {
  dropNativeListing(key);
  const evictTimer = setTimeout(() => {
    if (nativeListings.get(key)?.list === listing.list) dropNativeListing(key);
  }, NATIVE_LISTING_IDLE_MS).unref();
  nativeListings.set(key, { ...listing, evictTimer });
}

function dropNativeListing(key: string): void {
  const existing = nativeListings.get(key);
  if (existing === undefined) return;
  nativeListings.delete(key);
  clearTimeout(existing.evictTimer);
  existing.list.close();
}

async function walkWorkspacePathsNative(
  native: MxBbNativeAddon,
  args: ListWorkspacePathsArgs,
  options: { maxPaths?: number; watch: boolean },
): Promise<NativePathList> {
  return walkNativePaths(native, args.root, {
    includeHidden: args.includeHidden,
    includeFiles: args.includeFiles,
    includeDirectories: args.includeDirectories,
    excludeNames: args.excludeNames,
    ignoredPaths: [...(await listGitIgnoredPaths(args))],
    watch: options.watch,
    ...(options.maxPaths === undefined ? {} : { maxPaths: options.maxPaths }),
  });
}

export function listWorkspacePaths(
  args: ListWorkspacePathsArgs,
): Promise<ListedPath[]> {
  const key = workspacePathListingKey(args);
  const cached = cachedListings.get(key);
  const cachedAgeMs = cached ? Date.now() - cached.completedAt : null;
  if (
    cached === undefined ||
    cachedAgeMs === null ||
    cachedAgeMs >= CACHED_LISTING_MAX_AGE_MS
  ) {
    return refreshWorkspacePaths(key, args);
  }
  if (cachedAgeMs >= CACHED_LISTING_REFRESH_AFTER_MS) {
    void refreshWorkspacePaths(key, args).catch(() => undefined);
  }
  return Promise.resolve(cached.paths);
}

function refreshWorkspacePaths(
  key: string,
  args: ListWorkspacePathsArgs,
): Promise<ListedPath[]> {
  const existing = pendingListings.get(key);
  if (existing) return existing;
  const startedAt = Date.now();
  const listing = discoverWorkspacePaths(args, Number.POSITIVE_INFINITY)
    .then(
      (paths) => {
        const completedAt = Date.now();
        if (completedAt - startedAt >= SLOW_LISTING_MS) {
          cacheListing(key, { completedAt, paths });
        } else {
          cachedListings.delete(key);
        }
        return paths;
      },
      (error: unknown) => {
        cachedListings.delete(key);
        throw error;
      },
    )
    .finally(() => {
      pendingListings.delete(key);
    });
  pendingListings.set(key, listing);
  return listing;
}

function cacheListing(key: string, listing: CachedListing): void {
  cachedListings.set(key, listing);
  setTimeout(() => {
    if (cachedListings.get(key) === listing) {
      cachedListings.delete(key);
    }
  }, CACHED_LISTING_MAX_AGE_MS).unref();
}

async function listGitIgnoredPaths(
  args: ListWorkspacePathsArgs,
): Promise<Set<string>> {
  const ignoredPaths = new Set<string>();
  if (
    args.respectGitIgnore &&
    (await detectGitRepo(args.root, { timeoutMs: 5_000 }))
  ) {
    const result = await runGit(
      [
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "-z",
      ],
      { cwd: args.root, timeoutMs: 5_000 },
    );
    for (const entry of result.stdout.split("\0")) {
      if (entry.length > 0) ignoredPaths.add(entry.replace(/\/$/, ""));
    }
  }
  return ignoredPaths;
}

async function discoverWorkspacePaths(
  args: ListWorkspacePathsArgs,
  maxPaths: number,
): Promise<ListedPath[]> {
  const ignoredPaths = await listGitIgnoredPaths(args);
  const results: ListedPath[] = [];
  await listPathsRecursively({
    dir: args.root,
    root: args.root,
    includeHidden: args.includeHidden,
    excludeNames: new Set(args.excludeNames),
    ignoredPaths,
    includeFiles: args.includeFiles,
    includeDirectories: args.includeDirectories,
    maxPaths,
    results,
  });
  return results;
}

const ALWAYS_EXCLUDED_NAMES: ReadonlySet<string> = new Set([".git"]);

function shouldIncludePath(
  pathKind: HostPathEntryKind,
  inclusion: PathListInclusion,
): boolean {
  return pathKind === "directory"
    ? inclusion.includeDirectories
    : inclusion.includeFiles;
}

function toFileListEntry(pathEntry: ListedPath): FileListEntry {
  return {
    path: pathEntry.path,
    name: pathEntry.name,
  };
}

function toListedFile(filePath: string): ListedPath {
  return {
    kind: "file",
    path: filePath,
    name: path.basename(filePath),
  };
}

export function normalizeListedPath(relativePath: string): string {
  return relativePath.replace(/\\/g, "/");
}

export async function finalizeListedFiles(
  args: FinalizeListedFilesArgs,
): Promise<FinalizedFileList> {
  const result = await finalizeListedPaths({
    paths: args.filePaths.map(toListedFile),
    limit: args.limit,
    includeFiles: true,
    includeDirectories: false,
    signal: args.signal,
    ...(args.query ? { query: args.query } : {}),
  });

  return {
    files: result.paths.map(toFileListEntry),
    truncated: result.truncated,
  };
}

function matchListedPaths<T extends ListedPath>(
  items: readonly T[],
  query: string,
  limit: number,
) {
  return fuzzyMatchPaths({
    items,
    query,
    getPath: (pathEntry) => pathEntry.path,
    limit,
  });
}

function throwIfPathSearchCancelled(signal: AbortSignal): void {
  if (signal.aborted) {
    throw new ExpectedCommandDispatchError(
      "cancelled",
      "Path search was cancelled",
    );
  }
}

async function rankListedPathsInChunks<T extends ListedPath>(
  items: readonly T[],
  query: string,
  limit: number,
  signal: AbortSignal,
) {
  const candidates: T[] = [];
  for (let start = 0; start < items.length; start += RANKING_CHUNK_SIZE) {
    await yieldToEventLoop();
    throwIfPathSearchCancelled(signal);
    const chunk = items.slice(start, start + RANKING_CHUNK_SIZE);
    for (const match of matchListedPaths(chunk, query, limit)) {
      candidates.push(match.item);
    }
  }
  await yieldToEventLoop();
  throwIfPathSearchCancelled(signal);
  return matchListedPaths(candidates, query, limit);
}

async function rankListedPaths<T extends ListedPath>(
  items: readonly T[],
  query: string,
  limit: number,
  signal: AbortSignal,
) {
  if (items.length <= RANKING_CHUNK_SIZE) {
    return matchListedPaths(items, query, limit);
  }
  return runInSerialLane(chunkedRankingLanes, CHUNKED_RANKING_LANE, () =>
    rankListedPathsInChunks(items, query, limit, signal),
  );
}

export async function finalizeListedPaths<T extends ListedPath>(
  args: FinalizeListedPathsArgs<T>,
): Promise<FinalizedPathList<T>> {
  throwIfPathSearchCancelled(args.signal);
  const pathEntries = args.paths.filter((pathEntry) =>
    shouldIncludePath(pathEntry.kind, args),
  );
  let rankedEntries: RankedPath<T>[];

  if (args.query) {
    const matches = await rankListedPaths(
      pathEntries,
      args.query,
      args.limit + 1,
      args.signal,
    );
    rankedEntries = matches.map((match) => ({
      ...match.item,
      score: match.score,
      positions: match.positions,
    }));
  } else {
    rankedEntries = pathEntries.slice(0, args.limit + 1).map((pathEntry) => ({
      ...pathEntry,
      score: 0,
      positions: [],
    }));
  }

  let truncated = false;
  if (rankedEntries.length > args.limit) {
    rankedEntries = rankedEntries.slice(0, args.limit);
    truncated = true;
  }

  return {
    paths: rankedEntries,
    truncated,
  };
}

async function listPathsRecursively(
  args: ListPathsRecursivelyArgs,
): Promise<void> {
  if (args.results.length >= args.maxPaths) return;
  const entries = await fs.readdir(args.dir, { withFileTypes: true });
  const results = args.results;
  for (const entry of entries) {
    if (results.length >= args.maxPaths) return;
    if (ALWAYS_EXCLUDED_NAMES.has(entry.name)) continue;
    if (args.excludeNames.has(entry.name)) continue;
    if (!args.includeHidden && entry.name.startsWith(".")) continue;
    if (entry.isSymbolicLink()) continue;

    const fullPath = path.join(args.dir, entry.name);
    const relativePath = normalizeListedPath(
      path.relative(args.root, fullPath),
    );
    if (
      args.excludeNames.has(relativePath) ||
      args.ignoredPaths.has(relativePath)
    )
      continue;
    if (entry.isDirectory()) {
      if (args.includeDirectories) {
        results.push({
          kind: "directory",
          path: relativePath,
          name: entry.name,
        });
      }
      await listPathsRecursively({
        ...args,
        dir: fullPath,
      });
      continue;
    }

    if (args.includeFiles) {
      results.push({
        kind: "file",
        path: relativePath,
        name: entry.name,
      });
    }
  }
}
