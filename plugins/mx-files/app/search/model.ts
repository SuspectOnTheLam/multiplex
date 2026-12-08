import { SEARCH_MAX_GLOBS, type SearchResult } from "../../contract.js";

export interface Segment {
  text: string;
  match: boolean;
}

export function highlightSegments(
  preview: string,
  ranges: readonly (readonly [number, number])[],
): Segment[] {
  const segments: Segment[] = [];
  let cursor = 0;
  const sorted = [...ranges].sort((left, right) => left[0] - right[0]);
  for (const [rawStart, rawEnd] of sorted) {
    const start = Math.max(cursor, Math.min(rawStart, preview.length));
    const end = Math.min(rawEnd, preview.length);
    if (end <= start) continue;
    if (start > cursor)
      segments.push({ text: preview.slice(cursor, start), match: false });
    segments.push({ text: preview.slice(start, end), match: true });
    cursor = end;
  }
  if (cursor < preview.length)
    segments.push({ text: preview.slice(cursor), match: false });
  return segments;
}

export function parseGlobList(text: string): string[] {
  return text
    .split(/[,\n]/)
    .map((part) => part.trim())
    .filter((part) => part.length > 0)
    .slice(0, SEARCH_MAX_GLOBS);
}

function plural(count: number, one: string, many: string): string {
  return `${count.toLocaleString()} ${count === 1 ? one : many}`;
}

export function resultSummary(result: SearchResult): string {
  if (result.files.length === 0) return "No results";
  const results = plural(result.matchCount, "result", "results");
  const files = plural(result.files.length, "file", "files");
  return result.truncated
    ? `${results} in ${files}, more not shown`
    : `${results} in ${files}`;
}

export const ENGINE_LABELS: Record<SearchResult["engine"], string> = {
  ripgrep: "ripgrep",
  "git-grep": "git grep",
  scan: "built-in scan",
};

export interface SearchFormState {
  query: string;
  caseSensitive: boolean;
  wholeWord: boolean;
  regex: boolean;
  include: string;
  exclude: string;
  includeIgnored: boolean;
  showFilters: boolean;
}

export const EMPTY_FORM: SearchFormState = {
  query: "",
  caseSensitive: false,
  wholeWord: false,
  regex: false,
  include: "",
  exclude: "",
  includeIgnored: false,
  showFilters: false,
};

const formsByEnvironment = new Map<string, SearchFormState>();

export function rememberedForm(environmentId: string): SearchFormState {
  return formsByEnvironment.get(environmentId) ?? EMPTY_FORM;
}

export function rememberForm(
  environmentId: string,
  form: SearchFormState,
): void {
  formsByEnvironment.set(environmentId, form);
}

export function resetFormsForTest(): void {
  formsByEnvironment.clear();
}

export function searchKey(
  environmentId: string,
  form: SearchFormState,
): string | null {
  if (form.query.trim().length === 0) return null;
  return JSON.stringify([
    environmentId,
    form.query,
    form.caseSensitive,
    form.wholeWord,
    form.regex,
    parseGlobList(form.include),
    parseGlobList(form.exclude),
    form.includeIgnored,
  ]);
}
