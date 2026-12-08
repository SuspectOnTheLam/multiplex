import {
  copyFile,
  lstat,
  mkdtemp,
  readdir,
  rm,
  rmdir,
  stat,
  utimes,
} from "node:fs/promises";
import path from "node:path";
import {
  MAX_FILE_PATCH_BYTES,
  MAX_PATCH_BYTES,
  type FileChange,
  type FilePatch,
  type FileStatus,
  type RestoreResult,
  type SnapshotResult,
} from "./contract.js";

export interface GitRunOptions {
  cwd: string;
  env?: Record<string, string>;
  maxBuffer?: number;
}

export type GitRunner = (
  args: readonly string[],
  options: GitRunOptions,
) => Promise<string>;

export class GitCommandError extends Error {
  readonly exitCode: number | null;
  readonly stderr: string;

  constructor(
    args: readonly string[],
    exitCode: number | null,
    stderr: string,
  ) {
    const detail = stderr.trim().split("\n").at(-1) ?? "";
    super(
      detail === ""
        ? `git ${args[0] ?? ""} failed`
        : `git ${args[0] ?? ""} failed: ${detail}`,
    );
    this.name = "GitCommandError";
    this.exitCode = exitCode;
    this.stderr = stderr;
  }
}

export const CHECKPOINT_IDENTITY: Record<string, string> = {
  GIT_AUTHOR_NAME: "Multiplex checkpoints",
  GIT_AUTHOR_EMAIL: "checkpoints@multiplex.invalid",
  GIT_COMMITTER_NAME: "Multiplex checkpoints",
  GIT_COMMITTER_EMAIL: "checkpoints@multiplex.invalid",
};

const BASE_FLAGS = [
  "-c",
  "core.quotePath=false",
  "-c",
  "diff.noprefix=false",
  "-c",
  "diff.mnemonicPrefix=false",
];
const PATH_BATCH = 200;
const MAX_PATCH_FILES = 300;

