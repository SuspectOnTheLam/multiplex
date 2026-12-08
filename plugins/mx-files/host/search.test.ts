import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import type { LineRunner } from "./process.js";
import { runLines } from "./process.js";
import {
  gitGrepArgs,
  parseGitGrepLine,
  parseRipgrepLine,
  pickEngine,
  ripgrepArgs,
  searchWorkspace,
  type SearchRequest,
} from "./search.js";

function request(overrides: Partial<SearchRequest> = {}): SearchRequest {
  return {
    root: "/w",
    query: "hello",
    caseSensitive: false,
    wholeWord: false,
    regex: false,
    include: [],
    exclude: [],
    includeIgnored: false,
    ...overrides,
  };
}

function fakeRunner(
  lines: string[],
  code = 0,
): LineRunner & { calls: string[][] } {
  const calls: string[][] = [];
  const runner: LineRunner = async (command, args, options) => {
    calls.push([command, ...args]);
    if (args[0] === "rev-parse") {
      options.onLine("true");
      return { code: 0, stderr: "", stopped: false };
    }
    for (const line of lines) {
      if (!options.onLine(line))
        return { code: null, stderr: "", stopped: true };
    }
    return {
      code,
      stderr: code === 2 ? "regex parse error: bad" : "",
      stopped: false,
    };
  };
  return Object.assign(runner, { calls });
}

function rgMatch(
  file: string,
  line: number,
  text: string,
  start: number,
  end: number,
) {
  return JSON.stringify({
    type: "match",
    data: {
      path: { text: file },
      lines: { text: `${text}\n` },
      line_number: line,
      submatches: [{ match: { text: text.slice(start, end) }, start, end }],
    },
  });
}

const deps = (runner: LineRunner, tools: readonly string[]) => ({
  hasTool: (command: string) => tools.includes(command),
  runLines: runner,
  now: () => 0,
});

describe("parseRipgrepLine", () => {
  it("reads a match with byte offsets converted to string indexes", () => {
    const line = JSON.stringify({
      type: "match",
      data: {
        path: { text: "./src/é.ts" },
        lines: { text: "é hello\r\n" },
        line_number: 4,
        submatches: [{ start: 3, end: 8 }],
      },
    });
    expect(parseRipgrepLine(line)).toEqual({
      path: "src/é.ts",
      line: 4,
      text: "é hello",
      ranges: [[2, 7]],
    });
  });

  it("turns Windows separators into forward slashes", () => {
    const line = JSON.stringify({
      type: "match",
      data: {
        path: { text: ".\\src\\app.ts" },
        lines: { text: "hello\r\n" },
        line_number: 1,
        submatches: [{ start: 0, end: 5 }],
      },
    });
    expect(parseRipgrepLine(line, "\\")?.path).toBe("src/app.ts");
    expect(parseRipgrepLine(line, "/")?.path).toBe(".\\src\\app.ts");
  });

  it("ignores begin, end and summary records", () => {
    expect(parseRipgrepLine('{"type":"begin","data":{}}')).toBeNull();
    expect(parseRipgrepLine("not json")).toBeNull();
  });
});

describe("parseGitGrepLine", () => {
  it("reads path, line, column and every highlight", () => {
    expect(
      parseGitGrepLine(
        "a b.txt\u00002\u00005\u0000foo hello hello",
        /hello/gi,
        5,
      ),
    ).toEqual({
      path: "a b.txt",
      line: 2,
      text: "foo hello hello",
      ranges: [
        [4, 9],
        [10, 15],
      ],
    });
  });

  it("falls back to git's column when the expression differs", () => {
    expect(
      parseGitGrepLine("a\u00001\u00003\u0000xxhello", null, 5)?.ranges,
    ).toEqual([[2, 7]]);
  });
});

describe("engine arguments", () => {
  it("asks ripgrep for JSON, hidden files without .git, and literal text", () => {
    const args = ripgrepArgs(
      request({ include: ["*.ts"], wholeWord: true }),
      200,
    );
    expect(args).toEqual(
      expect.arrayContaining([
        "--json",
        "--hidden",
        "--fixed-strings",
        "--word-regexp",
        "--ignore-case",
      ]),
    );
    expect(args.slice(-6)).toEqual([
      "--glob",
      "!.git",
      "--regexp",
      "hello",
      "--",
      ".",
    ]);
    expect(args).toContain("201");
  });

  it("searches untracked files with git grep and ignored ones only on request", () => {
    expect(gitGrepArgs(request(), true)).toEqual(
      expect.arrayContaining(["--untracked", "-F", "-i"]),
    );
    expect(gitGrepArgs(request({ includeIgnored: true }), true)).toContain(
      "--no-exclude-standard",
    );
    expect(
      gitGrepArgs(request({ regex: true, caseSensitive: true }), false),
    ).toEqual(
      expect.arrayContaining(["--no-index", "--exclude-standard", "-P"]),
    );
    expect(
      gitGrepArgs(request({ regex: true, caseSensitive: true }), false),
    ).not.toContain("-i");
  });

  it("prefers ripgrep, then git, then the built-in scan", () => {
    expect(
      pickEngine((command) => command === "rg" || command === "git"),
    ).toEqual({ engine: "ripgrep", command: "rg" });
    expect(pickEngine((command) => command === "git")).toEqual({
      engine: "git-grep",
      command: "git",
    });
    expect(pickEngine(() => false)).toEqual({ engine: "scan", command: null });
  });
});

