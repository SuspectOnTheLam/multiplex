import { describe, expect, it } from "vitest";
import { mergeChangedFiles } from "./reads.js";

describe("mergeChangedFiles", () => {
  it("adds uncommitted changes to committed ones per path, sorted by path", () => {
    expect(
      mergeChangedFiles(
        [
          { path: "b.ts", status: "M", insertions: 3, deletions: 1 },
          { path: "a.ts", status: "A", insertions: 10, deletions: 0 },
        ],
        [
          { path: "b.ts", status: "M", insertions: 2, deletions: null },
          { path: "c.ts", status: "??", insertions: null, deletions: null },
        ],
      ),
    ).toEqual([
      { path: "a.ts", status: "A", insertions: 10, deletions: 0 },
      { path: "b.ts", status: "M", insertions: 5, deletions: 1 },
      { path: "c.ts", status: "??", insertions: null, deletions: null },
    ]);
  });
});
