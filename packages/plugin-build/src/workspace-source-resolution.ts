import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import type { Plugin } from "esbuild";
import { isRecord } from "./plugin-manifest.js";

const SOURCE_BUNDLED_PACKAGES = ["@multiplex/native"] as const;

const SOURCE_BUNDLED_FILTER = new RegExp(
  `^(?:${SOURCE_BUNDLED_PACKAGES.map((name) => name.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&")).join("|")})$`,
);

async function readSourceExport(
  packageJsonPath: string,
): Promise<string | undefined> {
  const parsed: unknown = JSON.parse(await readFile(packageJsonPath, "utf8"));
  if (!isRecord(parsed) || !isRecord(parsed.exports)) return undefined;
  const root = parsed.exports["."];
  if (!isRecord(root) || typeof root.source !== "string") return undefined;
  const sourcePath = join(dirname(packageJsonPath), root.source);
  return existsSync(sourcePath) ? sourcePath : undefined;
}

export function workspaceSourceResolutionPlugin(): Plugin {
  return {
    name: "multiplex-workspace-source-resolution",
    setup(build) {
      build.onResolve({ filter: SOURCE_BUNDLED_FILTER }, async (args) => {
        const manifest = await build.resolve(`${args.path}/package.json`, {
          importer: args.importer,
          kind: args.kind,
          resolveDir: args.resolveDir,
        });
        if (manifest.errors.length > 0 || manifest.path === "") {
          return undefined;
        }
        const sourcePath = await readSourceExport(manifest.path);
        return sourcePath === undefined ? undefined : { path: sourcePath };
      });
    },
  };
}
