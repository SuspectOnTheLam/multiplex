import { describe, expect, it } from "vitest";
import {
  buildTree,
  filterFiles,
  flattenTree,
  nodesFromEntries,
  parentPaths,
  type TreeNode,
  type TreeRow,
} from "./model.js";

const listing = {
  git: true,
  files: [
    "src/b.ts",
    "README.md",
    "src/a.ts",
    "src/lib/util10.ts",
    "src/lib/util2.ts",
    "notes.txt",
  ],
  changes: {
    "src/a.ts": "modified",
    "notes.txt": "untracked",
    "src/lib/util2.ts": "deleted",
  } as const,
  ignored: ["dist/", ".env"],
  truncated: false,
};

function names(nodes: readonly TreeNode[]): string[] {
  return nodes.map((node) => node.name);
}

function describeRows(rows: readonly TreeRow[]): string[] {
  return rows.map((row) =>
    row.kind === "node"
      ? `${"  ".repeat(row.depth)}${row.node.name}${row.node.directory ? "/" : ""}`
      : row.kind === "more"
        ? `${"  ".repeat(row.depth)}+${row.hidden}`
        : `${"  ".repeat(row.depth)}…`,
  );
}

describe("buildTree", () => {
  it("nests files under folders, folders first, in natural order", () => {
    const root = buildTree(listing);
    expect(names(root.children)).toEqual([
      "dist",
      "src",
      ".env",
      "notes.txt",
      "README.md",
    ]);
    const src = root.children.find((node) => node.name === "src");
    expect(names(src?.children ?? [])).toEqual(["lib", "a.ts", "b.ts"]);
    const lib = src?.children.find((node) => node.name === "lib");
    expect(names(lib?.children ?? [])).toEqual(["util2.ts", "util10.ts"]);
  });

  it("marks changes and counts them on every parent folder", () => {
    const root = buildTree(listing);
    expect(root.changedBelow).toBe(3);
    const src = root.children.find((node) => node.name === "src");
    expect(src?.changedBelow).toBe(2);
    expect(src?.children.find((node) => node.name === "a.ts")?.change).toBe(
      "modified",
    );
    expect(
      src?.children.find((node) => node.name === "lib")?.changedBelow,
    ).toBe(1);
  });

  it("adds ignored folders as lazy nodes and ignored files as plain ones", () => {
    const root = buildTree(listing);
    const dist = root.children.find((node) => node.name === "dist");
    expect(dist).toMatchObject({ directory: true, ignored: true, lazy: true });
    expect(root.children.find((node) => node.name === ".env")).toMatchObject({
      directory: false,
      ignored: true,
    });
  });

  it("builds a 50,000-file tree quickly", () => {
    const files: string[] = [];
    for (let index = 0; index < 50_000; index += 1) {
      files.push(`pkg${index % 50}/src/dir${index % 400}/file${index}.ts`);
    }
    const started = performance.now();
    const root = buildTree({
      git: true,
      files,
      changes: {},
      ignored: [],
      truncated: false,
    });
    expect(root.children).toHaveLength(50);
    expect(performance.now() - started).toBeLessThan(5_000);
  });
});

describe("flattenTree", () => {
  it("shows only expanded folders' children", () => {
    const root = buildTree(listing);
    const rows = flattenTree(root, {
      expanded: new Set(["src"]),
      loaded: new Map(),
      shown: new Map(),
    });
    expect(describeRows(rows)).toEqual([
      "dist/",
      "src/",
      "  lib/",
      "  a.ts",
      "  b.ts",
      ".env",
      "notes.txt",
      "README.md",
    ]);
  });

  it("asks to load a lazy folder, then shows what was loaded", () => {
    const root = buildTree(listing);
    const options = {
      expanded: new Set(["dist"]),
      shown: new Map<string, number>(),
    };
    expect(
      describeRows(flattenTree(root, { ...options, loaded: new Map() })).slice(
        0,
        2,
      ),
    ).toEqual(["dist/", "  …"]);
    const loaded = new Map([
      [
        "dist",
        nodesFromEntries("dist", [
          { name: "app.js", directory: false },
          { name: "assets", directory: true },
        ]),
      ],
    ]);
    expect(
      describeRows(flattenTree(root, { ...options, loaded })).slice(0, 3),
    ).toEqual(["dist/", "  assets/", "  app.js"]);
  });

  it("caps a large folder and reports how many rows are hidden", () => {
    const files = Array.from({ length: 12 }, (_, index) => `f${index}.ts`);
    const root = buildTree({
      git: false,
      files,
      changes: {},
      ignored: [],
      truncated: false,
    });
    const rows = flattenTree(root, {
      expanded: new Set(),
      loaded: new Map(),
      shown: new Map(),
      rowLimit: 5,
    });
    expect(rows).toHaveLength(6);
    expect(rows.at(-1)).toEqual({
      kind: "more",
      parentPath: "",
      hidden: 7,
      depth: 0,
    });
    const more = flattenTree(root, {
      expanded: new Set(),
      loaded: new Map(),
      shown: new Map([["", 10]]),
      rowLimit: 5,
    });
    expect(more.at(-1)).toMatchObject({ kind: "more", hidden: 2 });
  });
});

describe("filterFiles", () => {
  it("ranks file-name matches before folder matches, shorter paths first", () => {
    const files = [
      "src/search/model.ts",
      "lib/research.ts",
      "search.ts",
      "docs/a.md",
    ];
    expect(filterFiles(files, "search", 10)).toEqual({
      paths: ["search.ts", "lib/research.ts", "src/search/model.ts"],
      total: 3,
    });
  });

  it("limits the list but reports the full count", () => {
    expect(filterFiles(["a1", "a2", "a3"], "A", 2)).toEqual({
      paths: ["a1", "a2"],
      total: 3,
    });
    expect(filterFiles(["a1"], "  ", 2)).toEqual({ paths: [], total: 0 });
  });
});

describe("parentPaths", () => {
  it("lists every folder above a path", () => {
    expect(parentPaths("a/b/c.ts")).toEqual(["a", "a/b"]);
    expect(parentPaths("c.ts")).toEqual([]);
  });
});
