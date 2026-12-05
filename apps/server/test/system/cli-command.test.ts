import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { CLI_LAUNCHER_MARKER } from "@bb/config/cli-command";
import {
  createCliCommandService,
  MACHINE_CLI_SHIM_MARKER,
  type CliCommandService,
  type WindowsUserPath,
} from "../../src/services/system/cli-command.js";

const posixIt = process.platform === "win32" ? it.skip : it;
const COMMAND = "multiplex";
const ALIAS = "bb";
const scratchDirs: string[] = [];

afterEach(() => {
  for (const dir of scratchDirs.splice(0)) {
    rmSync(dir, { force: true, recursive: true });
  }
});

function scratchDir(): string {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "bb-cli-command-")));
  scratchDirs.push(dir);
  return dir;
}

const unusedWindowsUserPath: WindowsUserPath = {
  read: () => Promise.reject(new Error("not Windows")),
  write: () => Promise.reject(new Error("not Windows")),
};

function writeExecutable(path: string, content: string): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
  chmodSync(path, 0o755);
}

interface UnixFixture {
  home: string;
  launcherPath: string;
  localBin: string;
  service: CliCommandService;
}

function createUnixFixture(
  args: { pathDirectories?: (home: string) => string[] } = {},
): UnixFixture {
  const home = join(scratchDir(), "home");
  const launcherPath = join(home, ".multiplex", "bin", COMMAND);
  const localBin = join(home, ".local", "bin");
  writeExecutable(launcherPath, `#!/bin/sh\n# ${CLI_LAUNCHER_MARKER}\n`);
  return {
    home,
    launcherPath,
    localBin,
    service: createCliCommandService({
      env: {
        PATH: (args.pathDirectories?.(home) ?? [localBin, "/usr/bin"]).join(
          ":",
        ),
      },
      homeDir: home,
      launcherPath,
      platform: "linux",
      windowsUserPath: unusedWindowsUserPath,
    }),
  };
}

const NOT_INSTALLED = {
  installedPath: null,
  onPath: false,
  shadowedBy: null,
  supported: true,
  aliasPath: null,
};

