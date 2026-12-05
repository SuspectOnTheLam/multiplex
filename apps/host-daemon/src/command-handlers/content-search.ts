import fs from "node:fs/promises";
import path from "node:path";
import { loadNativeModule } from "@multiplex/native";
import { ExpectedCommandDispatchError } from "../command-dispatch-support.js";
import {
  listWorkspacePaths,
  nativeWorkspacePathList,
  type ListWorkspacePathsArgs,
} from "./file-list.js";

export interface WorkspaceContentSearchArgs {
  root: string;
  query: string;
  includeHidden: boolean;
  excludeNames: readonly string[];
  respectGitIgnore: boolean;
  caseInsensitive: boolean;
  limit: number;
  maxFileBytes?: number;
  signal: AbortSignal;
}

export interface WorkspaceContentMatch {
  path: string;
  lineNumber: number;
  line: string;
}

export interface WorkspaceContentSearchResult {
  matches: WorkspaceContentMatch[];
  truncated: boolean;
}

export const CONTENT_SEARCH_MAX_FILE_BYTES = 10 * 1024 * 1024;
export const CONTENT_SEARCH_MAX_LINE_BYTES = 2_000;

function throwIfCancelled(signal: AbortSignal): void {
  if (signal.aborted) {
    throw new ExpectedCommandDispatchError(
      "cancelled",
      "Content search was cancelled",
    );
  }
}

function listingArgs(args: WorkspaceContentSearchArgs): ListWorkspacePathsArgs {
  return {
    root: args.root,
    includeHidden: args.includeHidden,
    excludeNames: [...args.excludeNames],
    respectGitIgnore: args.respectGitIgnore,
    includeFiles: true,
    includeDirectories: false,
  };
}

function finish(
  matches: WorkspaceContentMatch[],
  limit: number,
): WorkspaceContentSearchResult {
  return {
    matches: matches.slice(0, limit),
    truncated: matches.length > limit,
  };
}

export async function searchWorkspaceContent(
  args: WorkspaceContentSearchArgs,
): Promise<WorkspaceContentSearchResult> {
  throwIfCancelled(args.signal);
  if (args.query.length === 0 || args.limit <= 0) {
    return { matches: [], truncated: false };
  }
  const maxFileBytes = args.maxFileBytes ?? CONTENT_SEARCH_MAX_FILE_BYTES;
  const native =
    process.platform === "win32" ? null : loadNativeModule("files");
  if (native !== null) {
    const list = await nativeWorkspacePathList(native, listingArgs(args));
    throwIfCancelled(args.signal);
    const matches = await list.searchContent(args.query, {
      caseInsensitive: args.caseInsensitive,
      limit: args.limit + 1,
      maxFileBytes,
    });
    throwIfCancelled(args.signal);
    return finish(matches, args.limit);
  }
  const paths = await listWorkspacePaths(listingArgs(args));
  const matches = await searchFilesInJs({
    root: args.root,
    files: paths.map((entry) => entry.path),
    query: args.query,
    caseInsensitive: args.caseInsensitive,
    limit: args.limit + 1,
    maxFileBytes,
    signal: args.signal,
  });
  return finish(matches, args.limit);
}

function cutLine(line: string): string {
  const bytes = Buffer.from(line, "utf8");
  if (bytes.length <= CONTENT_SEARCH_MAX_LINE_BYTES) return line;
  let end = CONTENT_SEARCH_MAX_LINE_BYTES;
  while (end > 0 && (bytes[end]! & 0xc0) === 0x80) end -= 1;
  return bytes.subarray(0, end).toString("utf8");
}

async function searchFilesInJs(args: {
  root: string;
  files: readonly string[];
  query: string;
  caseInsensitive: boolean;
  limit: number;
  maxFileBytes: number;
  signal: AbortSignal;
}): Promise<WorkspaceContentMatch[]> {
  const needle = args.caseInsensitive ? args.query.toLowerCase() : args.query;
  const matches: WorkspaceContentMatch[] = [];
  for (const file of args.files) {
    throwIfCancelled(args.signal);
    const fullPath = path.join(args.root, file);
    let content: Buffer;
    try {
      const stat = await fs.stat(fullPath);
      if (!stat.isFile() || stat.size > args.maxFileBytes) continue;
      content = await fs.readFile(fullPath);
    } catch {
      continue;
    }
    if (content.includes(0)) continue;
    const lines = content.toString("utf8").split("\n");
    if (lines.at(-1) === "") lines.pop();
    for (const [index, rawLine] of lines.entries()) {
      const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
      const haystack = args.caseInsensitive ? line.toLowerCase() : line;
      if (!haystack.includes(needle)) continue;
      matches.push({ path: file, lineNumber: index + 1, line: cutLine(line) });
      if (matches.length >= args.limit) return matches;
    }
  }
  return matches;
}
