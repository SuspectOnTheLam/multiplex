export interface NativeInfo {
  version: string;
  apiVersion: number;
  platform: string;
  arch: string;
}

export interface NativeCapabilityFlags {
  cwd: boolean;
  watcher: boolean;
  files: boolean;
  pty: boolean;
  git: boolean;
  db: boolean;
  timeline: boolean;
}

export interface ProcessCwd {
  pid: number;
  cwd: string;
}

export interface ProcessInspection {
  pid: number;
  inspected: boolean;
  matched: boolean;
}

export interface ListPathsOptions {
  limit?: number;
  includeHidden?: boolean;
  respectGitignore?: boolean;
}

export interface FuzzyMatch {
  index: number;
  score: number;
  positions: number[];
}

export interface FilesWalkOptions {
  includeHidden: boolean;
  includeFiles: boolean;
  includeDirectories: boolean;
  excludeNames: readonly string[];
  ignoredPaths: readonly string[];
  maxPaths?: number;
  watch?: boolean;
}

export interface FilesPathEntry {
  kind: "file" | "directory";
  path: string;
  name: string;
}

export interface FilesContentSearchOptions {
  caseInsensitive?: boolean;
  regex?: boolean;
  limit?: number;
  maxFileBytes?: number;
}

export interface FilesPathList {
  readonly length: number;
  readonly stale: boolean;
  readonly watching: boolean;
  slice(start: number, end: number): FilesPathEntry[];
  pick(indices: readonly number[]): FilesPathEntry[];
  candidates(query: string, limit: number): Promise<number[] | null>;
  searchContent(
    pattern: string,
    options: FilesContentSearchOptions,
  ): Promise<ContentMatch[]>;
  close(): void;
}

export interface SearchContentOptions {
  limit?: number;
  caseInsensitive?: boolean;
  includeHidden?: boolean;
}

export interface ContentMatch {
  path: string;
  lineNumber: number;
  line: string;
}

export interface GitHeadInfo {
  headOid?: string;
  branch?: string;
  detached: boolean;
  gitDir: string;
  commonDir: string;
  workDir?: string;
}

export interface GitReadOutput {
  stdout: string;
  exitCode: number;
}

export interface NativeDbOptions {
  readers?: number;
}

export type NativeDbParam = string | number | boolean | null;

export interface NativeDb {
  readonly readerCount: number;
  executeBatch(sql: string): void;
  run(sql: string, params?: readonly NativeDbParam[]): number;
  queryJson(sql: string, params?: readonly NativeDbParam[]): string;
  close(): void;
}

export interface NativeDbConstructor {
  open(path: string, options?: NativeDbOptions): NativeDb;
}

export type NativeClass = abstract new (...args: never[]) => unknown;

export interface WatcherEvent {
  path: string;
  type: "create" | "update" | "delete";
}

export interface WatcherBatch {
  events: WatcherEvent[];
  error?: string | null;
}

export interface WatcherIgnoreSegment {
  name: string;
  minIndex: number;
}

export interface WatcherSubscribeOptions {
  ignorePaths: readonly string[];
  ignoreSegments: readonly WatcherIgnoreSegment[];
}

export interface WatcherSubscription {
  unsubscribe(): void;
}

export interface WatcherIgnoreMatcher {
  isIgnored(paths: readonly string[]): boolean[];
  invalidate(): void;
}

export interface WatcherIgnoreMatcherConstructor {
  new (root: string): WatcherIgnoreMatcher;
}

export interface TerminalMirror {
  readonly title: string | null;
  process(data: Uint8Array): void;
  resize(cols: number, rows: number): void;
  screenText(): string;
  tailText(lines: number): string;
  snapshot(maxHistory: number): Buffer;
}

export interface TerminalMirrorConstructor {
  new (cols: number, rows: number, scrollback?: number): TerminalMirror;
}

export interface NativePtySpawnOptions {
  file: string;
  args: readonly string[];
  env: readonly string[];
  cwd: string;
  cols: number;
  rows: number;
}

export interface NativePtyExit {
  exitCode: number;
  signal: number;
}

export interface NativePty {
  readonly pid: number;
  takeOutput(maxBytes: number): Buffer | null;
  takeExit(): NativePtyExit | null;
  write(data: Uint8Array): void;
  resize(cols: number, rows: number): void;
  pause(): void;
  resume(): void;
  hasExited(): boolean;
  kill(signal: number): boolean;
  close(): void;
}

