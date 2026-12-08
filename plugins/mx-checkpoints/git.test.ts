import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { createGit } from "./git.js";
import { runGit } from "./host.js";

const git = createGit(runGit);
let scratch = "";
let tempDir = "";

function sh(cwd: string, ...args: string[]): string {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Test",
      GIT_AUTHOR_EMAIL: "test@example.invalid",
      GIT_COMMITTER_NAME: "Test",
      GIT_COMMITTER_EMAIL: "test@example.invalid",
    },
  });
}

function write(root: string, file: string, text: string): void {
  mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
  writeFileSync(path.join(root, file), text);
}

function read(root: string, file: string): string {
  return readFileSync(path.join(root, file), "utf8").replace(/\r\n/gu, "\n");
}

function makeRepo(name: string): string {
  const root = path.join(scratch, name);
  mkdirSync(root, { recursive: true });
  sh(root, "init", "-q", "-b", "main");
  write(root, "README.md", "hello\n");
  write(root, "src/app.ts", "export const a = 1;\n");
  write(root, ".gitignore", "ignored/\n");
  sh(root, "add", "-A");
  sh(root, "commit", "-q", "-m", "init");
  return realpathSync(root);
}

beforeEach(() => {
  scratch = mkdtempSync(path.join(tmpdir(), "mx-checkpoints-git-"));
  tempDir = path.join(scratch, ".tmp");
  mkdirSync(tempDir);
});

afterEach(() => {
  rmSync(scratch, { recursive: true, force: true });
});

describe("snapshot", () => {
  it("records tracked, staged and untracked files without touching HEAD, the index or the branch", async () => {
    const root = makeRepo("repo");
    write(root, "README.md", "hello world\n");
    write(root, "src/new.ts", "export const b = 2;\n");
    write(root, "ignored/cache.txt", "skip me\n");
    write(root, "staged.txt", "staged\n");
    sh(root, "add", "staged.txt");
    const headBefore = sh(root, "rev-parse", "HEAD").trim();
    const statusBefore = sh(root, "status", "--porcelain");

    const snap = await git.snapshot({
      root,
      ref: "refs/multiplex/checkpoints/t1/1/end",
      message: "turn 1",
      tempDir,
    });

    expect(snap.head).toBe(headBefore);
    expect(sh(root, "rev-parse", "HEAD").trim()).toBe(headBefore);
    expect(sh(root, "branch", "--show-current").trim()).toBe("main");
    expect(sh(root, "status", "--porcelain")).toBe(statusBefore);
    expect(
      sh(root, "rev-parse", "refs/multiplex/checkpoints/t1/1/end").trim(),
    ).toBe(snap.commit);
    const files = sh(root, "ls-tree", "-r", "--name-only", snap.commit)
      .trim()
      .split("\n");
    expect(files).toEqual(
      expect.arrayContaining(["README.md", "src/new.ts", "staged.txt"]),
    );
    expect(files).not.toContain("ignored/cache.txt");
    expect(sh(root, "show", `${snap.commit}:README.md`)).toBe("hello world\n");
    expect(
      sh(root, "log", "--oneline", "main").trim().split("\n"),
    ).toHaveLength(1);
  });

  it("records a same-size edit that only the index timestamp can reveal", async () => {
    const root = makeRepo("racy");
    sh(root, "config", "core.trustctime", "false");
    const file = path.join(root, "src/app.ts");
    const stamp = new Date(1_700_000_000_000);
    utimesSync(file, stamp, stamp);
    sh(root, "update-index", "-q", "--refresh");
    writeFileSync(file, "export const a = 2;\n");
    utimesSync(file, stamp, stamp);
    utimesSync(path.join(root, ".git", "index"), stamp, stamp);

    const snap = await git.snapshot({ root, ref: null, message: "m", tempDir });

    expect(sh(root, "show", `${snap.commit}:src/app.ts`)).toBe(
      "export const a = 2;\n",
    );
  });

  it("works in a repository without commits", async () => {
    const root = path.join(scratch, "empty");
    mkdirSync(root);
    sh(root, "init", "-q");
    write(root, "a.txt", "a\n");
    const snap = await git.snapshot({ root, ref: null, message: "m", tempDir });
    expect(snap.head).toBeNull();
    const changes = await git.changes({
      root,
      from: null,
      to: snap.commit,
      tempDir,
    });
    expect(changes).toEqual([
      { path: "a.txt", status: "added", additions: 1, deletions: 0 },
    ]);
  });
});

