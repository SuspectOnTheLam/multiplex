import Database from "better-sqlite3";
import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  readServerConnectHoldFile,
  readServerImportFile,
} from "@bb/server-archive";
import {
  applyStagedBbImportAtBoot,
  readBbImportStatus,
  resolveBbImportSourceDir,
  stageBbImport,
} from "../../src/services/multiplex/import-bb.js";

const scratchDirs: string[] = [];

afterEach(() => {
  for (const dir of scratchDirs.splice(0)) {
    rmSync(dir, { force: true, recursive: true });
  }
});

function scratchDir(): string {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "mx-import-bb-")));
  scratchDirs.push(dir);
  return dir;
}

function writeText(path: string, text: string): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, text);
}

function createDatabase(path: string, label: string): void {
  mkdirSync(dirname(path), { recursive: true });
  const db = new Database(path);
  db.pragma("journal_mode = WAL");
  db.exec("CREATE TABLE marker (label TEXT NOT NULL)");
  db.prepare("INSERT INTO marker (label) VALUES (?)").run(label);
  db.close();
}

function readLabels(path: string): string[] {
  const db = new Database(path, { readonly: true, fileMustExist: true });
  try {
    return (
      db.prepare("SELECT label FROM marker ORDER BY rowid").all() as {
        label: string;
      }[]
    ).map((row) => row.label);
  } finally {
    db.close();
  }
}

/** Every file under a folder with its content hash and mtime. */
function fingerprint(root: string): Record<string, string> {
  const result: Record<string, string> = {};
  const walk = (dir: string): void => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(path);
        continue;
      }
      const hash = createHash("sha256")
        .update(readFileSync(path))
        .digest("hex");
      result[relative(root, path)] =
        `${hash}:${String(statSync(path).mtimeMs)}`;
    }
  };
  walk(root);
  return result;
}

function createBbDataDir(): string {
  const sourceDir = join(scratchDir(), ".bb");
  createDatabase(join(sourceDir, "bb.db"), "from-bb");
  writeText(
    join(sourceDir, "config.json"),
    JSON.stringify({
      config: {
        BB_APP_URL: "https://mini.ts.net:38886",
        BB_LOG_LEVEL: "debug",
      },
      customModels: [{ providerId: "codex", model: "gpt-x" }],
    }),
  );
  writeText(
    join(sourceDir, "env.json"),
    JSON.stringify({
      env: { ANTHROPIC_API_KEY: "sk-test", BB_SERVER_PORT: "38886" },
    }),
  );
  writeText(join(sourceDir, "telemetry-id-v2"), "bb-anonymous-id\n");
  writeText(join(sourceDir, "host-id"), "host_bb\n");
  writeText(join(sourceDir, "skills", "mine", "SKILL.md"), "# mine\n");
  writeText(
    join(
      sourceDir,
      "plugins",
      "npm",
      "node_modules",
      "bb-plugin-x",
      "index.js",
    ),
    "export {};\n",
  );
  writeText(join(sourceDir, "plugins", "runtime", "x", "server.cjs"), "1;\n");
  createDatabase(join(sourceDir, "plugins", "linear", "data.db"), "plugin");
  writeText(join(sourceDir, "plugins", "linear", "secrets", "token"), "t\n");
  return sourceDir;
}

function createMultiplexDataDir(): string {
  const dataDir = join(scratchDir(), ".multiplex");
  createDatabase(join(dataDir, "bb.db"), "from-multiplex");
  writeText(
    join(dataDir, "config.json"),
    JSON.stringify({ config: { BB_LOG_LEVEL: "info" } }),
  );
  writeText(join(dataDir, "host-id"), "host_multiplex\n");
  return dataDir;
}

function testLogger() {
  return { error: vi.fn(), info: vi.fn(), warn: vi.fn() };
}

