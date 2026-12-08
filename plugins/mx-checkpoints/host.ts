import { experimental_defineHostEntry } from "@get-bb/plugin-sdk/host";
import { experimental_execHostFile as execHostFile } from "@get-bb/plugin-sdk/process";
import { checkpointsHostContract, checkpointsHostSignals } from "./contract.js";
import { createGit, GitCommandError, type GitRunner } from "./git.js";
import { SpotlightManager, type SpotlightWatcher } from "./spotlight.js";

const GIT_TIMEOUT_MS = 120_000;
const DEFAULT_MAX_BUFFER = 16 * 1024 * 1024;

function field(error: unknown, name: string): unknown {
  return typeof error === "object" && error !== null
    ? Reflect.get(error, name)
    : undefined;
}

export const runGit: GitRunner = async (args, options) => {
  try {
    const { stdout } = await execHostFile("git", [...args], {
      cwd: options.cwd,
      env: {
        ...process.env,
        GIT_TERMINAL_PROMPT: "0",
        GIT_OPTIONAL_LOCKS: "0",
        ...options.env,
      },
      maxBuffer: options.maxBuffer ?? DEFAULT_MAX_BUFFER,
      timeout: GIT_TIMEOUT_MS,
    });
    return stdout;
  } catch (error) {
    const code = field(error, "code");
    const stderr = field(error, "stderr");
    if (typeof code === "number") {
      throw new GitCommandError(
        args.filter((arg) => arg !== "-c" && !arg.includes("=")),
        code,
        typeof stderr === "string" ? stderr : "",
      );
    }
    throw error;
  }
};

export function createCheckpointsHostEntry(run: GitRunner = runGit) {
  const git = createGit(run);
  let manager: SpotlightManager | null = null;
  let emit: ((workspaceRoot: string) => void) | null = null;
  let watch: SpotlightWatcher | null = null;

  function spotlight(paths: { dataDir: string; tempDir: string }) {
    manager ??= new SpotlightManager(
      git,
      paths,
      (root, onChange) => {
        if (watch === null) throw new Error("watcher unavailable");
        return watch(root, onChange);
      },
      (workspaceRoot) => emit?.(workspaceRoot),
    );
    return manager;
  }

  return experimental_defineHostEntry({
    contract: checkpointsHostContract,
    experimental_signals: checkpointsHostSignals,
    handlers: {
      async snapshot(input, context) {
        const root = await git.topLevel(input.root);
        return git.snapshot({
          root,
          ref: input.ref,
          message: input.message,
          tempDir: context.experimental_paths.tempDir,
        });
      },
      async changes(input, context) {
        const root = await git.topLevel(input.root);
        return {
          files: await git.changes({
            root,
            from: input.from,
            to: input.to,
            tempDir: context.experimental_paths.tempDir,
          }),
        };
      },
      async patches(input, context) {
        const root = await git.topLevel(input.root);
        return git.patches({
          root,
          from: input.from,
          to: input.to,
          tempDir: context.experimental_paths.tempDir,
        });
      },
      async restore(input, context) {
        const root = await git.topLevel(input.root);
        for (const commit of [input.target, input.current]) {
          if (!(await git.hasCommit(root, commit))) {
            throw new Error(
              "This checkpoint is not in the workspace's repository.",
            );
          }
        }
        return git.restore({
          root,
          target: input.target,
          current: input.current,
          deletions: input.deletions,
          tempDir: context.experimental_paths.tempDir,
        });
      },
      async deleteRefs(input) {
        const root = await git.topLevel(input.root);
        return { deleted: await git.deleteRefs(root, input.prefix) };
      },
      async spotlightTarget(input, context) {
        return spotlight(context.experimental_paths).target(
          input.workspaceRoot,
        );
      },
      async spotlightStart(input, context) {
        emit = (workspaceRoot) => {
          void context
            .experimental_emitSignal("spotlightChanged", { workspaceRoot })
            .catch(() => undefined);
        };
        watch = async (root, onChange) =>
          context.experimental_watch(
            { rootPath: root, ignoredPaths: [".git"], debounceMs: 300 },
            (event) => {
              if (event.kind !== "watch-error") onChange();
            },
          );
        return spotlight(context.experimental_paths).start(input.workspaceRoot);
      },
      async spotlightStop(input, context) {
        return spotlight(context.experimental_paths).stop(input.workspaceRoot);
      },
      async spotlightStatus(input, context) {
        return {
          session: await spotlight(context.experimental_paths).status(
            input.workspaceRoot,
          ),
        };
      },
    },
    async dispose() {
      await manager?.dispose();
    },
  });
}

export default createCheckpointsHostEntry();