describe("changes and patches", () => {
  it("lists what a turn changed between two snapshots", async () => {
    const root = makeRepo("repo");
    const start = await git.snapshot({
      root,
      ref: null,
      message: "s",
      tempDir,
    });
    write(root, "README.md", "hello\nmore\n");
    write(root, "docs/guide.md", "guide\n");
    rmSync(path.join(root, "src/app.ts"));
    const end = await git.snapshot({ root, ref: null, message: "e", tempDir });

    const files = await git.changes({
      root,
      from: start.commit,
      to: end.commit,
      tempDir,
    });
    expect(files).toEqual([
      { path: "README.md", status: "modified", additions: 1, deletions: 0 },
      { path: "docs/guide.md", status: "added", additions: 1, deletions: 0 },
      { path: "src/app.ts", status: "deleted", additions: 0, deletions: 1 },
    ]);

    const result = await git.patches({
      root,
      from: start.commit,
      to: end.commit,
      tempDir,
    });
    expect(result.truncated).toBe(false);
    expect(result.files.map((file) => file.path)).toEqual([
      "README.md",
      "docs/guide.md",
      "src/app.ts",
    ]);
    expect(result.files[0]?.patch).toContain(
      "diff --git a/README.md b/README.md",
    );
    expect(result.files[0]?.patch).toContain("+more");
  });

  it("compares with the commit the snapshot was taken on when there is no start", async () => {
    const root = makeRepo("repo");
    write(root, "README.md", "changed\n");
    const end = await git.snapshot({ root, ref: null, message: "e", tempDir });
    const files = await git.changes({
      root,
      from: null,
      to: end.commit,
      tempDir,
    });
    expect(files.map((file) => [file.path, file.status])).toEqual([
      ["README.md", "modified"],
    ]);
  });
});

describe("restore", () => {
  it("puts the working tree back to a checkpoint and keeps a safety snapshot first", async () => {
    const root = makeRepo("repo");
    write(root, "notes.txt", "turn one\n");
    const turnOne = await git.snapshot({
      root,
      ref: null,
      message: "1",
      tempDir,
    });

    write(root, "notes.txt", "turn two\n");
    write(root, "src/extra.ts", "extra\n");
    rmSync(path.join(root, "README.md"));
    write(root, "ignored/build.log", "keep\n");
    const headBefore = sh(root, "rev-parse", "HEAD").trim();
    const safety = await git.snapshot({
      root,
      ref: null,
      message: "safety",
      tempDir,
    });

    const result = await git.restore({
      root,
      target: turnOne.commit,
      current: safety.commit,
      deletions: "all",
      tempDir,
    });

    expect(result).toEqual({ written: 2, deleted: 1 });
    expect(read(root, "notes.txt")).toBe("turn one\n");
    expect(read(root, "README.md")).toBe("hello\n");
    expect(existsSync(path.join(root, "src/extra.ts"))).toBe(false);
    expect(read(root, "ignored/build.log")).toBe("keep\n");
    expect(sh(root, "rev-parse", "HEAD").trim()).toBe(headBefore);
    expect(sh(root, "diff", "--cached", "--name-only").trim()).toBe("");

    const back = await git.snapshot({ root, ref: null, message: "x", tempDir });
    await git.restore({
      root,
      target: safety.commit,
      current: back.commit,
      deletions: "all",
      tempDir,
    });
    expect(read(root, "notes.txt")).toBe("turn two\n");
    expect(read(root, "src/extra.ts")).toBe("extra\n");
    expect(existsSync(path.join(root, "README.md"))).toBe(false);
  });

  it("applies a checkpoint to a second worktree of the same repository and leaves its untracked files", async () => {
    const root = makeRepo("repo");
    write(root, "feature.ts", "feature\n");
    rmSync(path.join(root, "src/app.ts"));
    const checkpoint = await git.snapshot({
      root,
      ref: "refs/multiplex/checkpoints/t1/1/end",
      message: "1",
      tempDir,
    });
    const fork = path.join(scratch, "fork");
    sh(root, "worktree", "add", "-q", "-b", "fork", fork, "HEAD");
    const forkRoot = realpathSync(fork);
    write(forkRoot, "setup-output.txt", "from setup\n");
    const current = await git.snapshot({
      root: forkRoot,
      ref: null,
      message: "c",
      tempDir,
    });

    await git.restore({
      root: forkRoot,
      target: checkpoint.commit,
      current: current.commit,
      deletions: "tracked",
      tempDir,
    });

    expect(read(forkRoot, "feature.ts")).toBe("feature\n");
    expect(existsSync(path.join(forkRoot, "src/app.ts"))).toBe(false);
    expect(read(forkRoot, "setup-output.txt")).toBe("from setup\n");
    expect(sh(forkRoot, "branch", "--show-current").trim()).toBe("fork");
  });
});

describe("refs", () => {
  it("deletes a thread's checkpoint refs", async () => {
    const root = makeRepo("repo");
    await git.snapshot({
      root,
      ref: "refs/multiplex/checkpoints/t1/1/start",
      message: "s",
      tempDir,
    });
    await git.snapshot({
      root,
      ref: "refs/multiplex/checkpoints/t1/1/end",
      message: "e",
      tempDir,
    });
    await git.snapshot({
      root,
      ref: "refs/multiplex/checkpoints/t2/1/end",
      message: "e",
      tempDir,
    });
    await expect(
      git.deleteRefs(root, "refs/multiplex/checkpoints/t1/"),
    ).resolves.toBe(2);
    expect(
      sh(root, "for-each-ref", "--format=%(refname)", "refs/multiplex/").trim(),
    ).toBe("refs/multiplex/checkpoints/t2/1/end");
  });
});
