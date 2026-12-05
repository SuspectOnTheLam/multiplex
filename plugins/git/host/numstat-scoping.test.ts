import { tmpdir } from "node:os";
import fs from "node:fs/promises";
import path from "node:path";
import { initRepo } from "@bb/test-helpers";
import { describe, expect, it, type TestContext } from "vitest";
import { runGit } from "bb-environment-provider-host/workspace-git";
import { parseNumstatEntriesZ } from "./git.js";
import { WorkspaceReads } from "./workspace-reads.js";

const STATUS_BUDGET = {
  maxFiles: 200,
  maxUntrackedLineStatFiles: 50,
  maxUntrackedLineStatBytes: 8 * 1024 * 1024,
};

let token = 0;
function fresh() {
  token += 1;
  return { work: `work-${token}`, refs: `refs-${token}` };
}

async function makeRepo(
  onTestFinished: TestContext["onTestFinished"],
): Promise<string> {
  const directory = await fs.mkdtemp(path.join(tmpdir(), "bb-numstat-"));
  onTestFinished(() => fs.rm(directory, { recursive: true, force: true }));
  const repo = await fs.realpath(directory);
  await initRepo(repo);
  return repo;
}

function lines(count: number, label: string): string {
  return Array.from(
    { length: count },
    (_, index) => `${label} ${index}\n`,
  ).join("");
}

async function commitFiles(repo: string, count: number): Promise<void> {
  for (let index = 0; index < count; index += 1) {
    await fs.writeFile(
      path.join(repo, `file-${String(index).padStart(3, "0")}.txt`),
      lines(6, `file ${index}`),
    );
  }
  await runGit(["add", "-A"], { cwd: repo });
  await runGit(["commit", "-q", "-m", "files"], { cwd: repo });
}

async function cliNumstat(repo: string, args: string[]) {
  const result = await runGit(["diff", "--numstat", "-z", ...args], {
    cwd: repo,
  });
  return new Map(
    parseNumstatEntriesZ(result.stdout).map((entry) => [entry.path, entry]),
  );
}

describe("numstat of a capped file list", () => {
  it.for([false, true])(
    "reads the listed paths only and matches the full numstat (ignoreWhitespace %s)",
    async (ignoreWhitespace, { onTestFinished }) => {
      const repo = await makeRepo(onTestFinished);
      await commitFiles(repo, 12);
      for (let index = 0; index < 10; index += 1) {
        const file = path.join(
          repo,
          `file-${String(index).padStart(3, "0")}.txt`,
        );
        const body = await fs.readFile(file, "utf8");
        await fs.writeFile(
          file,
          index % 3 === 0
            ? body.replace(/ /gu, "  ")
            : `${body}${lines(index + 1, "added")}`,
        );
      }
      await fs.writeFile(
        path.join(repo, "file-011.txt"),
        Buffer.from([0, 1, 2]),
      );
      const reads = new WorkspaceReads(repo, tmpdir());
      onTestFinished(() => reads.dispose());

      const result = await reads.diffFiles({
        freshness: fresh(),
        target: { type: "uncommitted" },
        maxFiles: 4,
        ignoreWhitespace,
      });
      expect(result.truncated).toBe(true);
      expect(result.files).toHaveLength(4);
      const expected = await cliNumstat(repo, [
        "-M",
        ...(ignoreWhitespace ? ["-w"] : []),
        "HEAD",
      ]);
      for (const file of result.files) {
        const numstat = expected.get(file.path);
        expect(file.additions, file.path).toBe(numstat?.insertions ?? 0);
        expect(file.deletions, file.path).toBe(numstat?.deletions ?? 0);
      }
    },
  );

  it("keeps the full numstat when the listed entries contain a rename", async ({
    onTestFinished,
  }) => {
    const repo = await makeRepo(onTestFinished);
    await commitFiles(repo, 8);
    await runGit(["mv", "file-000.txt", "aaa-renamed.txt"], { cwd: repo });
    await fs.appendFile(path.join(repo, "aaa-renamed.txt"), "one more\n");
    for (let index = 1; index < 8; index += 1) {
      await fs.appendFile(
        path.join(repo, `file-${String(index).padStart(3, "0")}.txt`),
        lines(index, "added"),
      );
    }
    const reads = new WorkspaceReads(repo, tmpdir());
    onTestFinished(() => reads.dispose());

    const result = await reads.diffFiles({
      freshness: fresh(),
      target: { type: "uncommitted" },
      maxFiles: 3,
      ignoreWhitespace: false,
    });
    expect(result.truncated).toBe(true);
    const renamed = result.files.find((file) => file.statusLetter === "R");
    expect(renamed?.previousPath).toBe("file-000.txt");
    const expected = await cliNumstat(repo, ["-M", "HEAD"]);
    for (const file of result.files) {
      expect(file.additions, file.path).toBe(
        expected.get(file.path)?.insertions ?? 0,
      );
      expect(file.deletions, file.path).toBe(
        expected.get(file.path)?.deletions ?? 0,
      );
    }
  });
});

describe("status numstat of a large change set", () => {
  async function expectStatusMatchesCli(reads: WorkspaceReads, repo: string) {
    const status = await reads.getStatus({
      freshness: fresh(),
      ...STATUS_BUDGET,
    });
    const expected = await cliNumstat(repo, ["HEAD", "--"]);
    let insertions = 0;
    let deletions = 0;
    for (const entry of expected.values()) {
      insertions += entry.insertions ?? 0;
      deletions += entry.deletions ?? 0;
    }
    expect(status.workingTree.insertions).toBe(insertions);
    expect(status.workingTree.deletions).toBe(deletions);
    for (const file of status.workingTree.files) {
      if (file.status === "??") continue;
      expect(file.insertions, file.path).toBe(
        expected.get(file.path)?.insertions ?? null,
      );
      expect(file.deletions, file.path).toBe(
        expected.get(file.path)?.deletions ?? null,
      );
    }
    return status;
  }

  it("reads it in parallel chunks after the first status and matches the CLI", async ({
    onTestFinished,
  }) => {
    const repo = await makeRepo(onTestFinished);
    await commitFiles(repo, 320);
    for (let index = 0; index < 300; index += 1) {
      await fs.appendFile(
        path.join(repo, `file-${String(index).padStart(3, "0")}.txt`),
        lines((index % 5) + 1, "added"),
      );
    }
    await fs.rm(path.join(repo, "file-301.txt"));
    const reads = new WorkspaceReads(repo, tmpdir());
    onTestFinished(() => reads.dispose());

    const first = await expectStatusMatchesCli(reads, repo);
    const second = await expectStatusMatchesCli(reads, repo);
    expect(second).toEqual(first);

    await fs.appendFile(path.join(repo, "file-310.txt"), "late edit\n");
    await fs.writeFile(path.join(repo, "file-000.txt"), lines(6, "file 0"));
    await expectStatusMatchesCli(reads, repo);

    await fs.writeFile(path.join(repo, "staged-new.txt"), "new\n");
    await runGit(["add", "staged-new.txt"], { cwd: repo });
    await expectStatusMatchesCli(reads, repo);
    await expectStatusMatchesCli(reads, repo);
  });
});
