import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { copyPluginRuntime } from "./prepare-plugin-runtime.js";

describe("copyPluginRuntime", () => {
  let root: string;

  beforeEach(async () => {
    root = await mkdtemp(join(tmpdir(), "bb-plugin-runtime-copy-"));
  });

  afterEach(async () => {
    await rm(root, { recursive: true, force: true });
  });

  async function writePlugin(themes: unknown[]): Promise<string> {
    const sourceRoot = join(root, "source");
    await mkdir(join(sourceRoot, "themes", "code"), { recursive: true });
    await writeFile(
      join(sourceRoot, "package.json"),
      JSON.stringify({
        name: "bb-plugin-theme-fixture",
        version: "0.1.0",
        bb: {
          name: "Theme fixture",
          description: "Ships a theme.",
          branding: { icon: "Palette" },
          server: "./server.ts",
          themes,
        },
      }),
    );
    await writeFile(join(sourceRoot, "themes", "paper.css"), ":root{}\n");
    await writeFile(
      join(sourceRoot, "themes", "code", "paper-light.json"),
      '{"name":"paper-light"}\n',
    );
    return sourceRoot;
  }

  it("keeps the CSS and code-theme files that manifest themes declare", async () => {
    const sourceRoot = await writePlugin([
      {
        id: "paper",
        name: "Paper",
        css: "./themes/paper.css",
        codeTheme: { light: "./themes/code/paper-light.json", dark: "nord" },
      },
    ]);
    const targetDir = join(root, "runtime");

    await copyPluginRuntime({ sourceRoot, targetDir });

    expect(await readFile(join(targetDir, "themes", "paper.css"), "utf8")).toBe(
      ":root{}\n",
    );
    expect(
      await readFile(
        join(targetDir, "themes", "code", "paper-light.json"),
        "utf8",
      ),
    ).toBe('{"name":"paper-light"}\n');
  });

  it("refuses a theme file outside the plugin directory", async () => {
    const sourceRoot = await writePlugin([
      { id: "escape", name: "Escape", css: "../outside.css" },
    ]);
    await writeFile(join(root, "outside.css"), ":root{}\n");

    await expect(
      copyPluginRuntime({ sourceRoot, targetDir: join(root, "runtime") }),
    ).rejects.toThrow("escapes plugin directory");
  });
});
