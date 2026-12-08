import fs from "node:fs/promises";
import path from "node:path";
import {
  SEARCH_DEFAULT_MAX_RESULTS,
  SEARCH_MAX_PER_FILE,
  type SearchEngine,
  type SearchOptions,
  type SearchResult,
} from "../contract.js";
import { createPathFilter, gitPathspecs, ripgrepGlobArgs } from "./glob.js";
import {
  byteOffsetToIndex,
  compileMatcher,
  findRanges,
  isAscii,
  type Range,
} from "./matcher.js";
import type { LineRunner, ToolCheck } from "./process.js";
import { ResultCollector, type RawMatch } from "./results.js";

export const SEARCH_TIMEOUT_MS = 20_000;
export const MAX_SEARCH_FILE_BYTES = 4 * 1024 * 1024;
export const SCAN_MAX_FILES = 20_000;
export const SCAN_MAX_FILE_BYTES = 1024 * 1024;
const SCAN_SKIPPED_DIRECTORIES = new Set([".git", "node_modules"]);

export interface SearchRequest extends SearchOptions {
  root: string;
}

export interface SearchDependencies {
  hasTool: ToolCheck;
  runLines: LineRunner;
  now(): number;
}

function trimEol(text: string): string {
  if (text.endsWith("\r\n")) return text.slice(0, -2);
  if (text.endsWith("\n") || text.endsWith("\r")) return text.slice(0, -1);
  return text;
}

function stripDotSlash(file: string): string {
  return file.startsWith("./") ? file.slice(2) : file;
}

function decodeRgText(value: unknown): string | null {
  if (typeof value !== "object" || value === null) return null;
  const text: unknown = Reflect.get(value, "text");
  if (typeof text === "string") return text;
  const bytes: unknown = Reflect.get(value, "bytes");
  if (typeof bytes === "string")
    return Buffer.from(bytes, "base64").toString("utf8");
  return null;
}

export function parseRipgrepLine(
  line: string,
  separator: string = path.sep,
): RawMatch | null {
  if (!line.startsWith('{"type":"match"')) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(line);
  } catch {
    return null;
  }
  const data: unknown =
    typeof parsed === "object" && parsed !== null
      ? Reflect.get(parsed, "data")
      : null;
  if (typeof data !== "object" || data === null) return null;
  const file = decodeRgText(Reflect.get(data, "path"));
  const rawText = decodeRgText(Reflect.get(data, "lines"));
  const lineNumber: unknown = Reflect.get(data, "line_number");
  const submatches: unknown = Reflect.get(data, "submatches");
  if (file === null || rawText === null || typeof lineNumber !== "number")
    return null;
  const text = trimEol(rawText);
  const ascii = isAscii(text);
  const ranges: Range[] = [];
  if (Array.isArray(submatches)) {
    for (const submatch of submatches as unknown[]) {
      if (typeof submatch !== "object" || submatch === null) continue;
      const start: unknown = Reflect.get(submatch, "start");
      const end: unknown = Reflect.get(submatch, "end");
      if (typeof start !== "number" || typeof end !== "number") continue;
      const from = ascii ? start : byteOffsetToIndex(text, start);
      const to = Math.min(
        text.length,
        ascii ? end : byteOffsetToIndex(text, end),
      );
      if (to > from) ranges.push([from, to]);
    }
  }
  return {
    path: stripDotSlash(separator === "\\" ? file.replace(/\\/gu, "/") : file),
    line: lineNumber,
    text,
    ranges,
  };
}

export function ripgrepArgs(
  request: SearchRequest,
  maxPerFile: number,
): string[] {
  return [
    "--json",
    "--no-config",
    "--hidden",
    "--no-messages",
    "--max-filesize",
    String(MAX_SEARCH_FILE_BYTES),
    "--max-count",
    String(maxPerFile + 1),
    request.caseSensitive ? "--case-sensitive" : "--ignore-case",
    ...(request.regex ? [] : ["--fixed-strings"]),
    ...(request.wholeWord ? ["--word-regexp"] : []),
    ...(request.includeIgnored ? ["--no-ignore"] : []),
    ...ripgrepGlobArgs(request.include, request.exclude),
    "--glob",
    "!.git",
    "--regexp",
    request.query,
    "--",
    ".",
  ];
}

export function gitGrepArgs(
  request: SearchRequest,
  inRepository: boolean,
): string[] {
  return [
    "grep",
    "-z",
    "-n",
    "--column",
    "-I",
    "--no-color",
    ...(inRepository
      ? [
          "--untracked",
          ...(request.includeIgnored ? ["--no-exclude-standard"] : []),
        ]
      : [
          "--no-index",
          ...(request.includeIgnored ? [] : ["--exclude-standard"]),
        ]),
    ...(request.caseSensitive ? [] : ["-i"]),
    ...(request.wholeWord ? ["-w"] : []),
    request.regex ? "-P" : "-F",
    "-e",
    request.query,
    "--",
    ...gitPathspecs(request.include, request.exclude),
  ];
}

export function parseGitGrepLine(
  line: string,
  regex: RegExp | null,
  queryLength: number,
): RawMatch | null {
  const first = line.indexOf("\0");
  const second = first === -1 ? -1 : line.indexOf("\0", first + 1);
  const third = second === -1 ? -1 : line.indexOf("\0", second + 1);
  if (third === -1) return null;
  const file = line.slice(0, first);
  const lineNumber = Number(line.slice(first + 1, second));
  const column = Number(line.slice(second + 1, third));
  if (!Number.isInteger(lineNumber) || lineNumber < 1) return null;
  const text = trimEol(line.slice(third + 1));
  let ranges = regex === null ? [] : findRanges(text, regex);
  if (ranges.length === 0 && Number.isInteger(column) && column > 0) {
    const from = byteOffsetToIndex(text, column - 1);
    ranges = [[from, Math.min(text.length, from + Math.max(queryLength, 1))]];
  }
  return { path: file, line: lineNumber, text, ranges };
}

