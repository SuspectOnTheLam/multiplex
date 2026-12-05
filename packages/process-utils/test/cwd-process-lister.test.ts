import { mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import {
  listProcessesWithCwdUnder,
  setProcessCwdLister,
} from "../src/cwd-processes.js";

const cleanups: (() => Promise<void>)[] = [];

afterEach(async () => {
  setProcessCwdLister(null);
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup();
});

async function makeBase(): Promise<string> {
  const base = await realpath(await mkdtemp(join(tmpdir(), "bb-cwd-lister-")));
  cleanups.push(() => rm(base, { recursive: true, force: true }));
  return base;
}

it.skipIf(process.platform === "win32")(
  "uses an installed lister with the resolved directories and keeps bb's filter",
  async () => {
    const base = await makeBase();
    const target = join(base, "worktree");
    const lister = vi.fn(async () => [
      { pid: 101, cwd: target },
      { pid: 102, cwd: join(target, "src") },
      { pid: 103, cwd: `${target}-other` },
      { pid: process.pid, cwd: target },
    ]);
    setProcessCwdLister(lister);

    const found = await listProcessesWithCwdUnder({ directories: [target] });

    expect(lister).toHaveBeenCalledWith([target]);
    expect(found.map((entry) => entry.pid)).toEqual([101, 102]);
  },
);

it.skipIf(process.platform === "win32")(
  "falls back to the built-in scan when the lister fails",
  async () => {
    const base = await makeBase();
    setProcessCwdLister(async () => {
      throw new Error("native unavailable");
    });

    await expect(
      listProcessesWithCwdUnder({ directories: [join(base, "missing")] }),
    ).resolves.toEqual([]);
  },
);
