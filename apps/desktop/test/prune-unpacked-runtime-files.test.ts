import { existsSync } from "node:fs";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { afterEach, expect, it } from "vitest";

const require = createRequire(resolve(__dirname, "..", "package.json"));
const { pruneUnpackedRuntimeFiles } =
  require("./scripts/prepare-native-modules.cjs") as {
    pruneUnpackedRuntimeFiles: (root: string) => Promise<void>;
  };

const roots: string[] = [];

afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function touch(path: string): Promise<string> {
  await mkdir(join(path, ".."), { recursive: true });
  await writeFile(path, "x");
  return path;
}

it("drops runtime source maps and npm docs but keeps plugin bundles and code", async () => {
  const root = await mkdtemp(join(tmpdir(), "mx-prune-"));
  roots.push(root);
  const modules = join(
    root,
    "Multiplex.app",
    "Contents",
    "Resources",
    "app.asar.unpacked",
    "node_modules",
  );
  const serverMap = await touch(
    join(modules, "bb-app", "server", "dist", "start-server.js.map"),
  );
  const serverCode = await touch(
    join(modules, "bb-app", "server", "dist", "start-server.js"),
  );
  const pluginMap = await touch(
    join(
      modules,
      "bb-app",
      "server",
      "dist",
      "builtin-plugins",
      "git",
      "dist",
      "host.js.map",
    ),
  );
  const npmDocs = await touch(join(modules, "npm", "docs", "index.md"));
  const npmMan = await touch(join(modules, "npm", "man", "npm.1"));
  const npmLib = await touch(join(modules, "npm", "lib", "npm.js"));
  const outsideMap = await touch(join(root, "other", "keep.js.map"));

  await pruneUnpackedRuntimeFiles(root);

  expect(existsSync(serverMap)).toBe(false);
  expect(existsSync(npmDocs)).toBe(false);
  expect(existsSync(npmMan)).toBe(false);
  expect(existsSync(serverCode)).toBe(true);
  expect(existsSync(pluginMap)).toBe(true);
  expect(existsSync(npmLib)).toBe(true);
  expect(existsSync(outsideMap)).toBe(true);
});
