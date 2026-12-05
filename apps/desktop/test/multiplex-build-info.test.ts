import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { afterEach, expect, it } from "vitest";

const require = createRequire(resolve(__dirname, "..", "package.json"));
const { BUILD_INFO_FILE_NAME, collectBuildInfo, writeBuildInfo } =
  require("./scripts/prepare-native-modules.cjs") as {
    BUILD_INFO_FILE_NAME: string;
    collectBuildInfo: (now?: Date) => {
      commit: string;
      dirty: boolean | null;
      builtAt: string;
    };
    writeBuildInfo: (dir: string, info?: unknown) => Promise<string>;
  };

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

it("records the commit the package is built from", () => {
  const info = collectBuildInfo(new Date("2026-12-04T00:00:00Z"));
  const head = execFileSync("git", ["rev-parse", "HEAD"], {
    cwd: resolve(__dirname, ".."),
    encoding: "utf8",
  }).trim();
  expect(info.commit).toBe(head);
  expect(typeof info.dirty).toBe("boolean");
  expect(info.builtAt).toBe("2026-12-04T00:00:00.000Z");
});

it("writes the build info next to app.asar", async () => {
  const root = await mkdtemp(join(tmpdir(), "mx-build-info-"));
  roots.push(root);
  const file = await writeBuildInfo(root, {
    commit: "abc",
    dirty: false,
    builtAt: "t",
  });
  expect(file).toBe(join(root, BUILD_INFO_FILE_NAME));
  expect(JSON.parse(await readFile(file, "utf8"))).toEqual({
    commit: "abc",
    dirty: false,
    builtAt: "t",
  });
});
