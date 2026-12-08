import { describe, expect, it } from "vitest";
import {
  compileGlob,
  createPathFilter,
  gitPathspecs,
  ripgrepGlobArgs,
} from "./glob.js";

describe("compileGlob", () => {
  it("matches a slash-free pattern against the file name at any depth", () => {
    const glob = compileGlob("*.ts");
    expect(glob.test("a.ts")).toBe(true);
    expect(glob.test("src/deep/a.ts")).toBe(true);
    expect(glob.test("a.tsx")).toBe(false);
  });

  it("anchors a pattern with a slash at the workspace root", () => {
    const glob = compileGlob("src/*.ts");
    expect(glob.test("src/a.ts")).toBe(true);
    expect(glob.test("lib/src/a.ts")).toBe(false);
    expect(glob.test("src/x/a.ts")).toBe(false);
  });

  it("supports globstar, braces, classes and folders", () => {
    expect(compileGlob("src/**/*.{ts,tsx}").test("src/a/b/c.tsx")).toBe(true);
    expect(compileGlob("src/**/*.{ts,tsx}").test("src/c.ts")).toBe(true);
    expect(compileGlob("file[0-9].md").test("docs/file7.md")).toBe(true);
    expect(compileGlob("docs/").test("docs/a/b.md")).toBe(true);
  });
});

describe("createPathFilter", () => {
  it("keeps only included files and drops excluded files and folders", () => {
    const filter = createPathFilter(["*.ts"], ["generated", "*.test.ts"]);
    expect(filter.includes("src/a.ts")).toBe(true);
    expect(filter.includes("src/a.test.ts")).toBe(false);
    expect(filter.includes("src/generated/b.ts")).toBe(false);
    expect(filter.includes("src/a.md")).toBe(false);
    expect(filter.excludesDirectory("src/generated")).toBe(true);
  });

  it("accepts everything without patterns", () => {
    expect(createPathFilter([], []).includes("any/file")).toBe(true);
  });
});

describe("engine arguments", () => {
  it("builds git pathspecs that match like ripgrep globs", () => {
    expect(gitPathspecs([], [])).toEqual(["."]);
    expect(gitPathspecs(["*.ts", "src/**"], ["dist"])).toEqual([
      ":(glob)**/*.ts",
      ":(glob)src/**",
      ":(exclude,glob)**/dist",
      ":(exclude,glob)**/dist/**",
    ]);
  });

  it("passes globs to ripgrep with negated excludes", () => {
    expect(ripgrepGlobArgs(["*.ts"], ["dist/"])).toEqual([
      "--glob",
      "**/*.ts",
      "--glob",
      "!**/dist/**",
    ]);
  });
});