export function createGit(run: GitRunner) {
  const git = (args: readonly string[], options: GitRunOptions) =>
    run([...BASE_FLAGS, ...args], options);

  async function tryGit(
    args: readonly string[],
    options: GitRunOptions,
  ): Promise<string | null> {
    try {
      return await git(args, options);
    } catch (error) {
      if (error instanceof GitCommandError) return null;
      throw error;
    }
  }

  async function gitPath(root: string, name: string): Promise<string> {
    const out = (
      await git(["rev-parse", "--git-path", name], { cwd: root })
    ).trim();
    return path.isAbsolute(out) ? out : path.resolve(root, out);
  }

  async function topLevel(dir: string): Promise<string> {
    return path.resolve(
      (await git(["rev-parse", "--show-toplevel"], { cwd: dir })).trim(),
    );
  }

  async function head(root: string): Promise<string | null> {
    const out = await tryGit(["rev-parse", "--verify", "-q", "HEAD^{commit}"], {
      cwd: root,
    });
    return out === null ? null : out.trim();
  }

  async function withTempIndex<T>(
    tempDir: string,
    run: (indexFile: string) => Promise<T>,
  ): Promise<T> {
    const dir = await mkdtemp(path.join(tempDir, "mx-checkpoint-"));
    try {
      return await run(path.join(dir, "index"));
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  }

  async function emptyTree(root: string, tempDir: string): Promise<string> {
    return withTempIndex(tempDir, async (indexFile) =>
      (
        await git(["write-tree"], {
          cwd: root,
          env: { GIT_INDEX_FILE: indexFile },
        })
      ).trim(),
    );
  }

  async function snapshot(args: {
    root: string;
    ref: string | null;
    message: string;
    tempDir: string;
  }): Promise<SnapshotResult> {
    const { root } = args;
    const realIndex = await gitPath(root, "index");
    return withTempIndex(args.tempDir, async (indexFile) => {
      await copyIndex(realIndex, indexFile);
      const env = { GIT_INDEX_FILE: indexFile };
      await git(["add", "-A", "--ignore-errors", "--", "."], {
        cwd: root,
        env,
      }).catch((error: unknown) => {
        if (
          error instanceof GitCommandError &&
          /unable to index|failed to insert/iu.test(error.stderr)
        ) {
          return "";
        }
        throw error;
      });
      const tree = (await git(["write-tree"], { cwd: root, env })).trim();
      const parent = await head(root);
      const commit = (
        await git(
          [
            "commit-tree",
            tree,
            ...(parent === null ? [] : ["-p", parent]),
            "-m",
            args.message,
          ],
          { cwd: root, env: { ...env, ...CHECKPOINT_IDENTITY } },
        )
      ).trim();
      if (args.ref !== null) {
        await git(["update-ref", args.ref, commit], { cwd: root });
      }
      return { commit, tree, head: parent };
    });
  }

  async function resolveFrom(
    root: string,
    from: string | null,
    to: string,
    tempDir: string,
  ): Promise<string> {
    if (from !== null) return from;
    const parent = await tryGit(["rev-parse", "--verify", "-q", `${to}^1`], {
      cwd: root,
    });
    return parent === null ? emptyTree(root, tempDir) : parent.trim();
  }

  async function nameStatus(
    root: string,
    from: string,
    to: string,
  ): Promise<Array<{ path: string; status: FileStatus }>> {
    const out = await git(
      ["diff-tree", "-r", "-z", "--no-renames", "--name-status", from, to],
      { cwd: root, maxBuffer: 64 * 1024 * 1024 },
    );
    const parts = out.split("\0");
    const entries: Array<{ path: string; status: FileStatus }> = [];
    for (let index = 0; index + 1 < parts.length; index += 2) {
      const code = parts[index] ?? "";
      const file = parts[index + 1] ?? "";
      if (file === "") continue;
      entries.push({ path: file, status: statusFromCode(code) });
    }
    return entries;
  }

  async function changes(args: {
    root: string;
    from: string | null;
    to: string;
    tempDir: string;
  }): Promise<FileChange[]> {
    const from = await resolveFrom(args.root, args.from, args.to, args.tempDir);
    const statuses = await nameStatus(args.root, from, args.to);
    const out = await git(
      ["diff-tree", "-r", "-z", "--no-renames", "--numstat", from, args.to],
      { cwd: args.root, maxBuffer: 64 * 1024 * 1024 },
    );
    const counts = new Map<
      string,
      { additions: number | null; deletions: number | null }
    >();
    for (const record of out.split("\0")) {
      const match = /^(-|\d+)\t(-|\d+)\t(.+)$/su.exec(record);
      if (match === null) continue;
      counts.set(match[3] ?? "", {
        additions: match[1] === "-" ? null : Number(match[1]),
        deletions: match[2] === "-" ? null : Number(match[2]),
      });
    }
    return statuses.map((entry) => ({
      ...entry,
      additions: counts.get(entry.path)?.additions ?? null,
      deletions: counts.get(entry.path)?.deletions ?? null,
    }));
  }

  async function patches(args: {
    root: string;
    from: string | null;
    to: string;
    tempDir: string;
  }): Promise<{ files: FilePatch[]; truncated: boolean }> {
    const from = await resolveFrom(args.root, args.from, args.to, args.tempDir);
    const statuses = await nameStatus(args.root, from, args.to);
    const files: FilePatch[] = [];
    let total = 0;
    let truncated = false;
    for (const [index, entry] of statuses.entries()) {
      if (total >= MAX_PATCH_BYTES || index >= MAX_PATCH_FILES) {
        truncated = true;
        files.push({ ...entry, patch: null, binary: false, tooLarge: true });
        continue;
      }
      const patch = await git(
        [
          "diff",
          "--no-color",
          "--no-ext-diff",
          "--no-renames",
          from,
          args.to,
          "--",
          entry.path,
        ],
        { cwd: args.root, maxBuffer: 64 * 1024 * 1024 },
      );
      const binary = /^Binary files .* differ$/mu.test(patch);
      const tooLarge = patch.length > MAX_FILE_PATCH_BYTES;
      total += tooLarge ? 0 : patch.length;
      files.push({
        ...entry,
        patch: binary || tooLarge || patch === "" ? null : patch,
        binary,
        tooLarge,
      });
    }
    return { files, truncated };
  }

  async function restore(args: {
    root: string;
    target: string;
    current: string;
    deletions: "all" | "tracked";
    tempDir: string;
  }): Promise<RestoreResult> {
    const { root } = args;
    const diff = await nameStatus(root, args.current, args.target);
    const writes = diff
      .filter((entry) => entry.status !== "deleted")
      .map((entry) => entry.path);
    let removals = diff
      .filter((entry) => entry.status === "deleted")
      .map((entry) => entry.path);
    if (args.deletions === "tracked") {
      const base = await head(root);
      const tracked =
        base === null
          ? new Set<string>()
          : new Set(
              (await nameStatus(root, base, args.target))
                .filter((entry) => entry.status === "deleted")
                .map((entry) => entry.path),
            );
      removals = removals.filter((file) => tracked.has(file));
    }
    if (writes.length > 0) {
      const staged = await stagedEntries(root, undefined);
      await withTempIndex(args.tempDir, async (indexFile) => {
        const env = { GIT_INDEX_FILE: indexFile };
        await git(["read-tree", args.target], { cwd: root, env });
        const wanted = await stagedEntries(root, env);
        const fromIndex: string[] = [];
        const fromTarget: string[] = [];
        for (const file of writes) {
          const entry = wanted.get(file);
          if (entry !== undefined && entry === staged.get(file)) {
            fromIndex.push(file);
          } else {
            fromTarget.push(file);
          }
        }
        const leftover = await checkoutPaths(root, fromIndex, undefined).then(
          () => [],
          (error: unknown) => {
            if (error instanceof GitCommandError) return fromIndex;
            throw error;
          },
        );
        await checkoutPaths(root, [...leftover, ...fromTarget], env);
      });
    }
    for (const file of removals) await removeFile(root, file);
    return { written: writes.length, deleted: removals.length };
  }

  async function stagedEntries(
    root: string,
    env: Record<string, string> | undefined,
  ): Promise<Map<string, string>> {
    const out = await git(["ls-files", "-s", "-z"], {
      cwd: root,
      ...(env === undefined ? {} : { env }),
      maxBuffer: 256 * 1024 * 1024,
    });
    const entries = new Map<string, string>();
    for (const record of out.split("\0")) {
      const match = /^(\d+) ([0-9a-f]+) 0\t(.+)$/su.exec(record);
      if (match === null) continue;
      entries.set(match[3] ?? "", `${match[1] ?? ""} ${match[2] ?? ""}`);
    }
    return entries;
  }

  async function checkoutPaths(
    root: string,
    files: readonly string[],
    env: Record<string, string> | undefined,
  ): Promise<void> {
    for (let start = 0; start < files.length; start += PATH_BATCH) {
      const batch = files.slice(start, start + PATH_BATCH);
      for (const file of batch) await removeBlocking(root, file);
      await git(
        [
          "checkout-index",
          "-f",
          ...(env === undefined ? ["-u"] : []),
          "--",
          ...batch,
        ],
        { cwd: root, ...(env === undefined ? {} : { env }) },
      );
    }
  }

  async function deleteRefs(root: string, prefix: string): Promise<number> {
    const out = await git(["for-each-ref", "--format=%(refname)", prefix], {
      cwd: root,
    });
    const refs = out
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line !== "");
    for (const ref of refs) {
      await git(["update-ref", "-d", ref], { cwd: root });
    }
    return refs.length;
  }

  async function updateRef(root: string, ref: string, commit: string) {
    await git(["update-ref", ref, commit], { cwd: root });
  }

  async function hasCommit(root: string, commit: string): Promise<boolean> {
    return (
      (await tryGit(["cat-file", "-e", `${commit}^{commit}`], {
        cwd: root,
      })) !== null
    );
  }

  async function treeOf(root: string, commit: string): Promise<string> {
    return (await git(["rev-parse", `${commit}^{tree}`], { cwd: root })).trim();
  }

  async function isClean(root: string): Promise<boolean> {
    const out = await git(
      ["status", "--porcelain=v1", "-z", "--untracked-files=all"],
      { cwd: root },
    );
    return out === "";
  }

  async function diffText(root: string, from: string, to: string) {
    return git(
      [
        "diff",
        "--binary",
        "--no-color",
        "--no-ext-diff",
        "--no-renames",
        from,
        to,
      ],
      { cwd: root, maxBuffer: 256 * 1024 * 1024 },
    );
  }

  async function mergeBase(
    root: string,
    left: string,
    right: string,
  ): Promise<string | null> {
    const out = await tryGit(["merge-base", left, right], { cwd: root });
    return out === null ? null : out.trim();
  }

  async function applyPatchFile(root: string, file: string) {
    await git(["apply", "--binary", "--whitespace=nowarn", file], {
      cwd: root,
    });
  }

  async function commonDirs(
    root: string,
  ): Promise<{ gitDir: string; commonDir: string }> {
    const out = await git(["rev-parse", "--git-dir", "--git-common-dir"], {
      cwd: root,
    });
    const [gitDir = "", commonDir = ""] = out
      .split("\n")
      .map((line) => line.trim());
    return {
      gitDir: path.resolve(root, gitDir),
      commonDir: path.resolve(root, commonDir),
    };
  }

  return {
    applyPatchFile,
    changes,
    commonDirs,
    deleteRefs,
    diffText,
    emptyTree,
    hasCommit,
    head,
    isClean,
    mergeBase,
    patches,
    restore,
    snapshot,
    topLevel,
    treeOf,
    updateRef,
  };
}

