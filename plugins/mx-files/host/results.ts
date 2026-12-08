import type { SearchFile, SearchMatch } from "../contract.js";
import type { Range } from "./matcher.js";

export const PREVIEW_MAX_CHARS = 200;
const PREVIEW_LEAD_CHARS = 40;
const ELLIPSIS = "…";

export interface RawMatch {
  path: string;
  line: number;
  text: string;
  ranges: Range[];
}

export interface Preview {
  preview: string;
  ranges: Range[];
}

export function makePreview(
  text: string,
  ranges: readonly Range[],
  maxChars = PREVIEW_MAX_CHARS,
): Preview {
  const leading = text.length - text.trimStart().length;
  const firstStart = ranges[0]?.[0] ?? leading;
  let start = Math.min(leading, firstStart);
  let end = text.trimEnd().length;
  let prefix = "";
  let suffix = "";
  if (end - start > maxChars) {
    if (firstStart - start > PREVIEW_LEAD_CHARS) {
      start = Math.max(start, firstStart - PREVIEW_LEAD_CHARS);
      prefix = ELLIPSIS;
    }
    if (end - start > maxChars) {
      end = start + maxChars;
      suffix = ELLIPSIS;
    }
  }
  const shifted: Range[] = [];
  for (const [from, to] of ranges) {
    const clippedFrom = Math.max(from, start);
    const clippedTo = Math.min(to, end);
    if (clippedTo <= clippedFrom) continue;
    shifted.push([
      clippedFrom - start + prefix.length,
      clippedTo - start + prefix.length,
    ]);
  }
  return {
    preview: `${prefix}${text.slice(start, end)}${suffix}`,
    ranges: shifted,
  };
}

export interface CollectorLimits {
  maxResults: number;
  maxPerFile: number;
}

interface FileBucket {
  path: string;
  matches: SearchMatch[];
  total: number;
}

export class ResultCollector {
  private readonly files = new Map<string, FileBucket>();
  private stored = 0;
  private overflow = false;

  constructor(private readonly limits: CollectorLimits) {}

  get full(): boolean {
    return this.overflow;
  }

  get count(): number {
    return this.stored;
  }

  add(match: RawMatch): boolean {
    if (this.overflow) return false;
    let bucket = this.files.get(match.path);
    if (bucket === undefined) {
      if (this.stored >= this.limits.maxResults) {
        this.overflow = true;
        return false;
      }
      bucket = { path: match.path, matches: [], total: 0 };
      this.files.set(match.path, bucket);
    }
    bucket.total += 1;
    if (bucket.matches.length >= this.limits.maxPerFile) return true;
    if (this.stored >= this.limits.maxResults) {
      this.overflow = true;
      return false;
    }
    const preview = makePreview(match.text, match.ranges);
    bucket.matches.push({
      line: match.line,
      column: (match.ranges[0]?.[0] ?? 0) + 1,
      preview: preview.preview,
      ranges: preview.ranges,
    });
    this.stored += 1;
    return true;
  }

  finish(
    query: string,
    literal: boolean,
  ): {
    files: SearchFile[];
    matchCount: number;
    truncated: boolean;
  } {
    const files = rankFiles([...this.files.values()], query, literal).map(
      (bucket) => ({
        path: bucket.path,
        matches: [...bucket.matches].sort(
          (left, right) => left.line - right.line || left.column - right.column,
        ),
        total: bucket.total,
      }),
    );
    const clipped = files.some((file) => file.total > file.matches.length);
    return {
      files,
      matchCount: this.stored,
      truncated: this.overflow || clipped,
    };
  }
}

const LOW_SIGNAL_DIRECTORIES = new Set([
  "dist",
  "build",
  "out",
  "vendor",
  "node_modules",
  "coverage",
  ".next",
  ".turbo",
  "generated",
  "__generated__",
  "target",
]);

const LOW_SIGNAL_FILES = new Set([
  "pnpm-lock.yaml",
  "package-lock.json",
  "yarn.lock",
  "bun.lockb",
  "cargo.lock",
  "composer.lock",
  "gemfile.lock",
  "poetry.lock",
]);

export function isLowSignalPath(path: string): boolean {
  const parts = path.toLowerCase().split("/");
  const name = parts.at(-1) ?? "";
  if (LOW_SIGNAL_FILES.has(name)) return true;
  if (/\.min\.[a-z]+$/.test(name) || name.endsWith(".map")) return true;
  return parts.slice(0, -1).some((part) => LOW_SIGNAL_DIRECTORIES.has(part));
}

function baseName(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash === -1 ? path : path.slice(slash + 1);
}

function depth(path: string): number {
  let count = 0;
  for (let index = 0; index < path.length; index += 1) {
    if (path.charCodeAt(index) === 47) count += 1;
  }
  return count;
}

export function rankFiles<T extends { path: string }>(
  files: readonly T[],
  query: string,
  literal: boolean,
): T[] {
  const needle = query.toLowerCase();
  const keyed = files.map((file) => ({
    file,
    lowSignal: isLowSignalPath(file.path) ? 1 : 0,
    nameHit:
      literal &&
      needle.length > 0 &&
      baseName(file.path).toLowerCase().includes(needle)
        ? 0
        : 1,
    depth: depth(file.path),
  }));
  keyed.sort(
    (left, right) =>
      left.lowSignal - right.lowSignal ||
      left.nameHit - right.nameHit ||
      left.depth - right.depth ||
      (left.file.path < right.file.path
        ? -1
        : left.file.path > right.file.path
          ? 1
          : 0),
  );
  return keyed.map((entry) => entry.file);
}