describe("Multiplex command on PATH", () => {
  posixIt(
    "links the launcher into a PATH folder and removes it again",
    async () => {
      const fixture = createUnixFixture();
      const link = join(fixture.localBin, COMMAND);
      const alias = join(fixture.localBin, ALIAS);

      await expect(fixture.service.getStatus()).resolves.toEqual(NOT_INSTALLED);
      await expect(fixture.service.install()).resolves.toEqual({
        ...NOT_INSTALLED,
        installedPath: link,
        onPath: true,
        aliasPath: alias,
      });
      expect(readlinkSync(link)).toBe(fixture.launcherPath);
      expect(readlinkSync(alias)).toBe(fixture.launcherPath);
      await expect(fixture.service.install()).resolves.toMatchObject({
        installedPath: link,
        aliasPath: alias,
      });

      await expect(fixture.service.remove()).resolves.toEqual(NOT_INSTALLED);
      expect(existsSync(link)).toBe(false);
      expect(existsSync(alias)).toBe(false);
    },
  );

  posixIt("reports a link in a folder that is not on PATH yet", async () => {
    const fixture = createUnixFixture({ pathDirectories: () => ["/usr/bin"] });

    await expect(fixture.service.install()).resolves.toEqual({
      ...NOT_INSTALLED,
      installedPath: join(fixture.localBin, COMMAND),
      onPath: false,
      aliasPath: join(fixture.localBin, ALIAS),
    });
  });

  posixIt(
    "refuses to install behind another multiplex that runs first",
    async () => {
      const fixture = createUnixFixture({
        pathDirectories: (home) => [
          join(home, "tools"),
          join(home, ".local", "bin"),
        ],
      });
      const foreign = join(fixture.home, "tools", COMMAND);
      writeExecutable(foreign, "#!/bin/sh\necho other\n");

      await expect(fixture.service.getStatus()).resolves.toEqual({
        ...NOT_INSTALLED,
        shadowedBy: { path: foreign, source: "other" },
      });
      await expect(fixture.service.install()).rejects.toMatchObject({
        body: {
          code: "cli_command_blocked",
          message: `Another multiplex at ${foreign} comes first on your PATH. Remove it, or run Multiplex's command directly at ${fixture.launcherPath}.`,
        },
        status: 409,
      });
      expect(existsSync(join(fixture.localBin, COMMAND))).toBe(false);
      expect(existsSync(join(fixture.localBin, ALIAS))).toBe(false);
      expect(readFileSync(foreign, "utf8")).toBe("#!/bin/sh\necho other\n");
    },
  );

  posixIt("recognises a multiplex that npm already put on PATH", async () => {
    const fixture = createUnixFixture({
      pathDirectories: (home) => [join(home, "npm", "bin")],
    });
    const packageRoot = join(fixture.home, "npm", "lib", "bb-app");
    writeExecutable(join(packageRoot, "dist", "bb.js"), "");
    writeFileSync(
      join(packageRoot, "package.json"),
      JSON.stringify({ name: "bb-app" }),
    );
    const npmBin = join(fixture.home, "npm", "bin", COMMAND);
    mkdirSync(dirname(npmBin));
    symlinkSync(join(packageRoot, "dist", "bb.js"), npmBin);

    await expect(fixture.service.getStatus()).resolves.toEqual({
      ...NOT_INSTALLED,
      shadowedBy: { path: npmBin, source: "npm" },
    });
    await expect(fixture.service.install()).rejects.toMatchObject({
      body: {
        message: `multiplex is already on your PATH at ${npmBin}, installed by npm.`,
      },
    });
  });

  posixIt(
    "replaces the command a machine install added with the launcher",
    async () => {
      const fixture = createUnixFixture();
      const machineShim = join(fixture.localBin, COMMAND);
      writeExecutable(
        machineShim,
        `#!/bin/sh\nprintf '%s\\n' '${MACHINE_CLI_SHIM_MARKER}' >&2\nexit 1\n`,
      );

      await fixture.service.remove();
      expect(lstatSync(machineShim).isFile()).toBe(true);
      await expect(fixture.service.getStatus()).resolves.toEqual({
        ...NOT_INSTALLED,
        shadowedBy: { path: machineShim, source: "machine" },
      });
      await expect(fixture.service.install()).resolves.toEqual({
        ...NOT_INSTALLED,
        installedPath: machineShim,
        onPath: true,
        aliasPath: join(fixture.localBin, ALIAS),
      });
      expect(readlinkSync(machineShim)).toBe(fixture.launcherPath);

      await expect(fixture.service.remove()).resolves.toEqual(NOT_INSTALLED);
      expect(existsSync(machineShim)).toBe(false);
      expect(
        readFileSync(
          fileURLToPath(
            new URL("../../src/assets/install-machine.sh", import.meta.url),
          ),
          "utf8",
        ),
      ).toContain(MACHINE_CLI_SHIM_MARKER);
    },
  );

  posixIt("ignores the command that npx puts on PATH for the run", async () => {
    const fixture = createUnixFixture({
      pathDirectories: (home) => [
        join(home, ".npm", "_npx", "abc", "node_modules", ".bin"),
        join(home, ".local", "bin"),
      ],
    });
    writeExecutable(
      join(
        fixture.home,
        ".npm",
        "_npx",
        "abc",
        "node_modules",
        ".bin",
        COMMAND,
      ),
      "#!/bin/sh\n",
    );

    await expect(fixture.service.install()).resolves.toMatchObject({
      installedPath: join(fixture.localBin, COMMAND),
      onPath: true,
    });
  });

  posixIt(
    "repoints a link left by an install that used another data directory",
    async () => {
      const fixture = createUnixFixture();
      const otherLauncher = join(fixture.home, "other-data", "bin", COMMAND);
      writeExecutable(otherLauncher, `#!/bin/sh\n# ${CLI_LAUNCHER_MARKER}\n`);
      const link = join(fixture.localBin, COMMAND);
      mkdirSync(fixture.localBin, { recursive: true });
      symlinkSync(otherLauncher, link);

      await expect(fixture.service.install()).resolves.toMatchObject({
        installedPath: link,
      });
      expect(readlinkSync(link)).toBe(fixture.launcherPath);
    },
  );

  posixIt("asks for a restart when the launcher file is gone", async () => {
    const fixture = createUnixFixture();
    rmSync(fixture.launcherPath);

    await expect(fixture.service.install()).rejects.toMatchObject({
      body: {
        message: `The multiplex command launcher at ${fixture.launcherPath} is missing. Restart Multiplex, then try again.`,
      },
    });
    expect(existsSync(join(fixture.localBin, COMMAND))).toBe(false);
    expect(existsSync(join(fixture.localBin, ALIAS))).toBe(false);
  });

  posixIt(
    "skips the Multiplex alias when another Multiplex is on PATH and never touches it",
    async () => {
      const fixture = createUnixFixture({
        pathDirectories: (home) => [
          join(home, ".local", "bin"),
          join(home, "tools"),
        ],
      });
      const otherBb = join(fixture.home, "tools", ALIAS);
      writeExecutable(otherBb, "#!/bin/sh\necho babashka\n");

      await expect(fixture.service.install()).resolves.toEqual({
        ...NOT_INSTALLED,
        installedPath: join(fixture.localBin, COMMAND),
        onPath: true,
      });
      expect(existsSync(join(fixture.localBin, ALIAS))).toBe(false);
      await fixture.service.remove();
      expect(readFileSync(otherBb, "utf8")).toBe("#!/bin/sh\necho babashka\n");
    },
  );

  posixIt(
    "leaves a real Multiplex's own command link alone on install and remove",
    async () => {
      const fixture = createUnixFixture();
      const bbLauncher = join(fixture.home, ".bb", "bin", ALIAS);
      writeExecutable(bbLauncher, `#!/bin/sh\n# ${CLI_LAUNCHER_MARKER}\n`);
      const bbLink = join(fixture.localBin, ALIAS);
      mkdirSync(fixture.localBin, { recursive: true });
      symlinkSync(bbLauncher, bbLink);

      await expect(fixture.service.install()).resolves.toMatchObject({
        installedPath: join(fixture.localBin, COMMAND),
        aliasPath: null,
      });
      expect(readlinkSync(bbLink)).toBe(bbLauncher);

      await expect(fixture.service.remove()).resolves.toEqual(NOT_INSTALLED);
      expect(readlinkSync(bbLink)).toBe(bbLauncher);
    },
  );

  posixIt("leaves the machine-install Multiplex shim alone", async () => {
    const fixture = createUnixFixture();
    const machineShim = join(fixture.localBin, ALIAS);
    const shimText = `#!/bin/sh\nprintf '%s\\n' '${MACHINE_CLI_SHIM_MARKER}' >&2\nexit 1\n`;
    writeExecutable(machineShim, shimText);

    await expect(fixture.service.install()).resolves.toMatchObject({
      installedPath: join(fixture.localBin, COMMAND),
      aliasPath: null,
    });
    await fixture.service.remove();
    expect(readFileSync(machineShim, "utf8")).toBe(shimText);
  });

  it("is unavailable when Multiplex runs without a launcher, such as a source checkout", async () => {
    const service = createCliCommandService({
      env: {},
      homeDir: scratchDir(),
      launcherPath: null,
      platform: process.platform,
      windowsUserPath: unusedWindowsUserPath,
    });

    await expect(service.getStatus()).resolves.toEqual({
      ...NOT_INSTALLED,
      supported: false,
    });
    await expect(service.install()).rejects.toMatchObject({
      body: { code: "cli_command_unsupported" },
      status: 409,
    });
  });
});

