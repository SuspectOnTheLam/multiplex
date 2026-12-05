import { spawn } from "node:child_process";
import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  COMPILE_CACHE_IMPORT,
  compileCacheNodeArgs,
  isCompileCacheEnabled,
} from "../src/node-compile-cache.js";

const scratchDirs: string[] = [];

afterEach(() => {
  for (const dir of scratchDirs.splice(0)) {
    rmSync(dir, { force: true, recursive: true });
  }
});

function runNode(args: string[], env: NodeJS.ProcessEnv): Promise<string> {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(process.execPath, args, {
      env,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (chunk: Buffer) => {
      stdout += chunk.toString("utf8");
    });
    child.stderr.on("data", (chunk: Buffer) => {
      stderr += chunk.toString("utf8");
    });
    child.once("error", rejectPromise);
    child.once("exit", (code) => {
      if (code === 0) {
        resolvePromise(stdout.trim());
      } else {
        rejectPromise(new Error(`node exited ${String(code)}: ${stderr}`));
      }
    });
  });
}

// os.tmpdir() reads TMPDIR on POSIX and TEMP/TMP on Windows; point all three
// at the scratch directory so the child's default cache dir lands there.
function tmpdirEnv(dir: string): NodeJS.ProcessEnv {
  return { PATH: process.env.PATH ?? "", TEMP: dir, TMP: dir, TMPDIR: dir };
}

describe("node compile cache", () => {
  it("is on by default and off for MX_COMPILE_CACHE=0", () => {
    expect(isCompileCacheEnabled({})).toBe(true);
    expect(compileCacheNodeArgs({})).toEqual([
      "--import",
      COMPILE_CACHE_IMPORT,
    ]);
    for (const value of ["0", "false", "off", "no", " OFF "]) {
      expect(isCompileCacheEnabled({ MX_COMPILE_CACHE: value })).toBe(false);
      expect(compileCacheNodeArgs({ MX_COMPILE_CACHE: value })).toEqual([]);
    }
    expect(isCompileCacheEnabled({ MX_COMPILE_CACHE: "1" })).toBe(true);
  });

  it("keeps the import free of characters that break a data URL or an argument", () => {
    expect(COMPILE_CACHE_IMPORT.startsWith("data:text/javascript,")).toBe(true);
    expect(COMPILE_CACHE_IMPORT).not.toMatch(/[#%\s]/u);
  });

  it("enables the cache in the child without leaking an environment variable", async () => {
    const cacheRoot = mkdtempSync(join(tmpdir(), "bb-app-compile-cache-"));
    scratchDirs.push(cacheRoot);
    const output = await runNode(
      [
        ...compileCacheNodeArgs({}),
        "-e",
        "const m=require('node:module');console.log(JSON.stringify({dir:m.getCompileCacheDir?.()??null,env:process.env.NODE_COMPILE_CACHE??null}))",
      ],
      tmpdirEnv(cacheRoot),
    );
    const result = JSON.parse(output) as { dir: string | null; env: unknown };
    expect(result.env).toBeNull();
    expect(result.dir).not.toBeNull();
    expect(result.dir?.startsWith(cacheRoot)).toBe(true);
    expect(readdirSync(join(cacheRoot, "node-compile-cache")).length).toBe(1);
  });

  it("lets the process exit before the delayed flush fires", async () => {
    const startedAt = Date.now();
    const cacheRoot = mkdtempSync(join(tmpdir(), "bb-app-compile-cache-"));
    scratchDirs.push(cacheRoot);
    await runNode(
      [...compileCacheNodeArgs({}), "-e", "0"],
      tmpdirEnv(cacheRoot),
    );
    expect(Date.now() - startedAt).toBeLessThan(5_000);
  });
});
