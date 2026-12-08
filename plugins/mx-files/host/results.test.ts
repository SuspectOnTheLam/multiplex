import { describe, expect, it } from "vitest";
import {
  isLowSignalPath,
  makePreview,
  PREVIEW_MAX_CHARS,
  rankFiles,
  ResultCollector,
} from "./results.js";

describe("rankFiles", () => {
  const paths = (files: { path: string }[]) => files.map((file) => file.path);

  it("puts files named like the query first, then shallow paths, then the rest by path", () => {
    const ranked = rankFiles(
      [
        { path: "src/deep/nested/util.ts" },
        { path: "src/b.ts" },
        { path: "src/a.ts" },
        { path: "docs/search-guide.md" },
        { path: "README.md" },
      ],
      "search",
      true,
    );
    expect(paths(ranked)).toEqual([
      "docs/search-guide.md",
      "README.md",
      "src/a.ts",
      "src/b.ts",
      "src/deep/nested/util.ts",
    ]);
  });

  it("sinks lockfiles, minified files and build output below source files", () => {
    const ranked = rankFiles(
      [
        { path: "pnpm-lock.yaml" },
        { path: "dist/index.js" },
        { path: "app.min.js" },
        { path: "src/deep/index.ts" },
      ],
      "index",
      true,
    );
    expect(paths(ranked)).toEqual([
      "src/deep/index.ts",
      "dist/index.js",
      "app.min.js",
      "pnpm-lock.yaml",
    ]);
  });

  it("ignores the name bonus for regular expressions", () => {
    const ranked = rankFiles(
      [{ path: "a/b.ts" }, { path: "z.ts" }],
      "b",
      false,
    );
    expect(paths(ranked)).toEqual(["z.ts", "a/b.ts"]);
  });

  it("recognises low-signal paths", () => {
    expect(isLowSignalPath("node_modules/x/index.js")).toBe(true);
    expect(isLowSignalPath("packages/app/build/main.js")).toBe(true);
    expect(isLowSignalPath("src/index.js.map")).toBe(true);
    expect(isLowSignalPath("src/build.ts")).toBe(false);
  });
});

describe("ResultCollector", () => {
  const match = (path: string, line: number) => ({
    path,
    line,
    text: `value ${line}`,
    ranges: [[0, 5]] as [number, number][],
  });

  it("stops at the result cap and reports the search as truncated", () => {
    const collector = new ResultCollector({ maxResults: 3, maxPerFile: 10 });
    expect(collector.add(match("a.ts", 1))).toBe(true);
    expect(collector.add(match("a.ts", 2))).toBe(true);
    expect(collector.add(match("b.ts", 1))).toBe(true);
    expect(collector.add(match("b.ts", 2))).toBe(false);
    expect(collector.full).toBe(true);
    const result = collector.finish("value", true);
    expect(result.matchCount).toBe(3);
    expect(result.truncated).toBe(true);
  });

  it("is not truncated when every match fits", () => {
    const collector = new ResultCollector({ maxResults: 3, maxPerFile: 10 });
    collector.add(match("a.ts", 1));
    collector.add(match("a.ts", 2));
    collector.add(match("a.ts", 3));
    const result = collector.finish("value", true);
    expect(result.truncated).toBe(false);
    expect(result.files[0]?.total).toBe(3);
  });

  it("keeps at most maxPerFile matches of one file but counts the rest", () => {
    const collector = new ResultCollector({ maxResults: 100, maxPerFile: 2 });
    for (let line = 1; line <= 5; line += 1)
      collector.add(match("big.ts", line));
    collector.add(match("small.ts", 1));
    const result = collector.finish("value", true);
    const big = result.files.find((file) => file.path === "big.ts");
    expect(big?.matches.map((entry) => entry.line)).toEqual([1, 2]);
    expect(big?.total).toBe(5);
    expect(result.matchCount).toBe(3);
    expect(result.truncated).toBe(true);
  });

  it("sorts matches by line and reports 1-based columns", () => {
    const collector = new ResultCollector({ maxResults: 10, maxPerFile: 10 });
    collector.add({ path: "a.ts", line: 9, text: "  hit", ranges: [[2, 5]] });
    collector.add({ path: "a.ts", line: 3, text: "hit", ranges: [[0, 3]] });
    const [file] = collector.finish("hit", true).files;
    expect(file?.matches.map((entry) => [entry.line, entry.column])).toEqual([
      [3, 1],
      [9, 3],
    ]);
  });
});

describe("makePreview", () => {
  it("drops leading indentation and shifts the ranges", () => {
    expect(makePreview("    const hit = 1;  ", [[10, 13]])).toEqual({
      preview: "const hit = 1;",
      ranges: [[6, 9]],
    });
  });

  it("cuts long lines around the first match with ellipses", () => {
    const line = `${"a".repeat(500)}NEEDLE${"b".repeat(500)}`;
    const preview = makePreview(line, [[500, 506]]);
    expect(preview.preview.startsWith("…")).toBe(true);
    expect(preview.preview.endsWith("…")).toBe(true);
    expect(preview.preview.length).toBe(PREVIEW_MAX_CHARS + 2);
    const [range] = preview.ranges;
    expect(range).toBeDefined();
    if (range !== undefined) {
      expect(preview.preview.slice(range[0], range[1])).toBe("NEEDLE");
    }
  });

  it("drops ranges that fall outside the preview", () => {
    const line = `x${"a".repeat(400)}`;
    expect(
      makePreview(line, [
        [0, 1],
        [390, 401],
      ]).ranges,
    ).toEqual([[0, 1]]);
  });
});
