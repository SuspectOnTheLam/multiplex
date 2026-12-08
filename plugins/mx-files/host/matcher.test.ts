import { describe, expect, it } from "vitest";
import {
  byteOffsetToIndex,
  compileMatcher,
  escapeRegExp,
  findRanges,
} from "./matcher.js";

function ranges(
  line: string,
  query: string,
  options: Partial<{
    caseSensitive: boolean;
    wholeWord: boolean;
    regex: boolean;
  }> = {},
) {
  const matcher = compileMatcher({
    query,
    caseSensitive: false,
    wholeWord: false,
    regex: false,
    ...options,
  });
  if (!matcher.ok) throw new Error(matcher.error);
  return findRanges(line, matcher.regex);
}

describe("compileMatcher", () => {
  it("matches literally and ignores case by default", () => {
    expect(ranges("a.b A.B axb", "a.b")).toEqual([
      [0, 3],
      [4, 7],
    ]);
  });

  it("honours match case", () => {
    expect(ranges("Foo foo", "foo", { caseSensitive: true })).toEqual([[4, 7]]);
  });

  it("matches whole words only", () => {
    expect(ranges("cat concat cat_x cat", "cat", { wholeWord: true })).toEqual([
      [0, 3],
      [17, 20],
    ]);
  });

  it("treats the query as a regular expression when asked", () => {
    expect(ranges("v1 v22 v", "v\\d+", { regex: true })).toEqual([
      [0, 2],
      [3, 6],
    ]);
  });

  it("reports an invalid regular expression", () => {
    const matcher = compileMatcher({
      query: "(",
      caseSensitive: false,
      wholeWord: false,
      regex: true,
    });
    expect(matcher.ok).toBe(false);
  });

  it("skips empty matches without looping", () => {
    expect(ranges("abc", "x*", { regex: true })).toEqual([]);
  });

  it("escapes every regular expression character", () => {
    expect(
      new RegExp(escapeRegExp("a+b(c)[d]{e}|^$.*?/\\")).test(
        "a+b(c)[d]{e}|^$.*?/\\",
      ),
    ).toBe(true);
  });
});

describe("byteOffsetToIndex", () => {
  it("maps UTF-8 byte offsets to string indexes", () => {
    const text = "héllo 😀 x";
    expect(byteOffsetToIndex(text, 0)).toBe(0);
    expect(byteOffsetToIndex(text, 3)).toBe(2);
    expect(byteOffsetToIndex(text, Buffer.byteLength("héllo 😀 "))).toBe(9);
    expect(byteOffsetToIndex(text, 999)).toBe(text.length);
  });
});
