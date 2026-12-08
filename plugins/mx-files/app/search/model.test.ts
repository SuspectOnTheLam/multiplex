import { describe, expect, it } from "vitest";
import type { SearchResult } from "../../contract.js";
import {
  EMPTY_FORM,
  highlightSegments,
  parseGlobList,
  resultSummary,
  searchKey,
} from "./model.js";
import { searchState } from "./SearchPanel.js";

function result(overrides: Partial<SearchResult> = {}): SearchResult {
  return {
    engine: "ripgrep",
    files: [{ path: "a.ts", matches: [], total: 1 }],
    matchCount: 1,
    truncated: false,
    error: null,
    durationMs: 3,
    ...overrides,
  };
}

describe("highlightSegments", () => {
  it("splits a preview into plain and matched parts", () => {
    expect(
      highlightSegments("foo hello bar hello", [
        [4, 9],
        [14, 19],
      ]),
    ).toEqual([
      { text: "foo ", match: false },
      { text: "hello", match: true },
      { text: " bar ", match: false },
      { text: "hello", match: true },
    ]);
  });

  it("ignores overlapping and out-of-range ranges", () => {
    expect(
      highlightSegments("abc", [
        [0, 2],
        [1, 3],
        [5, 9],
      ]),
    ).toEqual([
      { text: "ab", match: true },
      { text: "c", match: true },
    ]);
  });
});

describe("parseGlobList", () => {
  it("splits on commas and new lines and drops blanks", () => {
    expect(parseGlobList(" src/**, *.ts ,,\n dist ")).toEqual([
      "src/**",
      "*.ts",
      "dist",
    ]);
  });
});

describe("resultSummary", () => {
  it("counts results and files", () => {
    expect(resultSummary(result())).toBe("1 result in 1 file");
    expect(
      resultSummary(
        result({
          matchCount: 2_000,
          truncated: true,
          files: [
            { path: "a", matches: [], total: 1 },
            { path: "b", matches: [], total: 1 },
          ],
        }),
      ),
    ).toBe("2,000 results in 2 files, more not shown");
    expect(resultSummary(result({ files: [], matchCount: 0 }))).toBe(
      "No results",
    );
  });
});

describe("searchKey", () => {
  it("is null for a blank query and changes with every option", () => {
    expect(searchKey("env", EMPTY_FORM)).toBeNull();
    const base = searchKey("env", { ...EMPTY_FORM, query: "x" });
    expect(
      searchKey("env", { ...EMPTY_FORM, query: "x", regex: true }),
    ).not.toBe(base);
    expect(
      searchKey("env", { ...EMPTY_FORM, query: "x", include: "*.ts" }),
    ).not.toBe(base);
    expect(
      searchKey("env", { ...EMPTY_FORM, query: "x", showFilters: true }),
    ).toBe(base);
  });
});

describe("searchState", () => {
  it("keeps the previous results on screen while a new search runs", () => {
    const previous = result();
    expect(searchState(null, null)).toEqual({ status: "idle" });
    expect(
      searchState("k2", { key: "k1", result: previous, error: null }),
    ).toEqual({
      status: "searching",
      previous,
    });
    expect(
      searchState("k1", { key: "k1", result: previous, error: null }),
    ).toEqual({
      status: "done",
      result: previous,
    });
    expect(
      searchState("k1", { key: "k1", result: previous, error: "boom" }),
    ).toEqual({
      status: "failed",
      message: "boom",
    });
  });
});
