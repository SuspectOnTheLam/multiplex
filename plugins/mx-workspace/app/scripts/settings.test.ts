import { describe, expect, it } from "vitest";
import {
  emptyScripts,
  mergeSettingsFiles,
  parseSettingsFile,
  parseSettingsJson,
  parseSettingsToml,
  SETTINGS_FILES,
} from "./settings.js";

describe("SETTINGS_FILES", () => {
  it("reads .multiplex/settings.toml before the older formats", () => {
    expect(SETTINGS_FILES[0]).toBe(".multiplex/settings.toml");
    expect(SETTINGS_FILES).toContain(".conductor/settings.toml");
    expect(SETTINGS_FILES).toContain("conductor.json");
  });
});

describe("parseSettingsToml", () => {
  it("reads the run script, run mode and setup script from the scripts table", () => {
    expect(
      parseSettingsToml(
        [
          '"$schema" = "https://example.com/settings.schema.json"',
          "",
          "[scripts]",
          'archive = "./script/workspace-archive.sh"',
          'run = "./script/dev"',
          'runMode = "concurrent"',
          "setup = './script/setup'",
        ].join("\n"),
      ),
    ).toEqual({
      run: "./script/dev",
      runMode: "concurrent",
      setup: "./script/setup",
    });
  });

  it("ignores a run key outside the scripts table and unsupported multi-line strings", () => {
    expect(
      parseSettingsToml(
        'run = "nope"\n[other]\nrun = "nope"\n[scripts]\nrun = """\nx\n"""',
      ),
    ).toEqual(emptyScripts());
  });

  it("unescapes basic strings and keeps literal strings as written", () => {
    expect(parseSettingsToml('[scripts]\nrun = "echo \\"hi\\""').run).toBe(
      'echo "hi"',
    );
    expect(parseSettingsToml("[scripts]\nrun = 'echo \\n'").run).toBe(
      "echo \\n",
    );
  });

  it("treats blank scripts as missing", () => {
    expect(parseSettingsToml('[scripts]\nrun = "  "\nsetup = ""')).toEqual(
      emptyScripts(),
    );
  });
});

describe("parseSettingsJson", () => {
  it("reads the JSON scripts object", () => {
    expect(
      parseSettingsJson('{"scripts":{"run":"npm run dev","setup":"npm i"}}'),
    ).toEqual({ run: "npm run dev", runMode: "nonconcurrent", setup: "npm i" });
  });

  it("treats malformed or empty files as having no scripts", () => {
    expect(parseSettingsJson("{")).toEqual(emptyScripts());
    expect(parseSettingsJson('{"scripts":{"run":"  "}}').run).toBeNull();
    expect(parseSettingsJson("[]")).toEqual(emptyScripts());
  });
});

describe("parseSettingsFile", () => {
  it("picks the parser by file name", () => {
    expect(
      parseSettingsFile("conductor.json", '{"scripts":{"run":"a"}}').run,
    ).toBe("a");
    expect(
      parseSettingsFile(".multiplex/settings.toml", '[scripts]\nrun = "b"')
        .run,
    ).toBe("b");
  });
});

describe("mergeSettingsFiles", () => {
  it("prefers .multiplex/settings.toml and falls back per script", () => {
    const merged = mergeSettingsFiles([
      {
        file: "conductor.json",
        scripts: { run: "old run", runMode: "concurrent", setup: "old setup" },
      },
      {
        file: ".multiplex/settings.toml",
        scripts: { run: "new run", runMode: "nonconcurrent", setup: null },
      },
    ]);
    expect(merged).toEqual({
      run: "new run",
      runMode: "nonconcurrent",
      runSource: ".multiplex/settings.toml",
      setup: "old setup",
      setupSource: "conductor.json",
    });
  });

  it("takes the run mode from the file that supplied the run script", () => {
    const merged = mergeSettingsFiles([
      {
        file: ".multiplex/settings.toml",
        scripts: { run: null, runMode: "concurrent", setup: null },
      },
      {
        file: ".conductor/settings.toml",
        scripts: { run: "dev", runMode: "nonconcurrent", setup: null },
      },
    ]);
    expect(merged.runMode).toBe("nonconcurrent");
    expect(merged.runSource).toBe(".conductor/settings.toml");
  });

  it("reports nothing when no file defines a script", () => {
    expect(mergeSettingsFiles([])).toEqual({
      ...emptyScripts(),
      runSource: null,
      setupSource: null,
    });
  });
});