export interface Utf8Sanitizer {
  push(data: Uint8Array): Buffer;
  finish(): Buffer;
}

export interface Utf8SanitizerConstructor {
  new (): Utf8Sanitizer;
}

export interface TimelineFoldDelta {
  upsertIds: string[];
  changedIds: string[];
  removedIds: string[];
  orderChanged: boolean;
}

export interface TimelineFold {
  readonly rowCount: number;
  apply(rowsJson: string): TimelineFoldDelta;
  reset(): void;
}

export interface TimelineFoldConstructor {
  new (): TimelineFold;
}

export interface MxBbNativeAddon {
  nativeInfo(): NativeInfo;
  nativeCapabilities(): NativeCapabilityFlags;

  cwdListProcesses(): ProcessCwd[];
  cwdProcessesUnder(directories: readonly string[]): Promise<ProcessCwd[]>;
  cwdInspectProcesses(
    pids: readonly number[],
    directory: string,
  ): Promise<ProcessInspection[]>;
  cwdInspectSupported(): boolean;

  watcherBackend(): string;
  WatcherIgnoreMatcher: WatcherIgnoreMatcherConstructor;
  watcherSubscribe(
    dir: string,
    options: WatcherSubscribeOptions,
    callback: (batch: WatcherBatch) => void,
  ): WatcherSubscription;
  WatcherSubscription: NativeClass;

  filesListPaths(root: string, options?: ListPathsOptions): string[];
  filesFuzzyMatch(
    query: string,
    candidates: readonly string[],
    limit: number,
  ): FuzzyMatch[];
  filesSearchContent(
    root: string,
    pattern: string,
    options?: SearchContentOptions,
  ): Promise<ContentMatch[]>;
  filesWalkPaths(
    root: string,
    options: FilesWalkOptions,
  ): Promise<FilesPathList>;
  filesPathCandidates(
    paths: readonly string[],
    query: string,
    limit: number,
  ): Promise<number[] | null>;
  FilesPathList: NativeClass;

  TerminalMirror?: TerminalMirrorConstructor;
  ptySpawn?: (options: NativePtySpawnOptions, onReady: () => void) => NativePty;
  NativePty?: unknown;
  Utf8Sanitizer?: Utf8SanitizerConstructor;

  gitHeadInfo(path: string): GitHeadInfo;
  gitRevParse(path: string, rev: string): string | null;
  gitRead(
    cwd: string,
    args: string[],
    input?: string | null,
  ): Promise<GitReadOutput | null>;
  gitReadSync(
    cwd: string,
    args: string[],
    input?: string | null,
  ): GitReadOutput | null;
  gitToplevel?: (path: string) => string;

  dbSqliteVersion(): string;
  NativeDb: NativeDbConstructor;

  TimelineFold: TimelineFoldConstructor;
}

export const NATIVE_API_VERSION = 1;

export const NATIVE_MODULE_NAMES = [
  "cwd",
  "watcher",
  "files",
  "pty",
  "git",
  "db",
  "timeline",
] as const satisfies readonly (keyof NativeCapabilityFlags)[];

export type NativeModuleName = (typeof NATIVE_MODULE_NAMES)[number];

export const NATIVE_MODULE_EXPORTS: Record<
  NativeModuleName,
  readonly (keyof MxBbNativeAddon)[]
> = {
  cwd: [
    "cwdListProcesses",
    "cwdProcessesUnder",
    "cwdInspectProcesses",
    "cwdInspectSupported",
  ],
  watcher: [
    "watcherBackend",
    "WatcherIgnoreMatcher",
    "watcherSubscribe",
    "WatcherSubscription",
  ],
  files: [
    "filesListPaths",
    "filesFuzzyMatch",
    "filesSearchContent",
    "filesWalkPaths",
    "filesPathCandidates",
    "FilesPathList",
  ],
  pty: ["TerminalMirror", "ptySpawn", "NativePty", "Utf8Sanitizer"],
  git: ["gitHeadInfo", "gitRevParse", "gitRead", "gitReadSync"],
  db: ["dbSqliteVersion", "NativeDb"],
  timeline: ["TimelineFold"],
};
