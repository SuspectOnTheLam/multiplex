export const COMPILE_CACHE_ENV = "MX_COMPILE_CACHE";

const COMPILE_CACHE_FLUSH_DELAY_MS = 10_000;

export const COMPILE_CACHE_IMPORT = `data:text/javascript,import{enableCompileCache,flushCompileCache,constants}from"node:module";enableCompileCache?.()?.status===constants?.compileCacheStatus?.ENABLED&&flushCompileCache&&setTimeout(flushCompileCache,${COMPILE_CACHE_FLUSH_DELAY_MS}).unref()`;

const DISABLED_VALUES = new Set(["0", "false", "off", "no"]);

export function isCompileCacheEnabled(env: NodeJS.ProcessEnv): boolean {
  const value = env[COMPILE_CACHE_ENV]?.trim().toLowerCase();
  return value === undefined || !DISABLED_VALUES.has(value);
}

export function compileCacheNodeArgs(env: NodeJS.ProcessEnv): string[] {
  return isCompileCacheEnabled(env) ? ["--import", COMPILE_CACHE_IMPORT] : [];
}
