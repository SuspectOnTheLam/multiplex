const COMPILE_CACHE_IMPORT_PREFIX = "data:text/javascript,";
const COMPILE_CACHE_IMPORT_MARKER = "enableCompileCache";

function isCompileCacheImport(value: string | undefined): value is string {
  return (
    value !== undefined &&
    value.startsWith(COMPILE_CACHE_IMPORT_PREFIX) &&
    value.includes(COMPILE_CACHE_IMPORT_MARKER)
  );
}

export function inheritedCompileCacheArgs(
  execArgv: readonly string[],
): string[] {
  for (let index = 0; index < execArgv.length; index += 1) {
    const arg = execArgv[index];
    if (arg === "--import" && isCompileCacheImport(execArgv[index + 1])) {
      return ["--import", execArgv[index + 1] as string];
    }
    if (arg?.startsWith("--import=")) {
      const value = arg.slice("--import=".length);
      if (isCompileCacheImport(value)) return ["--import", value];
    }
  }
  return [];
}
