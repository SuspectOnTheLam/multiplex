import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { buildPluginHost } from "./build-plugin-host.js";
import { resolvePluginBuildToolchain } from "./toolchain.js";

describe("host entries bundle @multiplex/native from source", () => {
  const tempDirs: string[] = [];

  afterEach(async () => {
    await Promise.all(
      tempDirs
        .splice(0)
        .map((dir) => rm(dir, { recursive: true, force: true })),
    );
  });

  it("builds without the package's dist (the addon package is not built)", async () => {
    const dir = await realpath(
      await mkdtemp(join(tmpdir(), "mx-host-native-source-")),
    );
    tempDirs.push(dir);
    await writeFile(
      join(dir, "package.json"),
      JSON.stringify({
        name: "bb-plugin-native-source-fixture",
        version: "1.0.0",
        engines: { bb: ">=0.0" },
        bb: {
          name: "Native source fixture",
          description: "Imports @multiplex/native from a host entry.",
          branding: { icon: "Cpu" },
          server: "./server.ts",
          host: "./host.ts",
        },
      }),
    );
    await writeFile(
      join(dir, "server.ts"),
      "export default function plugin() {}\n",
    );
    await writeFile(
      join(dir, "host.ts"),
      [
        'import { nativeMarker } from "@multiplex/native";',
        "export default {",
        "  experimental_apiVersion: 1,",
        "  handlers: { marker: () => nativeMarker() },",
        "};",
        "",
      ].join("\n"),
    );
    const nativeDir = join(dir, "node_modules", "@multiplex", "native");
    await mkdir(join(nativeDir, "src"), { recursive: true });
    await writeFile(
      join(nativeDir, "package.json"),
      JSON.stringify({
        name: "@multiplex/native",
        version: "0.1.0",
        type: "module",
        exports: {
          ".": {
            source: "./src/index.ts",
            types: "./src/index.ts",
            import: "./dist/index.js",
            default: "./dist/index.js",
          },
          "./package.json": "./package.json",
        },
      }),
    );
    await writeFile(
      join(nativeDir, "src", "index.ts"),
      'export function nativeMarker(): string { return "from-source"; }\n',
    );

    const result = await buildPluginHost(
      dir,
      "0.9.0-test",
      await resolvePluginBuildToolchain(join(dir, ".unused-toolchain")),
    );

    expect(result.inputs).toContain(join(nativeDir, "src", "index.ts"));
    const built = (await import(pathToFileURL(result.jsPath).href)) as {
      default: { handlers: { marker: () => string } };
    };
    expect(built.default.handlers.marker()).toBe("from-source");
  });
});
