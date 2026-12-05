import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { initRepo } from "@bb/test-helpers";
import * as native from "@multiplex/native";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import {
  searchWorkspaceContent,
  type WorkspaceContentSearchArgs,
} from "./content-search.js";

const nativeFiles = native.getNativeState().capabilities.files;
let root = "";

async function write(file: string, content: string | Buffer) {
  await fs.mkdir(path.dirname(path.join(root, file)), { recursive: true });
  await fs.writeFile(path.join(root, file), content);
}

beforeAll(async () => {
  root = await fs.realpath(
    await fs.mkdtemp(path.join(os.tmpdir(), "mx-content-search-")),
  );
  await initRepo(root, { commit: false });
  await write(".gitignore", "ignored/\n");
  await write("src/a.ts", "const needle = 1;\nno match\nNEEDLE upper\n");
  await write("src/b.ts", "first\r\nneedle with crlf\r\n");
  await write("src/z/deep.ts", "x\n".repeat(50) + "needle at 51");
  await write(
    "src/long.ts",
    `${"é".repeat(1_500)} needle ${"x".repeat(500)}\n`,
  );
  await write("src/unicode.ts", "naïve needle ünïcödé\n");
  await write("src/regex-chars.ts", "a.b*c(needle)[x]\n");
  await write(
    "binary.bin",
    Buffer.from([0x6e, 0x65, 0x65, 0x64, 0x6c, 0x65, 0, 1, 2]),
  );
  await write("big.txt", `needle ${"y".repeat(5_000)}\n`);
  await write("ignored/out.js", "needle\n");
  await write("node_modules/pkg/index.js", "needle\n");
  await write(".hidden/conf", "needle hidden\n");
  for (let i = 0; i < 40; i += 1) {
    await write(
      `many/file-${String(i).padStart(2, "0")}.txt`,
      "needle\nneedle\n",
    );
  }
});

afterAll(async () => {
  await fs.rm(root, { recursive: true, force: true });
});

function args(
  overrides: Partial<WorkspaceContentSearchArgs>,
): WorkspaceContentSearchArgs {
  return {
    root,
    query: "needle",
    includeHidden: true,
    excludeNames: ["node_modules"],
    respectGitIgnore: true,
    caseInsensitive: false,
    limit: 1_000,
    maxFileBytes: 4_096,
    signal: new AbortController().signal,
    ...overrides,
  };
}

async function viaFallback(overrides: Partial<WorkspaceContentSearchArgs>) {
  const spy = vi.spyOn(native, "loadNativeModule").mockReturnValue(null);
  try {
    return await searchWorkspaceContent(args(overrides));
  } finally {
    spy.mockRestore();
  }
}

describe("searchWorkspaceContent", () => {
  it("searches the listed files in walk order with the JS fallback", async () => {
    const result = await viaFallback({});
    expect(result.truncated).toBe(false);
    const paths = [...new Set(result.matches.map((match) => match.path))];
    expect(paths).toEqual([
      ".hidden/conf",
      ...Array.from(
        { length: 40 },
        (_, i) => `many/file-${String(i).padStart(2, "0")}.txt`,
      ),
      "src/a.ts",
      "src/b.ts",
      "src/long.ts",
      "src/regex-chars.ts",
      "src/unicode.ts",
      "src/z/deep.ts",
    ]);
    expect(result.matches).toContainEqual({
      path: "src/b.ts",
      lineNumber: 2,
      line: "needle with crlf",
    });
    expect(result.matches).toContainEqual({
      path: "src/z/deep.ts",
      lineNumber: 51,
      line: "needle at 51",
    });
    const long = result.matches.find((match) => match.path === "src/long.ts");
    expect(Buffer.byteLength(long!.line)).toBeLessThanOrEqual(2_000);
  });

  it.skipIf(!nativeFiles)(
    "returns what the JS fallback returns, natively",
    async () => {
      for (const overrides of [
        {},
        { caseInsensitive: true },
        { query: "NEEDLE" },
        { query: "a.b*c(needle)[x]" },
        { query: "ünïcödé" },
        { limit: 5 },
        { limit: 81 },
        { includeHidden: false },
        { respectGitIgnore: false },
        { query: "no such text anywhere" },
      ] satisfies Partial<WorkspaceContentSearchArgs>[]) {
        const expected = await viaFallback(overrides);
        const actual = await searchWorkspaceContent(args(overrides));
        expect({ overrides, actual }).toEqual({ overrides, actual: expected });
      }
    },
  );

  it("reports truncation and honors cancellation", async () => {
    const limited = await searchWorkspaceContent(args({ limit: 3 }));
    expect(limited.matches).toHaveLength(3);
    expect(limited.truncated).toBe(true);
    const controller = new AbortController();
    controller.abort();
    await expect(
      searchWorkspaceContent(args({ signal: controller.signal })),
    ).rejects.toMatchObject({ code: "cancelled" });
  });
});
