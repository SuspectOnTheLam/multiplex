export type Range = [number, number];

export interface MatcherOptions {
  query: string;
  caseSensitive: boolean;
  wholeWord: boolean;
  regex: boolean;
}

export type CompiledMatcher =
  | { ok: true; regex: RegExp }
  | { ok: false; error: string };

const MAX_RANGES_PER_LINE = 64;

export function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\/]/g, "\\$&");
}

function wrapWord(source: string, unicode: boolean): string {
  const word = unicode ? "[\\p{L}\\p{N}_]" : "[A-Za-z0-9_]";
  return `(?<!${word})(?:${source})(?!${word})`;
}

export function compileMatcher(options: MatcherOptions): CompiledMatcher {
  const source = options.regex ? options.query : escapeRegExp(options.query);
  const flags = options.caseSensitive ? "g" : "gi";
  let firstError: unknown = null;
  for (const unicode of [true, false]) {
    const body = options.wholeWord ? wrapWord(source, unicode) : source;
    try {
      return {
        ok: true,
        regex: new RegExp(body, unicode ? `${flags}u` : flags),
      };
    } catch (error) {
      firstError ??= error;
    }
  }
  return {
    ok: false,
    error:
      firstError instanceof Error ? firstError.message : "Invalid expression",
  };
}

export function findRanges(line: string, regex: RegExp): Range[] {
  const ranges: Range[] = [];
  regex.lastIndex = 0;
  while (ranges.length < MAX_RANGES_PER_LINE) {
    const match = regex.exec(line);
    if (match === null) break;
    const start = match.index;
    const end = start + match[0].length;
    if (end === start) {
      regex.lastIndex = start + 1;
      if (start >= line.length) break;
      continue;
    }
    ranges.push([start, end]);
  }
  regex.lastIndex = 0;
  return ranges;
}

export function byteOffsetToIndex(text: string, byteOffset: number): number {
  if (byteOffset <= 0) return 0;
  let bytes = 0;
  for (let index = 0; index < text.length; index += 1) {
    if (bytes >= byteOffset) return index;
    const code = text.charCodeAt(index);
    if (code < 0x80) bytes += 1;
    else if (code < 0x800) bytes += 2;
    else if (code >= 0xd800 && code <= 0xdbff) {
      bytes += 4;
      index += 1;
    } else bytes += 3;
  }
  return text.length;
}

export function isAscii(text: string): boolean {
  for (let index = 0; index < text.length; index += 1) {
    if (text.charCodeAt(index) >= 0x80) return false;
  }
  return true;
}