describe("Multiplex command on the Windows PATH", () => {
  function createWindowsFixture(
    initialPath: string | Error,
    env: NodeJS.ProcessEnv = {},
  ): {
    aliasPath: string;
    service: CliCommandService;
    userPath: () => string;
    writes: () => number;
  } {
    const launcherPath = join(scratchDir(), `${COMMAND}.cmd`);
    writeFileSync(launcherPath, `@echo off\r\nrem ${CLI_LAUNCHER_MARKER}\r\n`);
    let value = initialPath instanceof Error ? "" : initialPath;
    let writes = 0;
    return {
      aliasPath: join(dirname(launcherPath), `${ALIAS}.cmd`),
      service: createCliCommandService({
        env,
        homeDir: dirname(launcherPath),
        launcherPath,
        platform: "win32",
        windowsUserPath: {
          read: () =>
            initialPath instanceof Error
              ? Promise.reject(initialPath)
              : Promise.resolve(value),
          write: (next) => {
            value = next;
            writes += 1;
            return Promise.resolve();
          },
        },
      }),
      userPath: () => value,
      writes: () => writes,
    };
  }

  it("appends the launcher folder once and takes out only that entry on remove", async () => {
    const fixture = createWindowsFixture(
      "%USERPROFILE%\\AppData\\Local\\Microsoft\\WindowsApps;C:\\tools",
    );

    await expect(fixture.service.install()).resolves.toMatchObject({
      onPath: true,
      supported: true,
    });
    expect(fixture.userPath()).toMatch(
      /^%USERPROFILE%\\AppData\\Local\\Microsoft\\WindowsApps;C:\\tools;.+$/u,
    );
    await fixture.service.install();
    expect(fixture.writes()).toBe(1);

    await expect(fixture.service.remove()).resolves.toMatchObject({
      installedPath: null,
    });
    expect(fixture.userPath()).toBe(
      "%USERPROFILE%\\AppData\\Local\\Microsoft\\WindowsApps;C:\\tools",
    );
  });

  it("adds a bb.cmd alias only when no bb is on PATH and removes only its own", async () => {
    const fixture = createWindowsFixture("C:\\tools");

    await expect(fixture.service.install()).resolves.toMatchObject({
      aliasPath: fixture.aliasPath,
      onPath: true,
    });
    expect(readFileSync(fixture.aliasPath, "utf8")).toContain(
      CLI_LAUNCHER_MARKER,
    );
    await expect(fixture.service.remove()).resolves.toMatchObject({
      aliasPath: null,
      installedPath: null,
    });
    expect(existsSync(fixture.aliasPath)).toBe(false);
  });

  it("skips the bb.cmd alias when another bb is on PATH", async () => {
    const otherBin = scratchDir();
    // Spelled as the default PATHEXT spells it: Windows matches names without
    // regard to case, but this test also runs on case-sensitive file systems.
    writeFileSync(join(otherBin, "bb.EXE"), "");
    const fixture = createWindowsFixture("", { PATH: otherBin });

    await expect(fixture.service.install()).resolves.toMatchObject({
      aliasPath: null,
      onPath: true,
    });
    expect(existsSync(fixture.aliasPath)).toBe(false);
  });

  it("never writes PATH when reading it fails", async () => {
    const fixture = createWindowsFixture(new Error("registry unavailable"));

    await expect(fixture.service.getStatus()).resolves.toMatchObject({
      installedPath: null,
      supported: true,
    });
    await expect(fixture.service.install()).rejects.toMatchObject({
      body: { message: "Could not read your PATH, so it was left unchanged." },
    });
    expect(fixture.writes()).toBe(0);
  });
});