describe("searchWorkspace with a fake engine", () => {
  it("groups ripgrep matches by file and stops the process at the cap", async () => {
    const runner = fakeRunner([
      rgMatch("./b.ts", 1, "hello", 0, 5),
      rgMatch("./a.ts", 3, "say hello", 4, 9),
      rgMatch("./a.ts", 1, "hello again", 0, 5),
      rgMatch("./c.ts", 1, "hello", 0, 5),
    ]);
    const result = await searchWorkspace(
      request({ maxResults: 3 }),
      new AbortController().signal,
      deps(runner, ["rg", "git"]),
    );
    expect(result.engine).toBe("ripgrep");
    expect(runner.calls[0]?.[0]).toBe("rg");
    expect(result.truncated).toBe(true);
    expect(result.matchCount).toBe(3);
    expect(
      result.files.map((file) => [file.path, file.matches.map((m) => m.line)]),
    ).toEqual([
      ["a.ts", [1, 3]],
      ["b.ts", [1]],
    ]);
    expect(result.error).toBeNull();
  });

  it("reports ripgrep's error when it finds nothing and fails", async () => {
    const result = await searchWorkspace(
      request({ regex: true, query: "(" }),
      new AbortController().signal,
      deps(fakeRunner([], 2), ["rg"]),
    );
    expect(result.error).toBe("regex parse error: bad");
  });

  it("reports an invalid expression before starting git grep", async () => {
    const runner = fakeRunner([]);
    const result = await searchWorkspace(
      request({ regex: true, query: "(" }),
      new AbortController().signal,
      deps(runner, ["git"]),
    );
    expect(result.error).not.toBeNull();
    expect(runner.calls).toEqual([]);
  });
});

describe("searchWorkspace on disk", () => {
  let root = "";

  beforeAll(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), "mx-files-search-"));
    fs.mkdirSync(path.join(root, "src"));
    fs.mkdirSync(path.join(root, "node_modules", "dep"), { recursive: true });
    fs.mkdirSync(path.join(root, "dist"));
    fs.writeFileSync(path.join(root, ".gitignore"), "dist/\nnode_modules/\n");
    fs.writeFileSync(
      path.join(root, "src", "app.ts"),
      "const greeting = 'Hello';\nexport { greeting };\n",
    );
    fs.writeFileSync(path.join(root, "src", "greeting.md"), "Hello there\n");
    fs.writeFileSync(path.join(root, "dist", "app.js"), "hello from dist\n");
    fs.writeFileSync(
      path.join(root, "node_modules", "dep", "index.js"),
      "hello dep\n",
    );
    fs.writeFileSync(path.join(root, "notes.txt"), "untracked hello\n");
    fs.writeFileSync(
      path.join(root, "binary.bin"),
      Buffer.from([0, 104, 101, 108, 108, 111]),
    );
  });

  afterAll(() => {
    fs.rmSync(root, { recursive: true, force: true });
  });

  function hasGit(): boolean {
    try {
      execFileSync("git", ["--version"], { stdio: "ignore" });
      return true;
    } catch {
      return false;
    }
  }

  it("scans files itself when no search tool is installed", async () => {
    const result = await searchWorkspace(
      request({ root, exclude: ["dist"] }),
      new AbortController().signal,
      { hasTool: () => false, runLines, now: () => 0 },
    );
    expect(result.engine).toBe("scan");
    expect(result.files.map((file) => file.path)).toEqual([
      "notes.txt",
      "src/app.ts",
      "src/greeting.md",
    ]);
  });

  it.skipIf(!hasGit())(
    "uses git grep with .gitignore, untracked files and globs",
    async () => {
      execFileSync("git", ["init", "-q"], { cwd: root });
      execFileSync("git", ["add", "src", ".gitignore"], { cwd: root });
      const searchDeps = {
        hasTool: (command: string) => command === "git",
        runLines,
        now: () => 0,
      };
      const plain = await searchWorkspace(
        request({ root }),
        new AbortController().signal,
        searchDeps,
      );
      expect(plain.engine).toBe("git-grep");
      expect(plain.error).toBeNull();
      expect(plain.files.map((file) => file.path).sort()).toEqual([
        "notes.txt",
        "src/app.ts",
        "src/greeting.md",
      ]);
      const greeting = plain.files.find((file) => file.path === "src/app.ts")
        ?.matches[0];
      expect(greeting).toMatchObject({ line: 1, column: 19 });

      const ignored = await searchWorkspace(
        request({ root, includeIgnored: true }),
        new AbortController().signal,
        searchDeps,
      );
      expect(ignored.files.map((file) => file.path)).toContain("dist/app.js");

      const globbed = await searchWorkspace(
        request({
          root,
          include: ["*.ts"],
          caseSensitive: true,
          query: "Hello",
        }),
        new AbortController().signal,
        searchDeps,
      );
      expect(globbed.files.map((file) => file.path)).toEqual(["src/app.ts"]);

      const excluded = await searchWorkspace(
        request({ root, exclude: ["src"] }),
        new AbortController().signal,
        searchDeps,
      );
      expect(excluded.files.map((file) => file.path)).toEqual(["notes.txt"]);

      const regex = await searchWorkspace(
        request({ root, regex: true, query: "h[e]llo\\s+t" }),
        new AbortController().signal,
        searchDeps,
      );
      expect(regex.files.map((file) => file.path)).toEqual(["src/greeting.md"]);
      expect(regex.files[0]?.matches[0]?.ranges).toEqual([[0, 7]]);
    },
  );
});
