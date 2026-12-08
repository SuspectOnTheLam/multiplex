import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { createGit } from "./git.js";
import { runGit } from "./host.js";
import {
  DIRTY_TARGET_MESSAGE,
  DRIFT_MESSAGE,
  SpotlightManager,
  spotlightKey,
} from "./spotlight.js";

const git = createGit(runGit);
let scratch = "";
let main = "";
let workspace = "";
let triggers: Array<() => void> = [];
let disposed = 0;
let changes: string[] = [];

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

function manager(): SpotlightManager {
  return new SpotlightManager(
    git,
    {
      dataDir: path.join(scratch, ".data"),
      tempDir: path.join(scratch, ".tmp"),
    },
    async (_root, onChange) => {
      triggers.push(onChange);
      return {
        async dispose() {
          disposed += 1;
        },
      };
    },
    (root) => changes.push(root),
  );
}

beforeEach(() => {
  scratch = realpathSync(mkdtempSync(path.join(tmpdir(), "mx-spotlight-")));
  mkdirSync(path.join(scratch, ".tmp"));
  triggers = [];
  disposed = 0;
  changes = [];
  main = path.join(scratch, "main");
  mkdirSync(main);
  sh(main, "init", "-q", "-b", "main");
  write(main, "app.ts", "export const value = 1;\n");
  write(main, "README.md", "readme\n");
  sh(main, "add", "-A");
  sh(main, "commit", "-q", "-m", "init");
  workspace = path.join(scratch, "ws");
  sh(main, "worktree", "add", "-q", "-b", "feature", workspace, "main");
});

afterEach(() => {
  rmSync(scratch, { recursive: true, force: true });
});

describe("spotlight", () => {
  it("finds the main checkout of a worktree and refuses a plain checkout", async () => {
    const spotlight = manager();
    await expect(spotlight.target(workspace)).resolves.toEqual({
      targetRoot: main,
      reason: null,
    });
    const target = await spotlight.target(main);
    expect(target.targetRoot).toBeNull();
    expect(target.reason).toMatch(/worktrees/u);
  });

  it("refuses to start while the main checkout has changes", async () => {
    write(main, "scratch.txt", "mine\n");
    await expect(manager().start(workspace)).rejects.toThrow(
      DIRTY_TARGET_MESSAGE,
    );
    expect(read(main, "scratch.txt")).toBe("mine\n");
  });

  it("mirrors committed and uncommitted workspace changes, keeps them in sync and restores on stop", async () => {
    write(workspace, "app.ts", "export const value = 2;\n");
    sh(workspace, "commit", "-qam", "bump");
    write(workspace, "new.ts", "export const fresh = true;\n");
    const spotlight = manager();

    const session = await spotlight.start(workspace);
    expect(session).toMatchObject({
      workspaceRoot: workspace,
      targetRoot: main,
      active: true,
      error: null,
    });
    expect(read(main, "app.ts")).toBe("export const value = 2;\n");
    expect(read(main, "new.ts")).toBe("export const fresh = true;\n");
    expect(sh(main, "branch", "--show-current").trim()).toBe("main");
    expect(changes).toEqual([workspace]);

    write(workspace, "new.ts", "export const fresh = false;\n");
    rmSync(path.join(workspace, "README.md"));
    expect(triggers).toHaveLength(1);
    triggers[0]?.();
    await spotlight.sync(spotlightKey(main));
    expect(read(main, "new.ts")).toBe("export const fresh = false;\n");
    expect(existsSync(path.join(main, "README.md"))).toBe(false);

    await expect(spotlight.stop(workspace)).resolves.toMatchObject({
      restored: true,
    });
    expect(disposed).toBe(1);
    expect(read(main, "app.ts")).toBe("export const value = 1;\n");
    expect(read(main, "README.md")).toBe("readme\n");
    expect(existsSync(path.join(main, "new.ts"))).toBe(false);
    expect(sh(main, "status", "--porcelain")).toBe("");
    await expect(spotlight.status(workspace)).resolves.toBeNull();
    expect(
      sh(main, "for-each-ref", "--format=%(refname)", "refs/multiplex/").trim(),
    ).toBe(`refs/multiplex/spotlight/${spotlightKey(main)}/before-stop`);
  });

  it("leaves the main checkout clean after stopping when git converts line endings", async () => {
    sh(main, "config", "core.autocrlf", "true");
    write(workspace, "app.ts", "export const value = 2;\n");
    rmSync(path.join(workspace, "README.md"));
    const spotlight = manager();
    await spotlight.start(workspace);
    expect(read(main, "app.ts")).toBe("export const value = 2;\n");
    expect(existsSync(path.join(main, "README.md"))).toBe(false);

    await spotlight.stop(workspace);

    expect(read(main, "app.ts")).toBe("export const value = 1;\n");
    expect(read(main, "README.md")).toBe("readme\n");
    expect(sh(main, "status", "--porcelain")).toBe("");
  });

  it("stops syncing when the main checkout drifts and still restores it", async () => {
    write(workspace, "app.ts", "export const value = 2;\n");
    const spotlight = manager();
    await spotlight.start(workspace);
    write(main, "app.ts", "edited by hand\n");
    write(workspace, "app.ts", "export const value = 3;\n");
    await spotlight.sync(spotlightKey(main));
    await expect(spotlight.status(workspace)).resolves.toMatchObject({
      error: DRIFT_MESSAGE,
    });
    await spotlight.stop(workspace);
    expect(read(main, "app.ts")).toBe("export const value = 1;\n");
  });

  it("picks up a session left by an earlier worker and resumes it", async () => {
    write(workspace, "app.ts", "export const value = 2;\n");
    await manager().start(workspace);
    const restarted = manager();
    await expect(restarted.status(workspace)).resolves.toMatchObject({
      active: false,
    });
    write(workspace, "app.ts", "export const value = 4;\n");
    await expect(restarted.start(workspace)).resolves.toMatchObject({
      active: true,
    });
    expect(read(main, "app.ts")).toBe("export const value = 4;\n");
    await restarted.stop(main);
    expect(read(main, "app.ts")).toBe("export const value = 1;\n");
  });
});