export type Git = ReturnType<typeof createGit>;

function statusFromCode(code: string): FileStatus {
  switch (code.charAt(0)) {
    case "A":
      return "added";
    case "D":
      return "deleted";
    case "T":
      return "type";
    default:
      return "modified";
  }
}

async function copyIndex(from: string, to: string): Promise<void> {
  try {
    const stats = await stat(from);
    await copyFile(from, to);
    await utimes(to, stats.atime, stats.mtime);
  } catch {
    await rm(to, { force: true });
  }
}

function insideRoot(root: string, file: string): string | null {
  const resolved = path.resolve(root, file);
  const relative = path.relative(root, resolved);
  if (relative === "" || relative.startsWith("..") || path.isAbsolute(relative))
    return null;
  return resolved;
}

async function removeBlocking(root: string, file: string): Promise<void> {
  const target = insideRoot(root, file);
  if (target === null) return;
  const stats = await lstat(target).catch(() => null);
  if (stats?.isDirectory() === true) {
    await rm(target, { recursive: true, force: true });
  }
}

async function removeFile(root: string, file: string): Promise<void> {
  const target = insideRoot(root, file);
  if (target === null) return;
  const stats = await lstat(target).catch(() => null);
  if (stats === null || stats.isDirectory()) return;
  await rm(target, { force: true });
  let dir = path.dirname(target);
  while (dir !== root && dir.startsWith(`${root}${path.sep}`)) {
    const entries = await readdir(dir).catch(() => null);
    if (entries === null || entries.length > 0) break;
    await rmdir(dir).catch(() => undefined);
    dir = path.dirname(dir);
  }
}
