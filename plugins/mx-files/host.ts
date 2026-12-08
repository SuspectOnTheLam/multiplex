import path from "node:path";
import { experimental_defineHostEntry } from "@get-bb/plugin-sdk/host";
import { filesHostContract, filesHostSignals } from "./contract.js";
import { listDirectory, listWorkspaceFiles } from "./host/listing.js";
import {
  captureOutput,
  resolveTool,
  runLines,
  type CaptureRunner,
  type LineRunner,
  type ToolResolver,
} from "./host/process.js";
import { searchWorkspace } from "./host/search.js";
import { WATCH_IGNORED_PATHS, WatchRegistry } from "./host/watches.js";

export interface FilesHostDependencies {
  resolveTool: ToolResolver;
  runLines: LineRunner;
  capture: CaptureRunner;
  now(): number;
}

function requireAbsolute(root: string): string {
  if (!path.isAbsolute(root))
    throw new Error("The workspace path must be absolute.");
  return path.resolve(root);
}

export function createFilesHostEntry(deps: FilesHostDependencies) {
  let emit: ((root: string, rescan: boolean) => void) | null = null;
  const watches = new WatchRegistry((root, rescan) => emit?.(root, rescan));
  return experimental_defineHostEntry({
    contract: filesHostContract,
    experimental_signals: filesHostSignals,
    handlers: {
      async search(input, context) {
        const { root, ...options } = input;
        return searchWorkspace(
          { ...options, root: requireAbsolute(root) },
          context.signal,
          deps,
        );
      },
      async listFiles(input, context) {
        return listWorkspaceFiles(
          requireAbsolute(input.root),
          input.includeIgnored,
          context.signal,
          deps,
        );
      },
      async listDirectory(input) {
        return listDirectory(requireAbsolute(input.root), input.path);
      },
      async watch(input, context) {
        emit ??= (root, rescan) =>
          void context
            .experimental_emitSignal("changed", { root, rescan })
            .catch(() => undefined);
        return watches.touch(requireAbsolute(input.root), (root, listener) =>
          context.experimental_watch(
            {
              rootPath: root,
              ignoredPaths: WATCH_IGNORED_PATHS,
              debounceMs: 300,
              maxWaitMs: 2_000,
            },
            listener,
          ),
        );
      },
    },
    dispose: () => watches.disposeAll(),
  });
}

export default createFilesHostEntry({
  resolveTool,
  runLines,
  capture: captureOutput,
  now: () => Date.now(),
});