function firstLine(text: string): string {
  return text.trim().split("\n")[0]?.trim() ?? "";
}

async function isGitWorkTree(
  git: string,
  root: string,
  runLines: LineRunner,
  signal: AbortSignal,
): Promise<boolean> {
  let output = "";
  const result = await runLines(git, ["rev-parse", "--is-inside-work-tree"], {
    cwd: root,
    signal,
    timeoutMs: 5_000,
    onLine(line) {
      output += line;
      return true;
    },
  });
  return result.code === 0 && output.trim() === "true";
}

async function walkFiles(
  root: string,
  request: SearchRequest,
  signal: AbortSignal,
  visit: (file: string) => Promise<boolean>,
): Promise<boolean> {
  const filter = createPathFilter(request.include, request.exclude);
  const queue: string[] = [""];
  let seen = 0;
  while (queue.length > 0) {
    if (signal.aborted) return false;
    const directory = queue.shift() ?? "";
    let entries;
    try {
      entries = await fs.readdir(path.join(root, directory), {
        withFileTypes: true,
      });
    } catch {
      continue;
    }
    entries.sort((left, right) => (left.name < right.name ? -1 : 1));
    for (const entry of entries) {
      const relative =
        directory === "" ? entry.name : `${directory}/${entry.name}`;
      if (entry.isDirectory()) {
        if (entry.name === ".git") continue;
        if (!request.includeIgnored && SCAN_SKIPPED_DIRECTORIES.has(entry.name))
          continue;
        if (filter.excludesDirectory(relative)) continue;
        queue.push(relative);
      } else if (entry.isFile() && filter.includes(relative)) {
        seen += 1;
        if (seen > SCAN_MAX_FILES) return false;
        if (!(await visit(relative))) return false;
      }
    }
  }
  return true;
}

async function scanFiles(
  request: SearchRequest,
  regex: RegExp,
  collector: ResultCollector,
  signal: AbortSignal,
): Promise<boolean> {
  return walkFiles(request.root, request, signal, async (file) => {
    let content: Buffer;
    try {
      const fullPath = path.join(request.root, file);
      const stat = await fs.stat(fullPath);
      if (stat.size > SCAN_MAX_FILE_BYTES) return true;
      content = await fs.readFile(fullPath);
    } catch {
      return true;
    }
    if (content.subarray(0, 8_000).includes(0)) return true;
    const lines = content.toString("utf8").split("\n");
    for (const [index, raw] of lines.entries()) {
      const text = trimEol(raw);
      const ranges = findRanges(text, regex);
      if (ranges.length === 0) continue;
      if (!collector.add({ path: file, line: index + 1, text, ranges }))
        return false;
    }
    return !signal.aborted;
  });
}

export function pickEngine(hasTool: ToolCheck): {
  engine: SearchEngine;
  command: string | null;
} {
  if (hasTool("rg")) return { engine: "ripgrep", command: "rg" };
  if (hasTool("git")) return { engine: "git-grep", command: "git" };
  return { engine: "scan", command: null };
}

export async function searchWorkspace(
  request: SearchRequest,
  signal: AbortSignal,
  deps: SearchDependencies,
): Promise<SearchResult> {
  const started = deps.now();
  const matcher = compileMatcher(request);
  const collector = new ResultCollector({
    maxResults: request.maxResults ?? SEARCH_DEFAULT_MAX_RESULTS,
    maxPerFile: SEARCH_MAX_PER_FILE,
  });
  const { engine, command } = pickEngine(deps.hasTool);
  const done = (error: string | null, cut = false): SearchResult => {
    const finished = collector.finish(request.query, !request.regex);
    return {
      engine,
      ...finished,
      truncated: finished.truncated || cut,
      error,
      durationMs: Math.max(0, deps.now() - started),
    };
  };
  if (!matcher.ok && (engine === "scan" || engine === "git-grep")) {
    return done(matcher.error);
  }
  const regex = matcher.ok ? matcher.regex : null;
  if (engine === "scan" || command === null) {
    if (regex === null) return done("Invalid expression");
    const complete = await scanFiles(request, regex, collector, signal);
    return done(null, !complete);
  }
  const args =
    engine === "ripgrep"
      ? ripgrepArgs(request, SEARCH_MAX_PER_FILE)
      : gitGrepArgs(
          request,
          await isGitWorkTree(command, request.root, deps.runLines, signal),
        );
  const result = await deps.runLines(command, args, {
    cwd: request.root,
    signal,
    timeoutMs: SEARCH_TIMEOUT_MS,
    onLine(line) {
      const match =
        engine === "ripgrep"
          ? parseRipgrepLine(line)
          : parseGitGrepLine(line, regex, request.query.length);
      return match === null ? true : collector.add(match);
    },
  });
  if (result.stopped && !collector.full && !signal.aborted) {
    return done(
      "The search took too long and was stopped. Narrow it with a folder or file pattern.",
      true,
    );
  }
  const failed =
    !result.stopped &&
    result.code !== 0 &&
    result.code !== 1 &&
    collector.count === 0;
  return done(failed ? firstLine(result.stderr) || `${engine} failed` : null);
}
