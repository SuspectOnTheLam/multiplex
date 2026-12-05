import type {
  FilesPathList,
  FilesWalkOptions,
  MxBbNativeAddon,
} from "./addon.js";

export type NativePathList = FilesPathList;

const NODE_ERROR_CODE = /^([A-Z][A-Z0-9_]+): /;

export function toNodeFsError(error: unknown): Error {
  const message = error instanceof Error ? error.message : String(error);
  const fsError: NodeJS.ErrnoException = new Error(message);
  const code = NODE_ERROR_CODE.exec(message)?.[1];
  if (code !== undefined) fsError.code = code;
  return fsError;
}

export async function walkNativePaths(
  native: Pick<MxBbNativeAddon, "filesWalkPaths">,
  root: string,
  options: FilesWalkOptions,
): Promise<NativePathList> {
  try {
    return await native.filesWalkPaths(root, {
      ...options,
      excludeNames: [...options.excludeNames],
      ignoredPaths: [...options.ignoredPaths],
    });
  } catch (error) {
    throw toNodeFsError(error);
  }
}
