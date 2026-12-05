#!/usr/bin/env node
/**
 * Builds install-ready copies of the plugins listed in catalog/multiplex-official.json,
 * for the repository's `plugins-dist` branch that the catalog entries point at.
 *
 * Why a separate copy: in the monorepo, plugins/mx-* depend on workspace packages
 * (`workspace:*`). bb installs a git plugin by running `npm install --omit=dev` in the
 * plugin folder, and npm refuses the `workspace:` protocol, so the monorepo folder
 * cannot be installed as it is. This script reuses `pnpm check:plugin-forks --keep`
 * (the copy a fork makes: the registry components its `@/` imports need are written
 * into the folder and only published packages remain), then makes
 * @get-bb/plugin-sdk a regular dependency at the plugin's `engines.bbPluginSdk` range,
 * because app code imports `defineRpcContract` from it and bb skips dev dependencies.
 *
 *   node cloud/scripts/prepare-catalog-plugins.ts <outDir>
 *
 * Then publish <outDir>/plugins/* as the `plugins-dist` branch (see cloud/README.md).
 */
import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SDK = "@get-bb/plugin-sdk";
const SKIPPED = new Set(["node_modules", "dist", "package-lock.json", ".turbo"]);

interface CatalogEntry {
  id: string;
  source: { git?: { subdir?: string } };
}

interface Manifest {
  engines?: Record<string, string>;
  dependencies?: Record<string, string>;
  devDependencies?: Record<string, string>;
}

const outDir = process.argv[2];
if (outDir === undefined) {
  console.error("usage: node cloud/scripts/prepare-catalog-plugins.ts <outDir>");
  process.exit(1);
}

const cloudDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(cloudDir, "..");
const catalog = JSON.parse(
  readFileSync(join(cloudDir, "catalog", "multiplex-official.json"), "utf8"),
) as { plugins: CatalogEntry[] };
const subdirs = catalog.plugins.map((entry) => {
  const subdir = entry.source.git?.subdir;
  if (subdir === undefined) throw new Error(`${entry.id} has no git subdir`);
  return subdir;
});

const log = execFileSync(
  process.execPath,
  [join(repoRoot, "scripts", "check-plugin-forks.mjs"), ...subdirs, "--keep"],
  { cwd: repoRoot, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] },
);
process.stdout.write(log);
const kept = /^Kept (.+)$/mu.exec(log)?.[1]?.trim();
if (kept === undefined) throw new Error("check-plugin-forks did not keep its copies");

for (const subdir of subdirs) {
  const source = join(kept, basename(subdir));
  const target = resolve(outDir, subdir);
  rmSync(target, { recursive: true, force: true });
  mkdirSync(dirname(target), { recursive: true });
  cpSync(source, target, {
    recursive: true,
    filter: (path) =>
      !relative(source, path)
        .split(/[\\/]/u)
        .some((segment) => SKIPPED.has(segment)),
  });
  const manifestPath = join(target, "package.json");
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8")) as Manifest;
  const sdkRange = manifest.engines?.bbPluginSdk ?? "*";
  if (manifest.devDependencies?.[SDK] !== undefined) {
    delete manifest.devDependencies[SDK];
  }
  manifest.dependencies = { ...manifest.dependencies, [SDK]: sdkRange };
  writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(`prepared ${subdir} -> ${target}`);
}
rmSync(kept, { recursive: true, force: true });
