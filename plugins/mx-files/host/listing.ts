import fs from "node:fs/promises";
import path from "node:path";
import {
  DIRECTORY_MAX_ENTRIES,
  LIST_MAX_FILES,
  LIST_MAX_IGNORED,
  type DirectoryListing,
  type FileChange,
  type FileListing,
} from "../contract.js";
import type { CaptureRunner, ToolResolver } from "./process.js";

const LIST_TIMEOUT_MS = 15_000;
const LIST_MAX_BYTES = 6 * 1024 * 1024;
const WALK_LAZY_DIRECTORIES = new Set(["node_modules"]);

export interface ListingDependencies {
  resolveTool: ToolResolver;
  capture: CaptureRunner;
}

function records(output: string, truncated: boolean): string[] {
  const parts = output.split("\0");
  parts.pop();
  if (truncated) parts.pop();
  return parts;
}

export function parseTaggedFiles(
  output: string,
  truncatedOutput: boolean,
  maxFiles = LIST_MAX_FILES,
): Pick<FileListing, "files" | "changes" | "truncated"> {
  const files = new Set<string>();
  const changes: Record<string, FileChange> = {};
  let truncated = truncatedOutput;
  for (const record of records(output, truncatedOutput)) {
    if (record.length < 3 || record.charAt(1) !== " ") continue;
    const tag = record.charAt(0);
    const file = record.slice(2);
    if (!files.has(file)) {
      if (files.size >= maxFiles) {
        truncated = true;
        continue;
      }
      files.add(file);
    }
    if (tag === "?") changes[file] = "untracked";
    else if (tag === "R") changes[file] = "deleted";
    else if ((tag === "C" || tag === "M") && changes[file] !== "deleted") {
      changes[file] = "modified";
    }
  }
  return { files: [...files], changes, truncated };
}

export function parseIgnored(
  output: string,
  truncatedOutput: boolean,
  maxEntries = LIST_MAX_IGNORED,
): { ignored: string[]; truncated: boolean } {
  const entries = records(output, truncatedOutput).filter(
    (entry) => entry !== "",
  );
  return {
    ignored: entries.slice(0, maxEntries),
    truncated: truncatedOutput || entries.length > maxEntries,
  };
}

async function walkListing(
  root: string,
  signal: AbortSignal,
  maxFiles: number,
): Promise<FileListing> {
  const files: string[] = [];
  const ignored: string[] = [];
  const queue: string[] = [""];
  let truncated = false;
  while (queue.length > 0 && !signal.aborted) {
    const directory = queue.shift() ?? "";
    let entries;
    try {
      entries = await fs.readdir(path.join(root, directory), {
        withFileTypes: true,
      });
    } catch {
      continue;
    }
    for (const entry of entries) {
      const relative =
        directory === "" ? entry.name : `${directory}/${entry.name}`;
      if (entry.isDirectory()) {
        if (entry.name === ".git") continue;
        if (WALK_LAZY_DIRECTORIES.has(entry.name)) ignored.push(`${relative}/`);
        else queue.push(relative);
      } else if (files.length < maxFiles) {
        files.push(relative);
      } else {
        truncated = true;
        queue.length = 0;
        break;
      }
    }
  }
  return { git: false, files, changes: {}, ignored, truncated };
}

export async function listWorkspaceFiles(
  root: string,
  includeIgnored: boolean,
  signal: AbortSignal,
  deps: ListingDependencies,
): Promise<FileListing> {
  const git = deps.resolveTool("git");
  if (git !== null) {
    const tagged = await deps.capture(
      git,
      ["ls-files", "-z", "-t", "-c", "-o", "-m", "-d", "--exclude-standard"],
      {
        cwd: root,
        signal,
        timeoutMs: LIST_TIMEOUT_MS,
        maxBytes: LIST_MAX_BYTES,
      },
    );
    if (tagged.code === 0 || (tagged.truncated && tagged.stdout.length > 0)) {
      const listing = parseTaggedFiles(tagged.stdout, tagged.truncated);
      if (!includeIgnored) return { git: true, ...listing, ignored: [] };
      const ignoredOutput = await deps.capture(
        git,
        ["ls-files", "-z", "-o", "-i", "--exclude-standard", "--directory"],
        {
          cwd: root,
          signal,
          timeoutMs: LIST_TIMEOUT_MS,
          maxBytes: LIST_MAX_BYTES,
        },
      );
      const ignored =
        ignoredOutput.code === 0 || ignoredOutput.truncated
          ? parseIgnored(ignoredOutput.stdout, ignoredOutput.truncated)
          : { ignored: [], truncated: false };
      return {
        git: true,
        ...listing,
        ignored: ignored.ignored,
        truncated: listing.truncated || ignored.truncated,
      };
    }
  }
  const walked = await walkListing(root, signal, LIST_MAX_FILES);
  return includeIgnored ? walked : { ...walked, ignored: [] };
}

export function resolveInside(root: string, relative: string): string | null {
  const normalized = relative.replace(/\\/g, "/").replace(/^\/+|\/+$/g, "");
  if (normalized.split("/").some((part) => part === "..")) return null;
  const resolved = path.resolve(root, normalized);
  const base = path.resolve(root);
  return resolved === base || resolved.startsWith(`${base}${path.sep}`)
    ? resolved
    : null;
}

export async function listDirectory(
  root: string,
  relative: string,
  maxEntries = DIRECTORY_MAX_ENTRIES,
): Promise<DirectoryListing> {
  const target = resolveInside(root, relative);
  if (target === null) throw new Error("That folder is outside the workspace.");
  let entries;
  try {
    entries = await fs.readdir(target, { withFileTypes: true });
  } catch (error) {
    if (
      typeof error === "object" &&
      error !== null &&
      Reflect.get(error, "code") === "ENOENT"
    ) {
      return { entries: [], truncated: false };
    }
    throw error;
  }
  const listed = entries
    .filter((entry) => entry.name !== ".git")
    .map((entry) => ({ name: entry.name, directory: entry.isDirectory() }))
    .sort(
      (left, right) =>
        Number(right.directory) - Number(left.directory) ||
        (left.name < right.name ? -1 : left.name > right.name ? 1 : 0),
    );
  return {
    entries: listed.slice(0, maxEntries),
    truncated: listed.length > maxEntries,
  };
}