describe("import from bb", () => {
  it("defaults to ~/.bb and honours BB_IMPORT_SOURCE_DIR", () => {
    expect(resolveBbImportSourceDir({ env: {}, homeDir: "/home/me" })).toBe(
      join("/home/me", ".bb"),
    );
    expect(
      resolveBbImportSourceDir({
        env: { BB_IMPORT_SOURCE_DIR: "/tmp/bb-copy" },
        homeDir: "/home/me",
      }),
    ).toBe(resolve("/tmp/bb-copy"));
  });

  it("reports an unavailable source", async () => {
    const dataDir = createMultiplexDataDir();
    await expect(
      readBbImportStatus({ dataDir, sourceDir: join(dataDir, "missing") }),
    ).resolves.toEqual({
      available: false,
      bbDataDir: null,
      sizeBytes: 0,
      alreadyImported: false,
      pendingRestart: false,
    });
    await expect(
      stageBbImport({
        dataDir,
        sourceDir: join(dataDir, "missing"),
        overwrite: false,
        hasExistingData: () => false,
        now: 1,
      }),
    ).resolves.toMatchObject({ ok: false, copied: [] });
  });

  it("stages a copy without touching bb's data dir", async () => {
    const sourceDir = createBbDataDir();
    const dataDir = createMultiplexDataDir();
    const before = fingerprint(sourceDir);

    const status = await readBbImportStatus({ dataDir, sourceDir });
    expect(status).toMatchObject({
      available: true,
      bbDataDir: sourceDir,
      alreadyImported: false,
      pendingRestart: false,
    });
    expect(status.sizeBytes).toBeGreaterThan(0);

    const result = await stageBbImport({
      dataDir,
      sourceDir,
      overwrite: false,
      hasExistingData: () => false,
      now: 1_000,
    });
    expect(result).toMatchObject({ ok: true, restartRequired: true });
    expect(result.copied).toEqual(
      expect.arrayContaining([
        "bb.db",
        "config.json",
        "env.json",
        "skills",
        "plugins/npm",
        "plugins/linear/data.db",
        "plugins/linear/secrets",
      ]),
    );
    expect(result.skipped).toEqual(
      expect.arrayContaining(["telemetry-id-v2", "plugins/runtime"]),
    );
    // No -wal/-shm appeared, nothing changed, nothing moved.
    expect(fingerprint(sourceDir)).toEqual(before);
    // The live Multiplex database is untouched until the next start.
    expect(readLabels(join(dataDir, "bb.db"))).toEqual(["from-multiplex"]);
    await expect(
      readBbImportStatus({ dataDir, sourceDir }),
    ).resolves.toMatchObject({ alreadyImported: true, pendingRestart: true });
  });

  it("drops bb's server id from the staged database so the import mints a fresh one", async () => {
    const sourceDir = createBbDataDir();
    const bbDb = new Database(join(sourceDir, "bb.db"));
    bbDb.exec(
      "CREATE TABLE app_settings_values (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL)",
    );
    bbDb
      .prepare(
        "INSERT INTO app_settings_values (key, value, updated_at) VALUES (?, ?, 1), (?, ?, 1)",
      )
      .run("serverId", '"srv_bb"', "requireSignIn", "true");
    bbDb.close();
    const dataDir = createMultiplexDataDir();
    const before = fingerprint(sourceDir);

    const result = await stageBbImport({
      dataDir,
      sourceDir,
      overwrite: true,
      hasExistingData: () => true,
      now: 1_000,
    });
    expect(result).toMatchObject({ ok: true });

    const readSettings = (path: string) => {
      const db = new Database(path, { readonly: true, fileMustExist: true });
      try {
        return db
          .prepare("SELECT key, value FROM app_settings_values ORDER BY key")
          .all();
      } finally {
        db.close();
      }
    };
    const stagedDatabase = join(
      dataDir,
      "import-bb",
      "pending",
      "files",
      "bb.db",
    );
    expect(readSettings(stagedDatabase)).toEqual([
      { key: "requireSignIn", value: "true" },
    ]);
    expect(existsSync(`${stagedDatabase}-wal`)).toBe(false);
    expect(fingerprint(sourceDir)).toEqual(before);

    const applied = await applyStagedBbImportAtBoot({
      dataDir,
      logger: testLogger(),
      now: 2_000,
    });
    expect(applied).toMatchObject({ kind: "applied" });
    expect(readSettings(join(dataDir, "bb.db"))).toEqual([
      { key: "requireSignIn", value: "true" },
    ]);
    expect(readLabels(join(dataDir, "bb.db"))).toEqual(["from-bb"]);
  });

  it("snapshots a database bb is writing to, including un-checkpointed WAL pages", async () => {
    const sourceDir = createBbDataDir();
    const dataDir = createMultiplexDataDir();
    const writer = new Database(join(sourceDir, "bb.db"));
    writer.pragma("wal_autocheckpoint = 0");
    writer.prepare("INSERT INTO marker (label) VALUES (?)").run("in-wal");
    try {
      expect(existsSync(join(sourceDir, "bb.db-wal"))).toBe(true);
      const before = fingerprint(sourceDir);
      const result = await stageBbImport({
        dataDir,
        sourceDir,
        overwrite: false,
        hasExistingData: () => false,
        now: 1_000,
      });
      expect(result.ok).toBe(true);
      // The -shm included: SQLite never opened the source.
      expect(fingerprint(sourceDir)).toEqual(before);
    } finally {
      writer.close();
    }
    expect(
      readLabels(join(dataDir, "import-bb", "pending", "files", "bb.db")),
    ).toEqual(["from-bb", "in-wal"]);
  });

  it("snapshots the -wal an unclean bb shutdown left behind without writing to it", async () => {
    const sourceDir = createBbDataDir();
    const dataDir = createMultiplexDataDir();
    const crashedDir = join(scratchDir(), "crashed");
    mkdirSync(crashedDir);
    const writer = new Database(join(sourceDir, "bb.db"));
    writer.pragma("wal_autocheckpoint = 0");
    writer.prepare("INSERT INTO marker (label) VALUES (?)").run("in-wal");
    try {
      for (const suffix of ["", "-wal", "-shm"]) {
        copyFileSync(
          join(sourceDir, `bb.db${suffix}`),
          join(crashedDir, `bb.db${suffix}`),
        );
      }
    } finally {
      writer.close();
    }
    for (const suffix of ["", "-wal", "-shm"]) {
      copyFileSync(
        join(crashedDir, `bb.db${suffix}`),
        join(sourceDir, `bb.db${suffix}`),
      );
    }
    expect(existsSync(join(sourceDir, "bb.db-shm"))).toBe(true);
    const before = fingerprint(sourceDir);

    const result = await stageBbImport({
      dataDir,
      sourceDir,
      overwrite: false,
      hasExistingData: () => false,
      now: 1_000,
    });

    expect(result.ok).toBe(true);
    expect(fingerprint(sourceDir)).toEqual(before);
    expect(
      readdirSync(join(dataDir, "import-bb", "pending", "files")).filter(
        (name) => name.startsWith(".snapshot-") || name.startsWith("bb.db-"),
      ),
    ).toEqual([]);
    expect(
      readLabels(join(dataDir, "import-bb", "pending", "files", "bb.db")),
    ).toEqual(["from-bb", "in-wal"]);
  });

  it("refuses to replace existing data or an earlier import unless asked", async () => {
    const sourceDir = createBbDataDir();
    const dataDir = createMultiplexDataDir();
    const args = { dataDir, sourceDir, now: 1_000 };

    await expect(
      stageBbImport({ ...args, overwrite: false, hasExistingData: () => true }),
    ).resolves.toMatchObject({ ok: false });
    expect(existsSync(join(dataDir, "import-bb", "pending"))).toBe(false);

    await expect(
      stageBbImport({
        ...args,
        overwrite: false,
        hasExistingData: () => false,
      }),
    ).resolves.toMatchObject({ ok: true });
    await expect(
      stageBbImport({
        ...args,
        overwrite: false,
        hasExistingData: () => false,
      }),
    ).resolves.toMatchObject({ ok: false });
    await expect(
      stageBbImport({ ...args, overwrite: true, hasExistingData: () => true }),
    ).resolves.toMatchObject({ ok: true });
  });

  it("installs the staged copy at the next start and keeps what it replaced", async () => {
    const sourceDir = createBbDataDir();
    const dataDir = createMultiplexDataDir();
    const before = fingerprint(sourceDir);
    await stageBbImport({
      dataDir,
      sourceDir,
      overwrite: true,
      hasExistingData: () => true,
      now: 1_000,
    });

    const applied = await applyStagedBbImportAtBoot({
      dataDir,
      logger: testLogger(),
      now: 2_000,
    });
    expect(applied).toMatchObject({ kind: "applied" });
    if (applied.kind !== "applied") return;

    expect(readLabels(join(dataDir, "bb.db"))).toEqual(["from-bb"]);
    expect(readLabels(join(applied.replacedDir, "bb.db"))).toEqual([
      "from-multiplex",
    ]);
    expect(readLabels(join(dataDir, "plugins", "linear", "data.db"))).toEqual([
      "plugin",
    ]);
    expect(
      readFileSync(join(dataDir, "skills", "mine", "SKILL.md"), "utf8"),
    ).toBe("# mine\n");
    expect(existsSync(join(dataDir, "telemetry-id-v2"))).toBe(false);
    expect(existsSync(join(dataDir, "plugins", "runtime"))).toBe(false);
    expect(readFileSync(join(dataDir, "host-id"), "utf8")).toBe(
      "host_multiplex\n",
    );
    const config = JSON.parse(
      readFileSync(join(dataDir, "config.json"), "utf8"),
    ) as { config?: Record<string, string>; customModels?: unknown[] };
    expect(config.config).toEqual({ BB_LOG_LEVEL: "debug" });
    expect(config.customModels).toHaveLength(1);
    const env = JSON.parse(readFileSync(join(dataDir, "env.json"), "utf8")) as {
      env: Record<string, string>;
    };
    expect(env.env).toEqual({ ANTHROPIC_API_KEY: "sk-test" });

    await expect(readServerImportFile(dataDir)).resolves.toMatchObject({
      kind: "manual",
      sourceDataDir: sourceDir,
      sourceServerHostId: "host_bb",
      fixupsAppliedAt: null,
    });
    await expect(readServerConnectHoldFile(dataDir)).resolves.toMatchObject({
      reason: "manual-import",
    });
    expect(existsSync(join(dataDir, "import-bb", "pending"))).toBe(false);
    expect(existsSync(join(dataDir, "server-import-journal.json"))).toBe(false);
    expect(existsSync(join(dataDir, "server-import-backup"))).toBe(false);
    await expect(
      readBbImportStatus({ dataDir, sourceDir }),
    ).resolves.toMatchObject({ alreadyImported: true, pendingRestart: false });
    expect(fingerprint(sourceDir)).toEqual(before);

    await expect(
      applyStagedBbImportAtBoot({ dataDir, logger: testLogger(), now: 3_000 }),
    ).resolves.toEqual({ kind: "none" });
  });

  it("keeps the existing data when the staged copy cannot be installed", async () => {
    const sourceDir = createBbDataDir();
    const dataDir = createMultiplexDataDir();
    await stageBbImport({
      dataDir,
      sourceDir,
      overwrite: true,
      hasExistingData: () => true,
      now: 1_000,
    });
    // Damage the stage: a staged file no longer matches the manifest.
    writeText(
      join(
        dataDir,
        "import-bb",
        "pending",
        "files",
        "skills",
        "mine",
        "SKILL.md",
      ),
      "tampered and longer\n",
    );
    const logger = testLogger();

    await expect(
      applyStagedBbImportAtBoot({ dataDir, logger, now: 2_000 }),
    ).resolves.toMatchObject({ kind: "failed" });
    expect(logger.error).toHaveBeenCalled();
    expect(readLabels(join(dataDir, "bb.db"))).toEqual(["from-multiplex"]);
    await expect(readServerImportFile(dataDir)).resolves.toBeNull();
    expect(existsSync(join(dataDir, "import-bb", "pending"))).toBe(false);
    expect(existsSync(join(dataDir, "import-bb", "last-error.json"))).toBe(
      true,
    );
  });
});
