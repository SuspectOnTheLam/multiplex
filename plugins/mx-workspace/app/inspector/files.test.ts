import { describe, expect, it } from "vitest";
import { fileChangeKind, splitPath } from "./files.js";

describe("splitPath", () => {
  it("splits the directory prefix from the file name", () => {
    expect(splitPath("apps/web/src/index.ts")).toEqual({
      directory: "apps/web/src/",
      name: "index.ts",
    });
    expect(splitPath("README.md")).toEqual({
      directory: "",
      name: "README.md",
    });
  });
});

describe("fileChangeKind", () => {
  it("maps git status letters to change kinds", () => {
    expect(fileChangeKind("A")).toBe("added");
    expect(fileChangeKind("??")).toBe("added");
    expect(fileChangeKind("D")).toBe("deleted");
    expect(fileChangeKind("R")).toBe("renamed");
    expect(fileChangeKind("M")).toBe("modified");
    expect(fileChangeKind("U")).toBe("modified");
  });
});
