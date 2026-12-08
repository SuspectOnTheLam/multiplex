import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { BRAND, desktopUpdateReleaseBaseUrl } from "../src/brand.js";
import {
  CLI_ALIAS_COMMAND_NAME,
  CLI_COMMAND_NAME,
} from "../src/cli-command.js";
import { DEFAULT_BB_TELEMETRY_URL } from "../src/env-vars.js";
import {
  BB_PROD_HOST_DAEMON_PORT,
  BB_PROD_SERVER_PORT,
  resolveDevInstanceConfig,
  resolveProdDataDir,
} from "../src/runtime.js";

describe("brand", () => {
  it("holds the Multiplex identity", () => {
    expect(BRAND).toMatchObject({
      productName: "Multiplex",
      cliName: "multiplex",
      cliAliasName: "bb",
      appId: "build.multiplex.desktop",
      urlScheme: "multiplex",
      dataDirName: ".multiplex",
      devDataRootDir: ".multiplex-dev",
      ports: { server: 38986, hostDaemon: 38987 },
      apiBaseUrl: "https://api.multiplex.build",
      telemetryUrl: "https://api.multiplex.build/api/telemetry/v1/batch",
      desktopUpdateFeedBaseUrl: "https://api.multiplex.build/api/desktop/v1",
      websiteUrl: "https://multiplex.build",
      docsUrl: "https://multiplex.build/docs",
      repositoryUrl: "https://github.com/SuspectOnTheLam/multiplex",
      defaultThemeId: "plugin:mx-theme:multiplex",
      bundledPluginIds: [
        "mx-theme",
        "mx-workspace",
        "mx-checkpoints",
        "mx-files",
        "mx-linear",
      ],
      layout: { sidebarDefaultWidth: 260, sidePanelDefaultWidthPercent: 32 },
    });
  });

  it("never shares bb's ports or data dir, so both run side by side", () => {
    expect(BRAND.ports.server).not.toBe(BRAND.upstream.ports.server);
    expect(BRAND.ports.hostDaemon).not.toBe(BRAND.upstream.ports.hostDaemon);
    expect(BRAND.dataDirName).not.toBe(BRAND.upstream.dataDirName);
  });

  it("drives the runtime defaults", () => {
    expect(BB_PROD_SERVER_PORT).toBe(38986);
    expect(BB_PROD_HOST_DAEMON_PORT).toBe(38987);
    expect(resolveProdDataDir({ homeDir: "/home/me" })).toBe(
      path.normalize("/home/me/.multiplex"),
    );
    const devDataDir = resolveDevInstanceConfig({
      homeDir: "/home/me",
      repoRoot: "/home/me/x",
    }).dataDir;
    expect(path.dirname(devDataDir)).toBe(
      path.normalize("/home/me/.multiplex-dev"),
    );
    expect(DEFAULT_BB_TELEMETRY_URL).toBe(BRAND.telemetryUrl);
    expect(CLI_COMMAND_NAME).toBe("multiplex");
    expect(CLI_ALIAS_COMMAND_NAME).toBe("bb");
  });

  it("mirrors bb's release feed path shape", () => {
    expect(desktopUpdateReleaseBaseUrl("v1.2.3")).toBe(
      "https://api.multiplex.build/api/desktop/v1/releases/download/v1.2.3/",
    );
  });

  it("stays importable from browser code (no imports at all)", () => {
    const source = readFileSync(
      new URL("../../domain/src/brand.ts", import.meta.url),
      "utf8",
    );
    expect(source).not.toMatch(/^\s*import\s/mu);
    expect(source).not.toMatch(/\brequire\(/u);
    expect(source).not.toMatch(/^\s*export\s[^;]*\sfrom\s/mu);
  });
});
