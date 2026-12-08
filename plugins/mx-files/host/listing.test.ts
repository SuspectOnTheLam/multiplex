import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import {
  listDirectory,
  listWorkspaceFiles,
  parseIgnored,
  parseTaggedFiles,
  resolveInside,
} from "./listing.js";
import { captureOutput } from "./process.js";

describe("parseTaggedFiles", () => {
  it("lists every file once and marks modified, deleted and untracked ones", () => {
    const output = [
      "? notes.txt",
      "H a.ts",
      "C a.ts",
      "H gone.ts",
      "R gone.ts",
      "C gone.ts",
      "H same.ts",
      "",
    ].join("\0");
    expect(parseTaggedFiles(output, false)).toEqual({
      files: ["notes.txt", "a.ts", "gone.ts", "same.ts"],
      changes: {
        "notes.txt": "untracked",
        "a.ts": "modified",
        "gone.ts": "deleted",
      },
      truncated: false,
    });
  });

  it("caps the file count and drops a record cut off by the output limit", () => {
    expect(parseTaggedFiles("H a\0H b\0H c\0", false, 2)).toMatchObject({
      files: ["a", "b"],
      truncated: true,
    });
    expect(parseTaggedFiles("H a\0H b\0H par", true).files).toEqual(["a"]);
  });
});

describe("parseIgnored", () => {
  it("keeps folder entries with their trailing slash", () => {
    expect(parseIgnored("dist/\0.env\0", false)).toEqual({
      ignored: ["dist/", ".env"],
      truncated: false,
    });
  });
});

describe("resolveInside", () => {
  it("refuses paths that leave the workspace", () => {
    expect(resolveInside("/w", "../etc")).toBeNull();
    expect(resolveInside("/w", "a/../../b")).toBeNull();
    expect(resolveInside("/w", "")).toBe(path.resolve("/w"));
    expect(resolveInside("/w", "/src/")).toBe(path.resolve("/w/src"));
  });
});

describe("listing on disk", () => {
  let root = "";

  beforeAll(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), "mx-files-list-"));
    fs.mkdirSync(path.join(root, "src"));
    fs.mkdirSync(path.join(root, "node_modules", "dep"), { recursive: true });
    fs.writeFileSync(path.join(root, ".gitignore"), "node_modules/\n*.log\n");
    fs.writeFileSync(path.join(root, "src", "a.ts"), "a\n");
    fs.writeFileSync(path.join(root, "src", "b.ts"), "b\n");
    fs.writeFileSync(path.join(root, "debug.log"), "x\n");
    fs.writeFileSync(path.join(root, "node_modules", "dep", "index.js"), "x\n");
  });

  afterAll(() => {
    fs.rmSync(root, { recursive: true, force: true });
  });

  it("walks the folder when git is missing, leaving node_modules for later", async () => {
    const listing = await listWorkspaceFiles(
      root,
      true,
      new AbortController().signal,
      {
        resolveTool: () => null,
        capture: captureOutput,
      },
    );
    expect(listing.git).toBe(false);
    expect([...listing.files].sort()).toEqual([
      ".gitignore",
      "debug.log",
      "src/a.ts",
      "src/b.ts",
    ]);
    expect(listing.ignored).toEqual(["node_modules/"]);
  });

  it("lists a folder's entries, folders first", async () => {
    await expect(listDirectory(root, "")).resolves.toEqual({
      entries: [
        { name: "node_modules", directory: true },
        { name: "src", directory: true },
        { name: ".gitignore", directory: false },
        { name: "debug.log", directory: false },
      ],
      truncated: false,
    });
    await expect(listDirectory(root, "missing")).resolves.toEqual({
      entries: [],
      truncated: false,
    });
    await expect(listDirectory(root, "../")).rejects.toThrow(/outside/);
  });

  it("uses git for tracked, changed, untracked and ignored files", async () => {
    let git: string;
    try {
      git = execFileSync("sh", ["-c", "command -v git"]).toString().trim();
    } catch {
      return;
    }
    execFileSync("git", ["init", "-q"], { cwd: root });
    execFileSync("git", ["add", "src", ".gitignore"], { cwd: root });
    fs.writeFileSync(path.join(root, "src", "a.ts"), "changed\n");
    fs.writeFileSync(path.join(root, "new.ts"), "new\n");
    const deps = {
      resolveTool: (command: string) => (command === "git" ? git : null),
      capture: captureOutput,
    };
    const plain = await listWorkspaceFiles(
      root,
      false,
      new AbortController().signal,
      deps,
    );
    expect(plain.git).toBe(true);
    expect([...plain.files].sort()).toEqual([
      ".gitignore",
      "new.ts",
      "src/a.ts",
      "src/b.ts",
    ]);
    expect(plain.changes).toEqual({
      "new.ts": "untracked",
      "src/a.ts": "modified",
    });
    expect(plain.ignored).toEqual([]);
    const withIgnored = await listWorkspaceFiles(
      root,
      true,
      new AbortController().signal,
      deps,
    );
    expect([...withIgnored.ignored].sort()).toEqual([
      "debug.log",
      "node_modules/",
    ]);
  });
});
